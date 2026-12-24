// Адаптировано из Zed: crates/git_ui/src/git_graph.rs
//! Lanes of a commit graph. Zed's `GraphData` assigns every commit a lane
//! and joins children to parents with lines of straight runs and curves; here
//! the lines are cut into the halves of rows the `lanes` widget draws.

use crate::inline_list::InlineList;
use std::collections::HashMap;

/// Distinct line colors of the client palette.
pub const COLORS: usize = 8;
/// Lanes the widget accepts; wider graphs are squeezed into the last lane.
pub const LANES: usize = 64;

// Only the display coordinates and palette indices are compact. Active
// lanes and commit offsets stay full width even in very wide merges.
const _: () = assert!(LANES <= 256 && COLORS <= 256);

#[cfg(test)]
thread_local! {
    static VISITED_LINE_ROWS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn display_lane(column: usize) -> u8 {
    column.min(LANES - 1) as u8
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segment {
    pub from: u8,
    pub to: u8,
    pub color: u8,
}

/// One commit row: its dot and the lines above (`up`) and below (`down`) it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Row {
    pub lane: u8,
    pub color: u8,
    up: InlineList<Segment>,
    down: InlineList<Segment>,
}

impl Row {
    pub fn up(&self) -> &[Segment] {
        self.up.as_slice()
    }

    pub fn down(&self) -> &[Segment] {
        self.down.as_slice()
    }
}

// An open line follows its first parent straight down, or leaves a merge
// commit sideways. No intermediate segment exists until the parent is known.
#[derive(Debug, Default)]
enum Lane {
    #[default]
    Empty,
    First(usize),
    Merge(usize),
}

#[derive(Default)]
struct LaneSlot {
    active: Lane,
    // Palette color survives the active line and belongs to this lane index.
    palette: Option<u8>,
    // Exclusive end of the last commit placed on this lane (0 if unused).
    last_commit_end: usize,
}

// One open parent needs no index, even if several lanes reach it.
// Keep small indexes for nearby branches; retire an oversized index once
// the current row leaves at most one target.
#[derive(Default)]
enum ParentRoutes<'a> {
    #[default]
    Empty,
    One(&'a str, InlineList<usize>),
    Indexed(HashMap<&'a str, InlineList<usize>>),
}

impl<'a> ParentRoutes<'a> {
    fn take(&mut self, hash: &str) -> InlineList<usize> {
        match self {
            Self::One(parent, lanes) if *parent == hash => {
                let lanes = std::mem::take(lanes);
                *self = Self::Empty;
                lanes
            }
            Self::Indexed(routes) => routes.remove(hash).unwrap_or_default(),
            _ => InlineList::Empty,
        }
    }

    fn push(&mut self, parent: &'a str, lane: usize) {
        match self {
            Self::Empty => *self = Self::One(parent, InlineList::One(lane)),
            Self::One(first, lanes) if *first == parent => lanes.push(lane),
            Self::One(first, lanes) => {
                let mut routes = HashMap::from([(*first, std::mem::take(lanes))]);
                routes.entry(parent).or_default().push(lane);
                *self = Self::Indexed(routes);
            }
            Self::Indexed(routes) => routes.entry(parent).or_default().push(lane),
        }
    }

    fn release_wide_index(&mut self) {
        if let Self::Indexed(routes) = self
            && routes.len() <= 1
            && routes.capacity() > LANES
        {
            *self = std::mem::take(routes)
                .into_iter()
                .next()
                .map_or(Self::Empty, |(parent, lanes)| Self::One(parent, lanes));
        }
    }

    #[cfg(test)]
    fn capacity(&self) -> usize {
        match self {
            Self::Indexed(routes) => routes.capacity(),
            _ => 0,
        }
    }
}

#[derive(Default)]
struct Graph<'a> {
    lanes: Vec<LaneSlot>,
    // Every lane strictly before this index is active. The candidate itself may be empty.
    first_candidate: usize,
    parent_to_lanes: ParentRoutes<'a>,
    next_color: usize,
    rows: Vec<Row>,
    #[cfg(test)]
    vacancy_checks: std::cell::Cell<usize>,
}

impl<'a> Graph<'a> {
    fn first_empty_lane(&mut self) -> usize {
        let start = self.first_candidate;
        let candidate = self.lanes[start..]
            .iter()
            .position(|slot| {
                #[cfg(test)]
                self.vacancy_checks.set(self.vacancy_checks.get() + 1);
                matches!(slot.active, Lane::Empty)
            })
            .map(|offset| start + offset)
            .unwrap_or_else(|| {
                self.lanes.push(LaneSlot::default());
                self.lanes.len() - 1
            });
        self.first_candidate = candidate;
        candidate
    }

    fn lane_color(&mut self, lane: usize) -> u8 {
        *self.lanes[lane].palette.get_or_insert_with(|| {
            let color = self.next_color as u8;
            self.next_color = (self.next_color + 1) % COLORS;
            color
        })
    }

    fn add(&mut self, hash: &'a str, parents: impl IntoIterator<Item = &'a str>) {
        let row = self.rows.len();
        let incoming = self.parent_to_lanes.take(hash);
        let columns = incoming.as_slice();
        let lane = columns
            .iter()
            .min()
            .copied()
            .unwrap_or_else(|| self.first_empty_lane());
        let color = self.lane_color(lane);
        // Every incoming line ends at this commit. Materialize this row first,
        // then draw closed lines in their original order.
        self.rows.push(Row {
            lane: display_lane(lane),
            color,
            ..Row::default()
        });
        let mut covered_from = None;
        for &column in columns {
            self.finish_clipped_line(column, lane, row, &mut covered_from);
            if column != lane {
                self.first_candidate = self.first_candidate.min(column);
            }
        }
        drop(incoming);
        let mut continues = false;
        for (index, parent) in parents.into_iter().enumerate() {
            let (column, line) = if index == 0 {
                continues = true;
                (lane, Lane::First(row))
            } else {
                (self.first_empty_lane(), Lane::Merge(row))
            };
            self.lanes[column].active = line;
            self.parent_to_lanes.push(parent, column);
        }
        // The dot's lane stays occupied when it follows a first parent.
        // Rewind only for a real vacancy, not every visit to a low lane.
        if !continues {
            self.first_candidate = self.first_candidate.min(lane);
        }
        // Do this after opening outgoing lines. A new wide merge should
        // reuse the old allocation rather than discard and immediately refill it.
        self.parent_to_lanes.release_wide_index();
        self.lanes[lane].last_commit_end = row + 1;
    }

    fn finish_line(&mut self, column: usize, parent: usize, end: usize) {
        // The child dot already owns its color and display position. Only
        // drawing uses that clipped position; routing still uses full lanes.
        let (start, merge) = match std::mem::take(&mut self.lanes[column].active) {
            Lane::Empty => return,
            Lane::First(start) => (start, false),
            Lane::Merge(start) => (start, true),
        };
        let color = if merge {
            self.lane_color(parent)
        } else {
            self.rows[start].color
        };
        // A merge can go straight to the parent unless that crosses a commit.
        let middle = if merge && start + 1 >= self.lanes[parent].last_commit_end {
            parent
        } else {
            column
        };
        #[cfg(test)]
        VISITED_LINE_ROWS.with(|count| count.set(count.get() + end.saturating_sub(start)));
        for row in start..end {
            let bend = merge && row == start;
            let from = if bend {
                usize::from(self.rows[start].lane)
            } else {
                middle
            };
            let to = if row + 1 == end { parent } else { middle };
            // Merge bends just below its child, checkout just above its parent.
            let joint = if bend { to } else { from };
            put(&mut self.rows, row, false, from, joint, color);
            put(&mut self.rows, row + 1, true, joint, to, color);
        }
    }

    // For the same destination, clipped first-parent lines of the same
    // color draw an identical suffix, including the final bend. A newly
    // visible prefix stays straight until it joins the suffix already drawn.
    fn finish_clipped_line(
        &mut self,
        column: usize,
        parent: usize,
        end: usize,
        covered_from: &mut Option<[usize; COLORS]>,
    ) {
        if column >= LANES - 1
            && let Lane::First(start) = self.lanes[column].active
        {
            let covered = &mut covered_from.get_or_insert_with(|| [end; COLORS])
                [usize::from(self.rows[start].color)];
            if start >= *covered {
                self.lanes[column].active = Lane::Empty;
                return;
            }
            let join = std::mem::replace(covered, start);
            if join < end {
                self.finish_line(column, column, join);
                return;
            }
        }
        self.finish_line(column, parent, end);
    }

    /// Lines to parents outside the loaded commits run off the bottom edge.
    fn finish(mut self) -> Vec<Row> {
        let bottom = self.rows.len();
        // Unloaded destinations in clipped lanes look like one common
        // straight destination, so their visible suffixes can also be shared.
        let mut covered_from = None;
        for column in 0..self.lanes.len() {
            self.finish_clipped_line(column, column, bottom, &mut covered_from);
        }
        self.rows
    }
}

fn put(halves: &mut [Row], index: usize, up: bool, from: usize, to: usize, color: u8) {
    let Some(row) = halves.get_mut(index) else {
        return;
    };
    let segment = Segment {
        from: display_lane(from),
        to: display_lane(to),
        color,
    };
    let list = if up { &mut row.up } else { &mut row.down };
    if !list.as_slice().contains(&segment) {
        list.push(segment);
    }
}

#[cfg(test)]
thread_local! {
    pub(super) static LAYOUT_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Rows of commits listed newest first, each with the hashes of its parents.
pub fn layout<'a, Parents>(commits: impl IntoIterator<Item = (&'a str, Parents)>) -> Vec<Row>
where
    Parents: IntoIterator<Item = &'a str>,
{
    #[cfg(test)]
    LAYOUT_BUILDS.set(LAYOUT_BUILDS.get() + 1);
    let commits = commits.into_iter();
    let mut graph = Graph {
        rows: Vec::with_capacity(commits.size_hint().0),
        ..Graph::default()
    };
    for (hash, parents) in commits {
        graph.add(hash, parents);
    }
    graph.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segment(from: u8, to: u8, color: u8) -> Segment {
        Segment { from, to, color }
    }

    #[test]
    fn open_clipped_first_parent_lines_do_not_walk_already_drawn_suffixes() {
        let width = 512;
        let ids: Vec<_> = (0..width).map(|i| format!("commit-{i}")).collect();
        let parents: Vec<_> = (0..width).map(|i| format!("unloaded-{i}")).collect();
        VISITED_LINE_ROWS.with(|count| count.set(0));
        let rows = layout(
            ids.iter()
                .zip(&parents)
                .map(|(id, parent)| (id.as_str(), [parent.as_str()])),
        );
        // All 64 display columns still appear, and the clipped column keeps
        // its full set of palette colors rather than just one straight line.
        let tail = rows.last().unwrap();
        assert_eq!(tail.up().len(), LANES - 1 + COLORS);
        assert_eq!(tail.down().len(), LANES - 1 + COLORS);
        let clipped = (LANES - 1) as u8;
        for color in 0..COLORS {
            assert!(
                tail.down()
                    .contains(&segment(clipped, clipped, color as u8))
            );
        }
        let visited = VISITED_LINE_ROWS.with(std::cell::Cell::get);
        eprintln!("{width} open first-parent lanes: {visited} visited rows");
        assert!(
            visited <= width * (LANES - 1 + COLORS),
            "walked {visited} line rows"
        );
    }

    #[test]
    fn closed_clipped_first_parent_lines_share_their_suffix_and_keep_the_final_bend() {
        let width = 512;
        let ids: Vec<_> = (0..width).map(|i| format!("branch-{i}")).collect();
        VISITED_LINE_ROWS.with(|count| count.set(0));
        let rows = layout(
            ids.iter()
                .map(|id| (id.as_str(), Some("common-parent")))
                .chain([("common-parent", None)]),
        );
        let edge = display_lane(LANES - 1);
        for (index, row) in rows[..width].iter().enumerate() {
            let visible = |columns: usize| {
                (0..columns.min(LANES - 1 + COLORS))
                    .map(|column| {
                        let lane = display_lane(column);
                        segment(lane, lane, (column % COLORS) as u8)
                    })
                    .collect::<Vec<_>>()
            };
            assert_eq!(row.up(), visible(index), "row {index} up");
            assert_eq!(row.down(), visible(index + 1), "row {index} down");
        }
        let target = &rows[width];
        assert_eq!(target.lane, 0);
        assert!(target.down().is_empty());
        let expected: Vec<_> = (0..LANES - 1 + COLORS)
            .map(|column| segment(display_lane(column), 0, (column % COLORS) as u8))
            .collect();
        assert_eq!(target.up(), expected);
        assert_eq!(target.up().iter().filter(|line| line.from == edge).count(), COLORS);
        let visited = VISITED_LINE_ROWS.with(std::cell::Cell::get);
        eprintln!("{width} closed first-parent lanes: {visited} visited rows");
        assert!(visited <= width * (LANES - 1 + COLORS), "walked {visited} line rows");
    }

    #[test]
    fn continuing_a_low_branch_does_not_rescan_occupied_lanes() {
        let main: Vec<_> = (0..=512).map(|i| format!("main-{i}")).collect();
        let sides: Vec<_> = (0..=1024).map(|i| format!("side-parent-{i}")).collect();
        let leaves: Vec<_> = (0..=1024).map(|i| format!("side-leaf-{i}")).collect();
        let mut graph = Graph::default();
        graph.add(&main[0], [main[1].as_str()]);
        for i in 0..512 {
            graph.add(&leaves[i], [sides[i].as_str()]);
        }
        graph.vacancy_checks.set(0);
        for i in 1..512 {
            graph.add(&main[i], [main[i + 1].as_str()]);
            graph.add(&leaves[511 + i], [sides[511 + i].as_str()]);
        }
        let probes = graph.vacancy_checks.get();
        assert_eq!(graph.lanes.len(), 1024);
        assert_eq!(graph.rows[513].lane, 0);
        assert!(
            probes <= 511,
            "511 new lanes inspected {probes} occupied slots"
        );
        eprintln!("511 new lanes: {probes} vacancy probes");
    }

    #[test]
    fn contiguous_linear_history_does_not_allocate_the_parent_index() {
        let ids: Vec<_> = (0..4096).map(|i| i.to_string()).collect();
        let mut graph = Graph::default();
        for (index, id) in ids.iter().enumerate() {
            graph.add(id, ids.get(index + 1).map(String::as_str));
            assert_eq!(
                graph.parent_to_lanes.capacity(),
                0,
                "linear routing allocated a hash index at commit {index}"
            );
        }
        let rows = graph.finish();
        let connection = [segment(0, 0, 0)];
        for (index, row) in rows.iter().enumerate() {
            assert_eq!((row.lane, row.color), (0, 0));
            assert_eq!(row.up(), if index == 0 { &[][..] } else { &connection });
            assert_eq!(
                row.down(),
                if index + 1 == rows.len() {
                    &[][..]
                } else {
                    &connection
                }
            );
        }
    }

    #[test]
    fn wide_merge_releases_parent_index_when_the_history_becomes_linear() {
        let ids: Vec<_> = (0..512).map(|i| format!("branch-{i}")).collect();
        let mut graph = Graph::default();
        graph.add("merge", ids.iter().map(String::as_str));
        let wide_capacity = graph.parent_to_lanes.capacity();
        assert!(wide_capacity >= ids.len());
        for id in &ids {
            graph.add(id, ["tail"]);
        }
        assert_eq!(graph.lanes.len(), ids.len());
        eprintln!(
            "parent index: wide capacity {wide_capacity}, after merge {}",
            graph.parent_to_lanes.capacity()
        );
        assert_eq!(graph.parent_to_lanes.capacity(), 0);
        graph.add("tail", ["last"]);
        assert_eq!(graph.parent_to_lanes.capacity(), 0);
        graph.add("last", []);
        let rows = graph.finish();
        assert_eq!((rows[513].lane, rows[514].lane), (0, 0));
        assert!(
            rows[513]
                .up()
                .contains(&segment((LANES - 1) as u8, 0, (COLORS - 1) as u8))
        );
        assert_eq!(rows[513].down(), [segment(0, 0, 0)]);
        assert_eq!(rows[514].up(), [segment(0, 0, 0)]);
    }

    #[test]
    fn inline_parent_promotion_preserves_the_indexed_graph_rows() {
        let ids: Vec<_> = (0..100).map(|i| i.to_string()).collect();
        for seed in 0..128 {
            let mut inline = Graph::default();
            let mut indexed = Graph {
                parent_to_lanes: ParentRoutes::Indexed(HashMap::new()),
                ..Graph::default()
            };
            for (i, id) in ids[..96].iter().enumerate() {
                let mut parents = vec![ids[i + 1].as_str()];
                if i >= seed % 96 {
                    match (i + seed) % 7 {
                        0 => parents.clear(),           // another history lane
                        1 => parents[0] = &ids[i + 3],  // non-adjacent parent
                        2 => parents.push(&ids[i + 2]), // merge
                        3 => parents.push(&ids[i + 1]), // duplicate parent
                        _ => {}
                    }
                }
                inline.add(id, parents.iter().copied());
                indexed.add(id, parents.iter().copied());
            }
            assert_eq!(inline.finish(), indexed.finish(), "seed {seed}");
        }
    }

    #[test]
    fn a_linear_history_stays_on_one_lane() {
        let rows = layout([("c", vec!["b"]), ("b", vec!["a"]), ("a", vec![])]);
        assert!(rows.iter().all(|row| row.lane == 0 && row.color == 0));
        assert_eq!(rows[0].up(), []);
        assert_eq!(rows[0].down(), [segment(0, 0, 0)]);
        assert_eq!(rows[1].up(), [segment(0, 0, 0)]);
        assert_eq!(rows[2].down(), []);
    }

    #[test]
    fn a_merge_opens_a_lane_and_the_fork_closes_it() {
        // m merges b into a; both come from c.
        let rows = layout([
            ("m", vec!["a", "b"]),
            ("a", vec!["c"]),
            ("b", vec!["c"]),
            ("c", vec![]),
        ]);
        let lanes: Vec<_> = rows.iter().map(|row| row.lane).collect();
        assert_eq!(lanes, [0, 0, 1, 0]);
        assert_eq!(rows[0].down(), [segment(0, 0, 0), segment(0, 1, 1)]);
        assert!(rows[1].up().contains(&segment(1, 1, 1)));
        assert!(rows[1].down().contains(&segment(1, 1, 1)));
        let mut up = rows[2].up().to_vec();
        up.sort_by_key(|segment| segment.from);
        assert_eq!(up, [segment(0, 0, 0), segment(1, 1, 1)]);
        assert!(rows[2].down().contains(&segment(1, 1, 1)));
        assert!(rows[3].up().contains(&segment(1, 0, 1)));
        assert!(rows[3].up().contains(&segment(0, 0, 0)));
        assert_eq!(rows[3].down(), []);
    }

    #[test]
    fn reopened_lane_keeps_its_palette_color_after_an_unrelated_commit() {
        let rows = layout([
            ("m", vec!["left", "right"]),
            ("left", vec![]),
            ("right", vec![]),
            ("unrelated", vec![]),
        ]);
        let dots: Vec<_> = rows.iter().map(|row| (row.lane, row.color)).collect();
        assert_eq!(dots, [(0, 0), (0, 0), (1, 1), (0, 0)]);
    }

    #[test]
    fn unloaded_parents_run_off_the_bottom() {
        let rows = layout([("b", vec!["a"]), ("x", vec!["y"])]);
        assert_eq!((rows[0].lane, rows[1].lane), (0, 1));
        assert_eq!(rows[1].up(), [segment(0, 0, 0)]);
        assert_eq!(rows[1].down(), [segment(0, 0, 0), segment(1, 1, 1)]);
    }

    #[test]
    fn wide_merge_clips_only_visible_lanes_and_preserves_palette_order() {
        let rows = layout([("merge", vec!["outside"; LANES + COLORS + 256])]);
        let expected: Vec<_> = (0..LANES - 1 + COLORS)
            .map(|lane| segment(0, lane.min(LANES - 1) as u8, (lane % COLORS) as u8))
            .collect();
        assert_eq!(rows[0].down(), expected);
    }

    #[test]
    fn late_parent_keeps_its_real_lane_but_displays_a_clipped_dot() {
        let width = 256 + COLORS + 2;
        let ids: Vec<_> = (0..width).map(|i| i.to_string()).collect();
        let rows = layout([
            ("merge", ids.iter().map(String::as_str).collect::<Vec<_>>()),
            (ids[width - 1].as_str(), vec![]),
        ]);
        // All parents except the first are assigned a color on first use.
        assert_eq!((rows[1].lane, rows[1].color), ((LANES - 1) as u8, 1));
        let edge = (LANES - 1) as u8;
        assert_eq!(rows[1].up().first(), Some(&segment(edge, edge, 1)));
    }

    #[test]
    fn a_clipped_child_keeps_its_first_color_and_bends_to_the_merge_parent() {
        let ids: Vec<_> = (0..=LANES).map(|i| i.to_string()).collect();
        let rows = layout([
            ("merge", ids.iter().map(String::as_str).collect::<Vec<_>>()),
            (&ids[LANES], vec!["base", &ids[0]]),
            (&ids[0], vec!["base"]),
            ("base", vec![]),
        ]);
        let edge = (LANES - 1) as u8;
        assert_eq!((rows[1].lane, rows[1].color), (edge, 1));
        assert!(rows[1].down().contains(&segment(edge, 0, 0)));
        assert!(rows[3].up().contains(&segment(edge, 0, 1)));
    }

    #[test]
    fn a_short_merge_bends_straight_into_its_parent() {
        // The merged parent is the very next row on another lane.
        let rows = layout([("m", vec!["a", "b"]), ("b", vec!["a"]), ("a", vec![])]);
        assert_eq!(
            rows.iter().map(|row| row.lane).collect::<Vec<_>>(),
            [0, 1, 0]
        );
        assert!(rows[0].down().contains(&segment(0, 1, 1)));
        assert!(rows[1].up().contains(&segment(1, 1, 1)));
        assert!(rows[2].up().contains(&segment(1, 0, 1)));
        assert!(rows[2].up().contains(&segment(0, 0, 0)));
    }
}
