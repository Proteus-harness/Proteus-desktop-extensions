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
}

impl Status {
    fn parse(value: &str) -> Self {
        match value {
            "completed" => Self::Completed,
            "in_progress" => Self::InProgress,
            _ => Self::Pending,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step<'a> {
    pub text: Cow<'a, str>,
    pub status: Status,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Snapshot<'a> {
    pub steps: Vec<Step<'a>>,
    pub done: usize,
}

// Explicit empty or malformed effective arguments clear the old plan.
fn args_key(tool: &Value) -> &'static str {
    if tool
        .get("effective_args")
        .is_some_and(|value| !value.is_null())
    {
        "effective_args"
    } else {
        "args"
    }
}

impl<'a> Snapshot<'a> {
    pub fn from_tool(tool: &'a Value) -> Self {
        let args = tool.at(args_key(tool));
        if let Some(encoded) = args.as_str() {
            return Self::from_owned_args(serde_json::from_str(encoded).unwrap_or_default());
        }
        Self::from_steps(args.list("plan").iter().filter_map(|step| {
            Some(Step {
                text: Cow::Borrowed(step.opt_str("step")?),
                status: Status::parse(step.opt_str("status")?),
            })
        }))
    }

    fn from_owned_args(mut args: Value) -> Self {
        let Some(Value::Array(steps)) = args.get_mut("plan").map(Value::take) else {
            return Self {
                steps: Vec::new(),
                done: 0,
            };
        };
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
        format!("План {}/{}", self.done, self.steps.len())
    }
}

impl Snapshot<'static> {
    /// The compact API response is owned here; its text can become the cache.
    pub fn from_tool_owned(mut tool: Value) -> Self {
        let key = args_key(&tool);
        let args = tool.get_mut(key).map(Value::take).unwrap_or_default();
        let args = match args {
            Value::String(encoded) => serde_json::from_str(&encoded).unwrap_or_default(),
            other => other,
        };
        Self::from_owned_args(args)
    }
}

/// The latest accepted update is authoritative, even if it clears the plan.
/// Read only the current turn. Whole-chat mode has a separate authoritative
/// history source; the resident window must never stand in for it.
pub fn current_turn(entries: &[Value], running: bool) -> Option<Snapshot<'_>> {
    let tool = entries
        .iter()
        .rev()
        .take_while(|entry| entry.str("role") != "user")
        .map(|entry| entry.at("tool"))
        .find(|tool| {
            tool.str("name") == "update_plan" && !matches!(tool.str("status"), "failed" | "denied")
        })?;
    let plan = Snapshot::from_tool(tool);
    if plan.steps.is_empty() || (plan.done == plan.steps.len() && !running) {
        return None;
    }
    Some(plan)
}
