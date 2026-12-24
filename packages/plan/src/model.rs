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
        let Some(update) = Update::read(entry.at("tool")) else {
            // Plan only reads its own tool rows and the position of each user
            // turn. Keep other positions for splices, not their transcript data.
            if entry.str("role") == "user"
                && let Value::Object(fields) = entry
            {
                fields.retain(|key, _| key == "role");
            } else {
                *entry = Value::Null;
            }
            continue;
        };
        let tool = &mut entry["tool"];
        // Neither reader can select a rejected update. Keep the row and
        // user boundary: later splices address positions and replace whole rows.
        if update == Update::Rejected {
            *tool = Value::Null;
            continue;
        }
        let key = args_key(tool);
        if key == "effective_args"
            && let Some(original) = tool.get_mut("args")
        {
            *original = Value::Null;
        }
        if matches!(update, Update::Accepted | Update::Draft)
            && let Some(args) = tool.get_mut(key).and_then(Value::as_object_mut)
        {
            // The worker renders only step/status. Narrow the decoded copy;
            // legacy strings stay lazy, and an effective object stays chosen
            // even when its plan is malformed or empty.
            args.retain(|field, value| field == "plan" && value.is_array());
            if let Some(rows) = args.get_mut("plan").and_then(Value::as_array_mut) {
                rows.retain_mut(|row| {
                    if step_fields(row).is_none() {
                        return false;
                    }
                    if let Some(fields) = row.as_object_mut() {
                        fields.retain(|field, _| matches!(field.as_str(), "step" | "status"));
                    }
                    true
                });
                if rows.len() <= rows.capacity() / 4 {
                    rows.shrink_to_fit();
                }
            }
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

fn step_fields(step: &Value) -> Option<(&str, &str)> {
    Some((step.opt_str("step")?, step.opt_str("status")?))
}

pub(super) fn borrowed_steps(rows: &[Value]) -> impl Iterator<Item = Step<'_>> {
    rows.iter().filter_map(|step| {
        let (text, status) = step_fields(step)?;
        Some(Step {
            text: Cow::Borrowed(text),
            status: Status::parse(status),
        })
    })
}

// Badge-only reads and full snapshots count exactly the accepted steps.
fn count_completed(done: &mut usize) -> impl FnMut(&Step<'_>) {
    move |step| *done += usize::from(step.status == Status::Completed)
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
            Cow::Borrowed(args) => Self::from_steps(borrowed_steps(args.list("plan"))),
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

    pub(super) fn from_steps(steps: impl Iterator<Item = Step<'a>>) -> Self {
        let mut done = 0;
        let steps = steps.inspect(count_completed(&mut done)).collect();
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
    selected: Option<(&'a Value, &'s Selected)>,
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
        let selected = selected
            .as_ref()
            .and_then(|row| Some((entries.get(row.index)?.at("tool"), row)));
        CurrentTurn { selected, running }
    }
}

impl<'a> CurrentTurn<'a, '_> {
    // Both views share counts, but only the popup reads step text for display.
    // The raw rows stay borrowed (legacy string arguments are decoded once).
    pub(super) fn with_visible_rows<T>(self, render: impl FnOnce(&[Value]) -> T) -> Option<T> {
        let (tool, selected) = self.selected?;
        if let Some(&(done, total)) = selected.counts.get()
            && !visible(done, total, self.running)
        {
            return None;
        }
        let args = parsed_args(Cow::Borrowed(tool));
        let rows = args.list("plan");
        let &(done, total) = selected.counts.get_or_init(|| counts(rows));
        visible(done, total, self.running).then(|| render(rows))
    }

    pub(super) fn summary(self) -> Option<String> {
        let (tool, selected) = self.selected?;
        let &(done, total) = selected.counts.get_or_init(|| {
            let args = parsed_args(Cow::Borrowed(tool));
            counts(args.list("plan"))
        });
        visible(done, total, self.running).then(|| summary(done, total))
    }
}

fn counts(rows: &[Value]) -> (usize, usize) {
    let mut done = 0;
    let total = borrowed_steps(rows)
        .inspect(count_completed(&mut done))
        .count();
    (done, total)
}

#[cfg(test)]
mod retained_arguments_tests {
    use super::*;
    use proteus_extension::json;

    #[test]
    fn mounted_plan_keeps_only_the_chosen_visible_rows() {
        let detail = "unused 🧪".repeat(32_768);
        let payload = json!({"plan":[
            {"step":"ready","status":"completed","details":detail},
            {"step":"next","status":"pending","metadata":{"note":detail}},
            {"step":"later","status":"custom"},
            {"status":"completed","discard":detail},
            {"step":7,"status":"pending"},
            null
        ], "explanation":detail});
        let projected = json!({"plan":[
            {"step":"ready","status":"completed"},
            {"step":"next","status":"pending"},
            {"step":"later","status":"custom"}
        ]});
        for (key, input, expected) in [
            ("args", payload.clone(), projected.clone()),
            (
                "args",
                json!(payload.to_string()),
                json!(payload.to_string()),
            ),
            ("effective_args", payload.clone(), projected.clone()),
            (
                "effective_args",
                json!(payload.to_string()),
                json!(payload.to_string()),
            ),
            ("effective_args", json!("{unfinished"), json!("{unfinished")),
            (
                "effective_args",
                json!({"plan":[{"step":"unfinished"}]}),
                json!({"plan":[]}),
            ),
            ("effective_args", json!([]), json!([])),
            (
                "effective_args",
                json!({"plan":{"unused":detail}}),
                json!({}),
            ),
        ] {
            for status in ["running", "done"] {
                let mut row = json!({"role":"assistant","tool":{
                    "name":"update_plan","status":status,
                    "args":{"plan":[{"step":"must not reappear","status":"pending"}]},
                    "effective_args":null
                }});
                row["tool"][key] = input.clone();
                let before = Snapshot::from_tool(Cow::Borrowed(row.at("tool")));
                let mut compact = [row.clone()];
                compact_plan_inputs(&mut compact);
                assert_eq!(
                    Snapshot::from_tool(Cow::Borrowed(compact[0].at("tool"))),
                    before
                );
                assert_eq!(args_key(compact[0].at("tool")), key);
                let retained = &compact[0]["tool"][key];
                assert!(
                    retained == &expected,
                    "stored {key} in {status}: {} bytes, expected {}",
                    retained.to_string().len(),
                    expected.to_string().len()
                );
                if key == "effective_args" {
                    assert_eq!(compact[0]["tool"]["args"], Value::Null);
                }
                let once = compact.clone();
                compact_plan_inputs(&mut compact);
                assert_eq!(compact, once);
            }
        }
    }
}
