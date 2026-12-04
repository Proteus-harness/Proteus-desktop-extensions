//! Presentation facts of the /analysis contract: titles, statuses, metrics, formatting.

use std::borrow::Cow;

use proteus_extension::{Value, ValueExt, exact};

pub const ERROR: &str = "Ошибка";
pub const MISSING: &str = "Нет результата";
pub const UNCHANGED: &str = "Без изменений";
pub const DONE: &str = "Готово";

/// Step kinds in display order with their names.
pub const KINDS: [(&str, &str); 4] = [
    ("model", "Model"),
    ("tool", "Инструмент"),
    ("compaction", "Context"),
    ("hook", "Хуки"),
];

pub fn kind_name(kind: &str) -> &str {
    KINDS
        .iter()
        .find(|(known, _)| *known == kind)
        .map_or(kind, |(_, name)| name)
}

pub fn turn_status(status: &str) -> Option<&'static str> {
    Some(match status {
        "unsettled" => "Нет завершения",
        "success" => "Завершён",
        "error" => "Ошибка",
        "canceled" => "Отменён",
        "timeout" => "Таймаут",
        _ => return None,
    })
}

fn hook_name(event: &str) -> Option<&'static str> {
    Some(match event {
        "turn_started" => "Начало хода",
        "before_tool_selection" => "Отбор инструментов",
        "before_context" => "Подготовка контекста",
        "before_model" => "Перед запросом модели",
        "before_tool" => "Перед инструментом",
        "after_tool" => "После инструмента",
        "before_stop" => "Проверка завершения",
        "turn_settled" => "Завершение хода",
        _ => return None,
    })
}

pub fn turn_tone(status: Option<&str>) -> &'static str {
    match status {
        Some("success") => "success",
        Some("unsettled") => "warning",
        _ => "danger",
    }
}

/// Borrow the fields common to step metrics, labels and details once.
pub struct Step<'a> {
    pub data: &'a Value,
    pub kind: &'a str,
}

impl<'a> Step<'a> {
    pub fn new(step: &'a Value) -> Self {
        let data = step.at("data");
        Self {
            data,
            kind: data.str("kind"),
        }
    }

    pub fn title(&self) -> Cow<'a, str> {
        let data = self.data;
        match self.kind {
            "model" => {
                let origin = if data.str("origin") == "auxiliary" {
                    "вспомогательный"
                } else {
                    "основной"
                };
                Cow::Owned(format!(
                    "{} · {origin} запрос",
                    data.at("request").at("model").str("model")
                ))
            }
            "tool" => Cow::Borrowed(data.at("call").str("name")),
            "compaction" => Cow::Borrowed("Сжатие истории"),
            _ => {
                let event = data.at("trace").at("input").at("event").str("event");
                Cow::Borrowed(hook_name(event).unwrap_or(event))
            }
        }
    }

    fn has_error(&self) -> bool {
        let data = self.data;
        match self.kind {
            "model" => {
                data.at("failure").truthy() || data.at("response").str("finish_reason") == "Error"
            }
            "tool" => !data.at("result").is_null() && !data.at("result").at("ok").truthy(),
            "hook" => data
                .at("trace")
                .list("steps")
                .iter()
                .any(|item| item.at("outcome").str("status") == "failed"),
            _ => false,
        }
    }

    pub fn status(&self) -> &'static str {
        if self.has_error() {
            return ERROR;
        }
        let data = self.data;
        match self.kind {
            "model" if data.at("response").is_null() => MISSING,
            "tool" if data.at("result").is_null() => MISSING,
            "compaction" if !data.at("report").at("changed").truthy() => UNCHANGED,
            _ => DONE,
        }
    }
}

pub fn tone(state: &str) -> &'static str {
    match state {
        ERROR => "danger",
        MISSING => "warning",
        _ => "muted",
    }
}

pub fn is_problem(state: &str) -> bool {
    matches!(state, ERROR | MISSING)
}

/// The step shown after loading a turn: the first failure, else the first step.
pub fn default_step(steps: &[Value]) -> Option<i64> {
    steps
        .iter()
        .find(|step| Step::new(step).has_error())
        .or(steps.first())
        .and_then(|step| step.i64("sequence"))
}

#[derive(Debug, Default, PartialEq)]
pub struct Metrics {
    pub models: usize,
    pub tools: usize,
    pub errors: usize,
    pub missing: usize,
    pub with_usage: usize,
    pub input: i64,
    pub output: i64,
}

impl Metrics {
    pub fn observe(&mut self, step: &Step<'_>, failed: bool) {
        let data = step.data;
        self.errors += usize::from(failed);
        match step.kind {
            "model" => {
                self.models += 1;
                self.missing +=
                    (data.at("response").is_null() && !data.at("failure").truthy()) as usize;
                let usage = data.at("response").at("usage");
                if usage.truthy() {
                    self.with_usage += 1;
                    self.input += usage.i64("input_tokens").unwrap_or(0);
                    self.output += usage.i64("output_tokens").unwrap_or(0);
                }
            }
            "tool" => {
                self.tools += 1;
                self.missing += data.at("result").is_null() as usize;
            }
            _ => {}
        }
    }
}

pub fn metrics(steps: &[Value]) -> Metrics {
    let mut summary = Metrics::default();
    for step in steps {
        let step = Step::new(step);
        summary.observe(&step, step.has_error());
    }
    summary
}

pub fn usage_text(summary: &Metrics) -> String {
    if summary.with_usage == 0 {
        return "нет данных".to_owned();
    }
    format!(
        "{} / {}",
        exact(Some(summary.input)),
        exact(Some(summary.output))
    )
}

/// Groups thousands with a narrow space: `12 345`.
pub fn number(value: &Value) -> String {
    match value {
        Value::Null => "—".to_owned(),
        value => value
            .as_i64()
            .map(|value| exact(Some(value)))
            .unwrap_or_else(|| value.to_string()),
    }
}

pub fn duration(start: &Value, end: &Value) -> String {
    match (start.as_f64(), end.as_f64()) {
        (Some(start), Some(end)) => format!("{:.2} с", (end - start).max(0.) / 1000.),
        _ => "—".to_owned(),
    }
}

pub fn turn_duration(steps: &[Value]) -> String {
    match (steps.first(), steps.last()) {
        (Some(first), Some(last)) => duration(first.at("started_at_ms"), last.at("finished_at_ms")),
        _ => "—".to_owned(),
    }
}
