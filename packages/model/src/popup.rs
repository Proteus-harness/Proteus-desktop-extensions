//! The popup: model, reasoning stepper and extra session settings.
//! Адаптировано из Zed: crates/agent_ui/src/language_model_selector.rs.

use std::collections::BTreeMap;

use proteus_extension::ui::{
    Node, button, disclosure, muted, note, picker_from_matching, row, select_owned, stack, text,
};
use proteus_extension::{Host, Value, json};

use crate::settings::{self, ModelMenu, ModelRoute};

const POPUP_LAYOUT: &str = "widgets.popup_layout.v1";
pub(super) const STEPS_STATE: &str = "widgets.steps.state.v1";
const STEPS_EMPTY_LABEL: &str = "widgets.steps.empty_label.v1";

/// A settings example shares the client's display protocol, not its live Host.
#[derive(Clone, Copy)]
pub(super) struct StepStyle {
    state: bool,
    empty_label: bool,
}

impl StepStyle {
    pub(super) fn from_host(host: &Host) -> Self {
        Self {
            state: host.has_feature(STEPS_STATE),
            empty_label: host.has_feature(STEPS_EMPTY_LABEL),
        }
    }
}

// Projection-only tests do not need to retain a view's navigation.
#[cfg(test)]
pub fn render(host: &Host, mut models_open: bool) -> Value {
    render_view(host, &mut models_open)
}

pub fn render_view(host: &Host, models_open: &mut bool) -> Value {
    render_selected(
        &settings::model_selection(host),
        models_open,
        StepStyle::from_host(host),
    )
}

// A preview uses this same selection for its popup and badge, within one render.
pub(super) fn render_selected(
    selection: &settings::ModelSelection<'_>,
    models_open: &mut bool,
    style: StepStyle,
) -> Value {
    let host = selection.host;
    let layout = host.has_feature(POPUP_LAYOUT);
    let selected = selection.current.as_ref();
    let pending = selection.pending();
    let selected_name = selected.map(|model| model.name);
    let name = selected_name.unwrap_or("Model");
    let menu = settings::model_menu(selection);
    let can_choose_model = menu.is_some();
    let error = settings::catalog_error(host);
    // A pending switch owns a read-only preview, never the old model's controls.
    let controls = (!pending).then(|| {
        (
            settings::adjustable_stepper(host, selected),
            std::cell::LazyCell::new(|| settings::extra_selects(host)),
        )
    });
    let has_summary = controls
        .as_ref()
        .is_none_or(|(efforts, extra)| efforts.is_some() || extra.is_some());
    // A child picker belongs to this summary. A snapshot that removes
    // either page also retires the request, including for Escape/back.
    *models_open &= has_summary && can_choose_model;
    if let Some(error) = error
        && !can_choose_model
        && !has_summary
    {
        return Page::CatalogError.frame(
            layout,
            vec![
                text(name).with("single_line", true),
                text(settings::catalog_problem_title(false)).with("tone", "warning"),
                error_details("Подробности", error),
            ],
        );
    }
    let catalog_notice =
        error.map(|error| error_details(settings::catalog_problem_title(can_choose_model), error));
    if !has_summary || *models_open {
        let mut rows = if let Some(menu) = menu {
            let chooser = match menu {
                ModelMenu::Grouped(routes) => grouped_models(routes),
                ModelMenu::Legacy(menu) => {
                    let switching = menu.switching_routes();
                    let (common, choices) = menu.choices();
                    let title = match common {
                        Some(provider) if !provider.is_empty() => format!("Model · {provider}"),
                        _ => "Model".to_owned(),
                    };
                    match switching {
                        Some(route) => switching_legacy_picker(choices, route),
                        None => picker_from_matching(
                            "models",
                            choices,
                            |value| selected_name.is_some_and(|name| value == name),
                            "model",
                        ),
                    }
                    .with("title", title)
                }
            };
            vec![
                chooser
                    .with("back_action", has_summary.then_some("back"))
                    .with("placeholder", "Поиск Model")
                    .with("empty", "Подходящих Model нет"),
            ]
        } else {
            vec![
                text(name).with("single_line", true),
                muted("Выбор модели недоступен"),
            ]
        };
        rows.extend(catalog_notice);
        return Page::Models { back: has_summary }.frame(layout, rows);
    }
    let header = vec![if can_choose_model {
        button(name, "models")
            .with("icon", "chevron-right")
            .with("variant", "ghost")
            .with("hint", "Выбрать модель")
    } else {
        text(name)
    }];
    let mut rows = vec![row(header)];
    rows.extend(catalog_notice);
    let Some((efforts, mut extra)) = controls else {
        if style.state
            && let Some(preview) =
                selected.and_then(|model| settings::catalog_efforts(host, model)?.preview())
        {
            let options = preview.labels.into_iter().map(Value::from).collect();
            rows.push(steps(style, options, preview.selected).with("disabled", true));
        }
        return Page::Summary.frame(layout, rows);
    };
    if let Some(build) = efforts {
        let (labels, selection) = build();
        let shown = match selection {
            settings::EffortSelection::Selected(index) => Some(index),
            settings::EffortSelection::ByProvider => {
                rows.push(note("Уровень выбирает провайдер"));
                None
            }
            settings::EffortSelection::Unselected => None,
        };
        rows.push(steps(style, labels, shown));
    }
    for setting in extra.take().into_iter().flatten() {
        rows.push(select_owned(
            setting.id,
            setting.title,
            setting.choices(),
            setting.selected,
            &format!("setting:{}", setting.id),
        ));
    }
    Page::Summary.frame(layout, rows)
}

/// Only the model list can open as a child of the summary.
enum Page {
    CatalogError,
    Models { back: bool },
    Summary,
}

impl Page {
    fn frame(&self, layout: bool, rows: Vec<Value>) -> Value {
        let (transition, level) = match self {
            Self::CatalogError => ("catalog-error", "home"),
            Self::Models { back } => ("models", if *back { "child" } else { "home" }),
            Self::Summary => ("summary", "home"),
        };
        stack(rows).with("transition", transition).maybe(
            "popup_layout",
            layout.then(|| json!({"width": "fixed", "page": level})),
        )
    }
}

fn steps(style: StepStyle, options: Vec<Value>, selected: Option<usize>) -> Value {
    // A legacy renderer requires an index; this fallback is presentation only.
    let selected = selected.or_else(|| (!style.state).then_some(0));
    // Move final option labels into the widget rather than serializing them again.
    Value::Object(
        [
            ("type".into(), "steps".into()),
            ("id".into(), "reasoning".into()),
            ("options".into(), Value::Array(options)),
            ("selected".into(), selected.into()),
            ("action".into(), "effort".into()),
        ]
        .into_iter()
        .collect(),
    )
    .maybe(
        "empty_label",
        style.empty_label.then_some("Effort не выбран"),
    )
}

/// A bare choice belongs to the confirmed provider. If a request is already
/// switching away, keep its owner when the click is eventually handled.
fn switching_legacy_picker<'a>(
    choices: impl Iterator<Item = (&'a Value, std::borrow::Cow<'a, str>)>,
    route: impl Fn(&Value) -> (Value, bool),
) -> Value {
    model_picker(
        choices
            .map(|(value, label)| {
                let (route, selected) = route(value);
                Value::Object(
                    [
                        ("label".into(), label.into_owned().into()),
                        ("selected".into(), selected.into()),
                        ("value".into(), route),
                    ]
                    .into_iter()
                    .collect(),
                )
            })
            .collect(),
    )
}

fn model_picker(options: Vec<Value>) -> Value {
    json!({"type": "picker", "id": "models", "action": "model"})
        .with("options", Value::Array(options))
}

fn error_details(title: &str, error: &str) -> Value {
    disclosure("model-catalog-error", title, vec![note(error)])
}

fn provider_title(provider: &str) -> &str {
    match provider {
        "openai_codex" => "ChatGPT",
        "opencode" => "OpenCode",
        _ => provider,
    }
}

fn grouped_models<'a>(routes: impl Iterator<Item = (&'a str, ModelRoute<'a>)>) -> Value {
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    let mut count = 0;
    for (provider, route) in routes {
        count += 1;
        groups
            .entry((provider_title(provider), provider))
            .or_default()
            .push(route);
    }
    // Keep groups borrowed and build each final option once with exact map
    // capacity. Moving the array avoids a second serialization of the rows.
    let mut options = Vec::with_capacity(count);
    // The client groups adjacent rows by displayed text. If two visible
    // providers share a friendly name, show their actual IDs instead.
    let mut groups = groups.into_iter().peekable();
    let mut previous = None;
    while let Some(((title, provider), choices)) = groups.next() {
        let collision = previous == Some(title)
            || groups.peek().is_some_and(|((next, _), _)| *next == title);
        let group = if collision { provider } else { title };
        previous = Some(title);
        for route in choices {
            let value = Value::Object(
                [
                    ("provider".into(), provider.into()),
                    ("model".into(), route.name.into()),
                ]
                .into_iter()
                .collect(),
            );
            options.push(Value::Object(
                [
                    ("group".into(), group.into()),
                    ("label".into(), route.label().into()),
                    ("value".into(), value),
                    ("selected".into(), route.selected.into()),
                ]
                .into_iter()
                .collect(),
            ));
        }
    }
    model_picker(options).with("title", "Model")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stepper_negotiates_empty_selection_and_empty_label_independently() {
        for state in [false, true] {
            for label in [false, true] {
                let style = StepStyle {
                    state,
                    empty_label: label,
                };
                for index in [None, Some(1)] {
                    let widget = steps(style, vec!["low".into(), "high".into()], index);
                    assert_eq!(widget["selected"], json!(index.or((!state).then_some(0))));
                    assert_eq!(widget.get("empty_label").is_some(), label);
                }
            }
        }
    }

    #[test]
    fn reasoning_stepper_moves_already_owned_labels() {
        let options = vec![Value::from("Низкое"), Value::from("Высокое")];
        let source = options[0].as_str().unwrap().as_ptr();
        let widget = steps(StepStyle::from_host(&Host::default()), options, Some(1));
        assert_eq!(
            widget.to_string(),
            r#"{"type":"steps","id":"reasoning","options":["Низкое","Высокое"],"selected":1,"action":"effort"}"#,
        );
        assert_eq!(widget["options"][0].as_str().unwrap().as_ptr(), source);
    }

    #[test]
    fn only_the_nested_model_list_has_a_child_layout() {
        for (page, transition, level) in [
            (Page::CatalogError, "catalog-error", "home"),
            (Page::Models { back: false }, "models", "home"),
            (Page::Models { back: true }, "models", "child"),
            (Page::Summary, "summary", "home"),
        ] {
            for layout in [false, true] {
                let root = page.frame(layout, vec![text("row")]);
                assert_eq!(root["transition"], transition);
                assert_eq!(root["children"][0]["text"], "row");
                assert_eq!(
                    root.get("popup_layout").cloned(),
                    layout.then(|| json!({"width":"fixed","page":level}))
                );
            }
        }
    }

    #[test]
    fn stepper_sends_empty_label_only_to_supporting_hosts() {
        let mut host = Host::default();
        assert!(
            steps(StepStyle::from_host(&host), vec!["high".into()], None)
                .get("empty_label")
                .is_none()
        );
        host.features.insert(STEPS_EMPTY_LABEL.into());
        assert_eq!(
            steps(StepStyle::from_host(&host), vec!["high".into()], None)["empty_label"],
            "Effort не выбран"
        );
    }
}
