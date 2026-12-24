//! Window-scoped display preferences for indicators with optional data.

use crate::{Host, Result, Value, json};

use super::{Node, select_owned, setting_reset, setting_row, stack};

const HIDE: &str = "hide_when_empty";
const DISPLAY: &str = "ring_display";
const DISPLAY_FEATURE: &str = "surfaces.badge.ring_display.v1";
const FORMATS: [(&str, &str); 3] = [
    ("ring_number", "Кольцо с числом"),
    ("ring", "Только кольцо"),
    ("number", "Только процент"),
];

pub fn hide_when_empty(host: &Host, default: bool) -> bool {
    host.preferences()
        .get(HIDE)
        .and_then(Value::as_bool)
        .unwrap_or(default)
}

fn known_format(value: &Value) -> Option<(&'static str, &'static str)> {
    let requested = value.as_str()?;
    FORMATS.into_iter().find(|&(id, _)| id == requested)
}

pub fn ring(host: &Host, percent: f64, tone: &str) -> Value {
    let face = json!({"type":"ring", "percent":percent, "tone":tone});
    if host.has_feature(DISPLAY_FEATURE)
        && let Some((display, _)) = host.preferences().get(DISPLAY).and_then(known_format)
        && display != FORMATS[0].0
    {
        face.with("display", display)
    } else {
        face
    }
}

fn control<T: Copy + Into<Value>>(
    key: &str,
    choices: &[(T, &str)],
    (id, label): (T, &str),
) -> Value {
    let options = choices.iter().map(|&(id, label)| (id.into(), label.into()));
    select_owned(key, label, options, &id.into(), key)
}

fn offers_ring_display(host: &Host, configurable_ring: bool) -> bool {
    // A renderer may support every mode while an older client displays only
    // the default ring. Don't advertise or dispatch a setting it can't use.
    configurable_ring && host.has_feature(DISPLAY_FEATURE)
}

pub fn page(host: &Host, default_hide: bool, configurable_ring: bool) -> Value {
    const HIDDEN: (bool, &str) = (true, "Скрывать");
    const SHOWN: (bool, &str) = (false, "Показывать");
    let hide = hide_when_empty(host, default_hide);
    let visibility = setting_row(
        "badge-visibility",
        "При отсутствии данных",
        control(HIDE, &[HIDDEN, SHOWN], if hide { HIDDEN } else { SHOWN }),
    )
    .maybe(
        "reset",
        (hide != default_hide).then(|| setting_reset("reset_hide_when_empty")),
    );
    let mut rows = vec![visibility];
    if offers_ring_display(host, configurable_ring) {
        let selected = host
            .preferences()
            .get(DISPLAY)
            .and_then(known_format)
            .unwrap_or(FORMATS[0]);
        rows.push(
            setting_row(
                "badge-display",
                "Вид индикатора",
                control(DISPLAY, &FORMATS, selected),
            )
            .maybe(
                "reset",
                (selected.0 != FORMATS[0].0).then(|| setting_reset("reset_ring_display")),
            ),
        );
    }
    stack(rows)
}

pub fn action(
    host: &mut Host,
    action: &str,
    value: &Value,
    default_hide: bool,
    configurable_ring: bool,
) -> Result {
    match action {
        HIDE => {
            if let Some(hide) = value.as_bool() {
                host.set_visual_preference(HIDE, (hide != default_hide).then(|| json!(hide)))?;
            }
        }
        "reset_hide_when_empty" => host.set_visual_preference(HIDE, None)?,
        DISPLAY if offers_ring_display(host, configurable_ring) => {
            if let Some((display, _)) = known_format(value) {
                host.set_visual_preference(
                    DISPLAY,
                    (display != FORMATS[0].0).then(|| json!(display)),
                )?;
            }
        }
        "reset_ring_display" if offers_ring_display(host, configurable_ring) => {
            host.set_visual_preference(DISPLAY, None)?;
        }
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn older_hosts_do_not_offer_an_unusable_ring_format() {
    let mut host = Host::default();
    let layout = page(&host, true, true);
    let rows = layout["children"].as_array().unwrap();
    let display = rows.iter().any(|row| row["id"] == "badge-display");
    let unsupported_change = action(&mut host, DISPLAY, &json!("number"), true, true);
    let unsupported_reset = action(&mut host, "reset_ring_display", &Value::Null, true, true);
    assert_eq!(rows[0]["id"], "badge-visibility");
    assert_eq!(ring(&host, 50., "warning"),
        json!({"type":"ring","percent":50.,"tone":"warning"}));
    assert_eq!(
        (display, unsupported_change.is_ok(), unsupported_reset.is_ok()),
        (false, true, true),
        "older host exposed a ring control or tried to write its setting",
    );
}
