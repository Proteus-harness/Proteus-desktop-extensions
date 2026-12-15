use std::borrow::Cow;
use std::cell::OnceCell;

use proteus_extension::{Value, ValueExt};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Pending,
    InProgress,
    Completed,
    Unknown,
}

impl Status {
    fn parse(value: &str) -> Self {
        match value {
            "completed" => Self::Completed,
            "in_progress" => Self::InProgress,
            "pending" => Self::Pending,
            _ => Self::Unknown,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step<'a> {
    pub text: Cow<'a, str>,
    pub status: Status,
}

impl<'a> From<&'a Step<'_>> for Step<'a> {
    fn from(step: &'a Step<'_>) -> Self {
        Self {
            text: Cow::Borrowed(&step.text),
            status: step.status,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Snapshot<'a> {
    pub steps: Vec<Step<'a>>,
    pub done: usize,
}

// Explicit empty or malformed effective arguments clear the old plan.
pub(super) fn args_key(tool: &Value) -> &'static str {
    if tool
        .get("effective_args")
        .is_some_and(|value| !value.is_null())
    {
        "effective_args"
    } else {
        "args"
    }
}

pub(super) fn compact_plan_inputs(entries: &mut [Value]) {
    for entry in entries {
        let Some(tool) = entry.get_mut("tool") else {
            continue;
        };
        let Some(update) = Update::read(tool) else {
            continue;
        };
        // Neither reader can select a rejected update. Keep the row and
        // user boundary: later splices address positions and replace whole rows.
        if update == Update::Rejected {
            *tool = Value::Null;
        } else if args_key(tool) == "effective_args"
            && let Some(original) = tool.get_mut("args")
        {
            *original = Value::Null;
        }
    }
}

// Borrow resident rows; detach the compact API payload before decoding.
fn parsed_args(tool: Cow<'_, Value>) -> Cow<'_, Value> {
    let key = args_key(&tool);
    let args = match tool {
        Cow::Borrowed(tool) => Cow::Borrowed(tool.at(key)),
        Cow::Owned(mut tool) => Cow::Owned(tool.get_mut(key).map(Value::take).unwrap_or_default()),
    };
    match args.as_str() {
        Some(encoded) => Cow::Owned(serde_json::from_str(encoded).unwrap_or_default()),
        None => args,
    }
}

fn borrowed_steps(rows: &[Value], completed: bool) -> impl Iterator<Item = Step<'_>> {
    rows.iter().filter_map(move |step| {
        Some(Step {
            text: Cow::Borrowed(step.opt_str("step")?),
            status: if completed {
                Status::Completed
            } else {
                Status::parse(step.opt_str("status")?)
            },
        })
    })
}

fn visible(done: usize, total: usize, running: bool) -> bool {
    total != 0 && (done != total || running)
}

fn summary(done: usize, total: usize) -> String {
    format!("План {done}/{total}")
}

impl<'a> Snapshot<'a> {
    pub fn from_tool(tool: Cow<'a, Value>) -> Self {
        match parsed_args(tool) {
            Cow::Borrowed(args) => Self::from_steps(borrowed_steps(args.list("plan"), false)),
            Cow::Owned(args) => Self::from_owned_args(args),
        }
    }

    fn from_owned_args(mut args: Value) -> Self {
        let Some(Value::Array(steps)) = args.get_mut("plan").map(Value::take) else {
            return Self {
                steps: Vec::new(),
                done: 0,
            };
        };
        drop(args);
        Self::from_steps(steps.into_iter().filter_map(|mut step| {
            let status = Status::parse(step.opt_str("status")?);
            let Value::String(mut text) = step.get_mut("step")?.take() else {
                return None;
            };
            // The cache keeps accepted text, not the response's spare capacity.
            text.shrink_to_fit();
            Some(Step {
                text: Cow::Owned(text),
                status,
            })
        }))
    }

    fn from_steps(steps: impl Iterator<Item = Step<'a>>) -> Self {
        let mut done = 0;
        let steps = steps
            .inspect(|step| {
                if step.status == Status::Completed {
                    done += 1;
                }
            })
            .collect();
        Self { steps, done }
    }

    pub fn summary(&self) -> String {
        summary(self.done, self.steps.len())
    }
}

// Retention and selection use the same classification. Unknown statuses
// are not selected, but unlike known rejects leave their row compactable.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Update {
    Accepted,
    Draft,
    Rejected,
    Unknown,
}

impl Update {
    fn read(tool: &Value) -> Option<Self> {
        (tool.str("name") == "update_plan").then(|| match tool.str("status") {
            "done" => Self::Accepted,
            "running" => Self::Draft,
            "failed" | "denied" | "interrupted" => Self::Rejected,
            _ => Self::Unknown,
        })
    }

    fn selectable(self, drafts: bool) -> bool {
        self == Self::Accepted || (drafts && self == Self::Draft)
    }
}

pub(super) fn accepted_plan_update(tool: &Value) -> bool {
    Update::read(tool) == Some(Update::Accepted)
}

/// Read only the current turn. Preview a draft only while execution is active:
/// the execution state can settle before the retained tool rows change.
/// A successful empty update still clears the plan.
/// Whole-chat mode has its own authoritative history source.
#[derive(Default)]
pub(super) struct CurrentTool {
    newest: OnceCell<Option<Selected>>,
    // Only consulted if a draft masks an earlier update when execution settles.
    previous: OnceCell<Option<Selected>>,
}

// Counts belong to the selected row, not to the running flag or the surface.
struct Selected {
    index: usize,
    draft: bool,
    counts: OnceCell<(usize, usize)>,
}

/// Selection and visibility must use the same execution state.
#[derive(Clone, Copy)]
pub(super) struct CurrentTurn<'a, 's> {
    entries: &'a [Value],
    selected: Option<&'s Selected>,
    running: bool,
}

impl CurrentTool {
    /// Each package instance belongs to one session. Its mounted views share
    /// positions into the entries, never a copied entry or plan.
    pub(super) fn find<'a>(&self, entries: &'a [Value], running: bool) -> CurrentTurn<'a, '_> {
        let find = |end: usize, drafts: bool| {
            entries
                .get(..end)?
                .iter()
                .enumerate()
                .rev()
                .take_while(|(_, entry)| entry.str("role") != "user")
                .find_map(|(index, entry)| {
                    let update = Update::read(entry.at("tool"))?;
                    update.selectable(drafts).then_some(Selected {
                        index,
                        draft: update == Update::Draft,
                        counts: OnceCell::new(),
                    })
                })
        };
        let newest = self.newest.get_or_init(|| find(entries.len(), true));
        let selected = match newest {
            Some(row) if row.draft && !running => {
                self.previous.get_or_init(|| find(row.index, false))
            }
            _ => newest,
        };
        CurrentTurn {
            entries,
            selected: selected.as_ref(),
            running,
        }
    }
}

impl<'a> CurrentTurn<'a, '_> {
    pub(super) fn snapshot(self) -> Option<Snapshot<'a>> {
        let selected = self.selected?;
        let tool = self.entries.get(selected.index)?.at("tool");
        if let Some(&(done, total)) = selected.counts.get() {
            return visible(done, total, self.running)
                .then(|| Snapshot::from_tool(Cow::Borrowed(tool)));
        }
        let plan = if !self.running
            && let Some(rows) = tool.at(args_key(tool)).at("plan").as_array()
        {
            // An all-completed plan is hidden once the turn settles.
            let last = rows
                .iter()
                .rposition(|row| row.opt_str("status") != Some("completed"))?;
            let (mixed, finished) = rows.split_at(last + 1);
            Snapshot::from_steps(borrowed_steps(mixed, false).chain(borrowed_steps(finished, true)))
        } else {
            Snapshot::from_tool(Cow::Borrowed(tool))
        };
        let _ = selected.counts.set((plan.done, plan.steps.len()));
        visible(plan.done, plan.steps.len(), self.running).then_some(plan)
    }

    pub(super) fn summary(self) -> Option<String> {
        let selected = self.selected?;
        let tool = self.entries.get(selected.index)?.at("tool");
        let &(done, total) = selected.counts.get_or_init(|| {
            let args = parsed_args(Cow::Borrowed(tool));
            borrowed_steps(args.list("plan"), false).fold((0, 0), |(done, total), step| {
                (
                    done + usize::from(step.status == Status::Completed),
                    total + 1,
                )
            })
        });
        visible(done, total, self.running).then(|| summary(done, total))
    }
}
