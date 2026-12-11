// Адаптировано из Zed: crates/git_ui/src/git_graph.rs
//! Lanes of a commit graph. Zed's `GraphData` assigns every commit a lane
//! and joins children to parents with lines of straight runs and curves; here
//! the lines are cut into the halves of rows the `lanes` widget draws.

use std::collections::HashMap;

/// Distinct line colors of the client palette.
pub const COLORS: usize = 8;
/// Lanes the widget accepts; wider graphs are squeezed into the last lane.
pub const LANES: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segment {
    pub from: usize,
    pub to: usize,
    pub color: usize,
}

/// One commit row: its dot and the lines above (`up`) and below (`down`) it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Row {
    pub lane: usize,
    pub color: usize,
    pub up: Vec<Segment>,
    pub down: Vec<Segment>,
}

// An open line follows its first parent straight down, or leaves a merge
// commit sideways. No intermediate segment exists until the parent is known.
#[derive(Debug, Default)]
enum Lane {
    #[default]
    Empty,
    First {
        start: usize,
        color: usize,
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
        parent_color: usize,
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
    palette: Option<usize>,
    // Exclusive end of the last commit placed on this lane (0 if unused).
    last_commit_end: usize,
}

enum Incoming {
    One(usize),
    Many(Vec<usize>),
}

impl Incoming {
    fn as_slice(&self) -> &[usize] {
        match self {
            Self::One(lane) => std::slice::from_ref(lane),
            Self::Many(lanes) => lanes,
        }
    }

    fn push(&mut self, lane: usize) {
        match self {
            Self::One(first) => {
                let mut lanes = Vec::with_capacity(4);
                lanes.extend([*first, lane]);
                *self = Self::Many(lanes);
            }
            Self::Many(lanes) => lanes.push(lane),
        }
    }
}

#[derive(Default)]
struct Graph<'a> {
    lanes: Vec<LaneSlot>,
    // Every lane strictly before this index is active. The candidate itself may be empty.
    first_candidate: usize,
    parent_to_lanes: HashMap<&'a str, Incoming>,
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

    fn lane_color(&mut self, lane: usize) -> usize {
        *self.lanes[lane].palette.get_or_insert_with(|| {
            let color = self.next_color;
            self.next_color = (self.next_color + 1) % COLORS;
            color
        })
    }

    fn add(&mut self, hash: &'a str, parents: impl IntoIterator<Item = &'a str>) {
        let row = self.rows.len();
        let incoming = self.parent_to_lanes.remove(hash);
        let columns = incoming.as_ref().map_or(&[][..], Incoming::as_slice);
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
            lane: lane.min(LANES - 1),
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
            self.parent_to_lanes
                .entry(parent)
                .and_modify(|lanes| lanes.push(column))
                .or_insert(Incoming::One(column));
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

fn put(halves: &mut [Row], index: usize, up: bool, from: usize, to: usize, color: usize) {
    let Some(row) = halves.get_mut(index) else {
        return;
    };
    let segment = Segment {
        from: from.min(LANES - 1),
        to: to.min(LANES - 1),
        color,
    };
    let list = if up { &mut row.up } else { &mut row.down };
    if !list.contains(&segment) {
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

    fn segment(from: usize, to: usize, color: usize) -> Segment {
        Segment { from, to, color }
    }

    #[test]
    fn a_linear_history_stays_on_one_lane() {
        let rows = layout([("c", vec!["b"]), ("b", vec!["a"]), ("a", vec![])]);
        assert!(rows.iter().all(|row| row.lane == 0 && row.color == 0));
        assert_eq!(rows[0].up, []);
        assert_eq!(rows[0].down, [segment(0, 0, 0)]);
        assert_eq!(rows[1].up, [segment(0, 0, 0)]);
        assert_eq!(rows[2].down, []);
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
        let lanes: Vec<usize> = rows.iter().map(|row| row.lane).collect();
        assert_eq!(lanes, [0, 0, 1, 0]);
        assert_eq!(rows[0].down, [segment(0, 0, 0), segment(0, 1, 1)]);
        assert!(rows[1].up.contains(&segment(1, 1, 1)));
        assert!(rows[1].down.contains(&segment(1, 1, 1)));
        let mut up = rows[2].up.clone();
        up.sort_by_key(|segment| segment.from);
        assert_eq!(up, [segment(0, 0, 0), segment(1, 1, 1)]);
        assert!(rows[2].down.contains(&segment(1, 1, 1)));
        assert!(rows[3].up.contains(&segment(1, 0, 1)));
        assert!(rows[3].up.contains(&segment(0, 0, 0)));
        assert_eq!(rows[3].down, []);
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
        assert_eq!(rows[1].up, [segment(0, 0, 0)]);
        assert_eq!(rows[1].down, [segment(0, 0, 0), segment(1, 1, 1)]);
    }

    #[test]
    fn a_short_merge_bends_straight_into_its_parent() {
        // The merged parent is the very next row on another lane.
        let rows = layout([("m", vec!["a", "b"]), ("b", vec!["a"]), ("a", vec![])]);
        assert_eq!(
            rows.iter().map(|row| row.lane).collect::<Vec<_>>(),
            [0, 1, 0]
        );
        assert!(rows[0].down.contains(&segment(0, 1, 1)));
        assert!(rows[1].up.contains(&segment(1, 1, 1)));
        assert!(rows[2].up.contains(&segment(1, 0, 1)));
        assert!(rows[2].up.contains(&segment(0, 0, 0)));
    }
}
