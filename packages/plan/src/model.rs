use std::borrow::Cow;

use proteus_extension::{Value, ValueExt};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Visibility {
    #[default]
    Current,
    Always,
}

impl Visibility {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "current" => Some(Self::Current),
            "always" => Some(Self::Always),
            _ => None,
        }
    }

    pub fn value(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::Always => "always",
        }
    }
}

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
    checked: Option<(u64, bool)>,
    index: Option<usize>,
}

impl CurrentTool {
    /// Each package instance belongs to one session. Its mounted views share
    /// this position (including a known miss), never a copied entry or plan.
    pub(super) fn find<'a>(
        &mut self,
        entries: &'a [Value],
        epoch: u64,
        running: bool,
    ) -> Option<&'a Value> {
        if self.checked != Some((epoch, running)) {
            self.index = entries
                .iter()
                .enumerate()
                .rev()
                .take_while(|(_, entry)| entry.str("role") != "user")
                .find(|(_, entry)| plan_update(entry.at("tool"), running))
                .map(|(index, _)| index);
            self.checked = Some((epoch, running));
        }
        entries.get(self.index?).map(|entry| entry.at("tool"))
    }
}

pub fn current_turn(tool: Option<&Value>, running: bool) -> Option<Snapshot<'_>> {
    let tool = tool?;
    if !running && let Some(rows) = tool.at(args_key(tool)).at("plan").as_array() {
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
    visible(plan.done, plan.steps.len(), running).then_some(plan)
}

pub fn current_summary(tool: Option<&Value>, running: bool) -> Option<String> {
    let args = parsed_args(tool?);
    // The badge needs the same validated counts, but no owned rows.
    let (done, total) = borrowed_steps(&args).fold((0, 0), |(done, total), step| {
        (
            done + usize::from(step.status == Status::Completed),
            total + 1,
        )
    });
    visible(done, total, running).then(|| summary(done, total))
}
