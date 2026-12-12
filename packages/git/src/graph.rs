// Адаптировано из Zed: crates/git_ui/src/git_graph.rs
//! Lanes of a commit graph. Zed's `GraphData` assigns every commit a lane
//! and joins children to parents with lines of straight runs and curves; here
//! the lines are cut into the halves of rows the `lanes` widget draws.

use std::collections::HashMap;

/// Distinct line colors of the client palette.
pub const COLORS: usize = 8;
/// Lanes the widget accepts; wider graphs are squeezed into the last lane.
pub const LANES: usize = 64;

// Only the display coordinates and palette indices are compact. Active
// lanes and commit offsets stay full width even in very wide merges.
const _: () = assert!(LANES <= 256 && COLORS <= 256);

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
    up: Lines<Segment>,
    down: Lines<Segment>,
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
    First {
        start: usize,
        color: u8,
    },
    Merge {
        start: usize,
        child: usize,
    },
}

impl Lane {
    fn finish_at(
        &mut self,
        rows: &mut [Row],
        end: usize,
        column: usize,
        parent: usize,
        parent_color: u8,
        last_commit_end: usize,
    ) {
        let (start, merge_from, middle, color) = match std::mem::take(self) {
            Self::Empty => return,
            Self::First { start, color } => (start, None, column, color),
            Self::Merge { start, child } => {
                // Stay in our own lane if moving straight to the parent
                // would cross a commit already placed there.
                let middle = if start + 1 < last_commit_end {
                    column
                } else {
                    parent
                };
                (start, Some(child), middle, parent_color)
            }
        };
        for row in start..end {
            let from = if row == start {
                merge_from.unwrap_or(middle)
            } else {
                middle
            };
            let to = if row + 1 == end { parent } else { middle };
            // Merge bends just below its child (including a one-row edge);
            // checkout bends just above its parent. Interior segments are straight.
            let joint = if row == start && merge_from.is_some() {
                to
            } else {
                from
            };
            put(rows, row, false, from, joint, color);
            put(rows, row + 1, true, joint, to, color);
        }
    }
}

struct LaneSlot {
    active: Lane,
    // Palette color survives the active line and belongs to this lane index.
    palette: Option<u8>,
    // Exclusive end of the last commit placed on this lane (0 if unused).
    last_commit_end: usize,
}

// Linear history and ordinary two-way merges fit in the row itself.
// Both half-rows and incoming lanes spill only on the third item.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum Lines<T> {
    #[default]
    Empty,
    One(T),
    Pair([T; 2]),
    Many(Vec<T>),
}

impl<T: Copy> Lines<T> {
    fn as_slice(&self) -> &[T] {
        match self {
            Self::Empty => &[],
            Self::One(line) => std::slice::from_ref(line),
            Self::Pair(pair) => pair,
            Self::Many(lines) => lines,
        }
    }

    fn push(&mut self, line: T) {
        match self {
            Self::Empty => *self = Self::One(line),
            Self::One(first) => *self = Self::Pair([*first, line]),
            Self::Pair([first, second]) => {
                let mut lines = Vec::with_capacity(4);
                lines.extend([*first, *second, line]);
                *self = Self::Many(lines);
            }
            Self::Many(lines) => lines.push(line),
        }
    }
}

#[derive(Default)]
struct Graph<'a> {
    lanes: Vec<LaneSlot>,
    // Every lane strictly before this index is active. The candidate itself may be empty.
    first_candidate: usize,
    parent_to_lanes: HashMap<&'a str, Lines<usize>>,
    next_color: usize,
    rows: Vec<Row>,
}

impl<'a> Graph<'a> {
    fn first_empty_lane(&mut self) -> usize {
        let start = self.first_candidate;
        let candidate = self.lanes[start..]
            .iter()
            .position(|slot| matches!(slot.active, Lane::Empty))
            .map(|offset| start + offset)
            .unwrap_or_else(|| {
                self.lanes.push(LaneSlot {
                    active: Lane::Empty,
                    palette: None,
                    last_commit_end: 0,
                });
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
        let incoming = self.parent_to_lanes.remove(hash).unwrap_or_default();
        let columns = incoming.as_slice();
        let lane = columns
            .iter()
            .min()
            .copied()
            .unwrap_or_else(|| self.first_empty_lane());
        // Closing incoming lines may make a lower slot available again.
        self.first_candidate = self.first_candidate.min(lane);
        let color = self.lane_color(lane);
        // Every incoming line ends at this commit. Materialize this row first,
        // then draw closed lines in their original order.
        self.rows.push(Row {
            lane: display_lane(lane),
            color,
            ..Row::default()
        });
        let last_commit_end = self.lanes[lane].last_commit_end;
        for &column in columns {
            self.lanes[column].active.finish_at(
                &mut self.rows,
                row,
                column,
                lane,
                color,
                last_commit_end,
            );
        }
        drop(incoming);
        for (index, parent) in parents.into_iter().enumerate() {
            let (column, line) = if index == 0 {
                (lane, Lane::First { start: row, color })
            } else {
                (
                    self.first_empty_lane(),
                    Lane::Merge {
                        start: row,
                        child: lane,
                    },
                )
            };
            self.lanes[column].active = line;
            self.parent_to_lanes.entry(parent).or_default().push(column);
        }
        self.lanes[lane].last_commit_end = row + 1;
    }

    /// Lines to parents outside the loaded commits run off the bottom edge.
    fn finish(&mut self) {
        self.first_candidate = 0;
        let end = self.rows.len();
        for column in 0..self.lanes.len() {
            if matches!(self.lanes[column].active, Lane::Empty) {
                continue;
            }
            let color = self.lane_color(column);
            let slot = &mut self.lanes[column];
            slot.active.finish_at(
                &mut self.rows,
                end,
                column,
                column,
                color,
                slot.last_commit_end,
            );
        }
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

/// Rows of commits listed newest first, each with the hashes of its parents.
pub fn layout<'a, Parents>(commits: impl IntoIterator<Item = (&'a str, Parents)>) -> Vec<Row>
where
    Parents: IntoIterator<Item = &'a str>,
{
    let commits = commits.into_iter();
    let mut graph = Graph {
        rows: Vec::with_capacity(commits.size_hint().0),
        ..Graph::default()
    };
    for (hash, parents) in commits {
        graph.add(hash, parents);
    }
    graph.finish();
    graph.rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segment(from: u8, to: u8, color: u8) -> Segment {
        Segment { from, to, color }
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
