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
        if tool.str("name") != "update_plan" {
            continue;
        }
        // Neither reader can select a rejected update. Keep the row and
        // user boundary: later splices address positions and replace whole rows.
        if matches!(tool.str("status"), "failed" | "denied" | "interrupted") {
            *tool = Value::Null;
        } else if args_key(tool) == "effective_args"
            && let Some(original) = tool.get_mut("args")
        {
            *original = Value::Null;
        }
    }
}

fn parsed_args(tool: &Value) -> Cow<'_, Value> {
    let args = tool.at(args_key(tool));
    match args.as_str() {
        Some(encoded) => Cow::Owned(serde_json::from_str(encoded).unwrap_or_default()),
        None => Cow::Borrowed(args),
    }
}

fn borrowed_steps(args: &Value) -> impl Iterator<Item = Step<'_>> {
    borrowed_rows(args.list("plan"))
}

fn borrowed_rows(rows: &[Value]) -> impl Iterator<Item = Step<'_>> {
    rows.iter().filter_map(|step| {
        Some(Step {
            text: Cow::Borrowed(step.opt_str("step")?),
            status: Status::parse(step.opt_str("status")?),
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
    pub fn from_tool(tool: &'a Value) -> Self {
        match parsed_args(tool) {
            Cow::Borrowed(args) => Self::from_steps(borrowed_steps(args)),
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

impl Snapshot<'static> {
    /// The compact API response is owned here; its text can become the cache.
    pub fn from_tool_owned(mut tool: Value) -> Self {
        let key = args_key(&tool);
        let args = tool.get_mut(key).map(Value::take).unwrap_or_default();
        drop(tool);
        let args = match args {
            Value::String(encoded) => serde_json::from_str(&encoded).unwrap_or_default(),
            other => other,
        };
        Self::from_owned_args(args)
    }
}

fn plan_update(tool: &Value, allow_running: bool) -> bool {
    tool.str("name") == "update_plan"
        && match tool.str("status") {
            "done" => true,
            "running" => allow_running,
            _ => false,
        }
}

/// Match the compact saved-plan projection: only a successful tool result.
pub(super) fn accepted_plan_update(tool: &Value) -> bool {
    plan_update(tool, false)
}

/// Read only the current turn. Preview a draft only while execution is active:
/// the execution state can settle before the retained tool rows change.
/// A successful empty update still clears the plan.
/// Whole-chat mode has its own authoritative history source.
#[derive(Default)]
pub(super) struct CurrentTool {
    epoch: u64,
    // Both lookup policies share the entries; neither evicts the other.
    // An initialized None is a known miss for this revision.
    positions: [OnceCell<Option<Selected>>; 2],
}

// Counts belong to the selected row, not a view. Only a badge asks for them;
// never retain parsed arguments or a second copy of the step labels.
struct Selected {
    index: usize,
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
    pub(super) fn find<'a>(
        &mut self,
        entries: &'a [Value],
        epoch: u64,
        running: bool,
    ) -> CurrentTurn<'a, '_> {
        if self.epoch != epoch {
            self.positions = Default::default();
            self.epoch = epoch;
        }
        let selected = self.positions[usize::from(running)].get_or_init(|| {
            entries
                .iter()
                .enumerate()
                .rev()
                .take_while(|(_, entry)| entry.str("role") != "user")
                .find(|(_, entry)| plan_update(entry.at("tool"), running))
                .map(|(index, _)| Selected {
                    index,
                    counts: OnceCell::new(),
                })
        });
        CurrentTurn {
            entries,
            selected: selected.as_ref(),
            running,
        }
    }
}

impl<'a> CurrentTurn<'a, '_> {
    pub(super) fn snapshot(self) -> Option<Snapshot<'a>> {
        let tool = self.entries.get(self.selected?.index)?.at("tool");
        if !self.running
            && let Some(rows) = tool.at(args_key(tool)).at("plan").as_array()
        {
            // An all-completed plan is hidden once the turn settles.
            let last = rows
                .iter()
                .rposition(|row| row.opt_str("status") != Some("completed"))?;
            let (mixed, finished) = rows.split_at(last + 1);
            let suffix = finished.iter().filter_map(|row| {
                Some(Step {
                    text: Cow::Borrowed(row.opt_str("step")?),
                    status: Status::Completed,
                })
            });
            let plan = Snapshot::from_steps(borrowed_rows(mixed).chain(suffix));
            return visible(plan.done, plan.steps.len(), false).then_some(plan);
        }
        let plan = Snapshot::from_tool(tool);
        visible(plan.done, plan.steps.len(), self.running).then_some(plan)
    }

    pub(super) fn summary(self) -> Option<String> {
        let selected = self.selected?;
        let tool = self.entries.get(selected.index)?.at("tool");
        let &(done, total) = selected.counts.get_or_init(|| {
            let args = parsed_args(tool);
            borrowed_steps(&args).fold((0, 0), |(done, total), step| {
                (
                    done + usize::from(step.status == Status::Completed),
                    total + 1,
                )
            })
        });
        visible(done, total, self.running).then(|| summary(done, total))
    }
}
