//! The popup: model, reasoning stepper and extra session settings.
//! Адаптировано из Zed: crates/agent_ui/src/language_model_selector.rs.

use std::collections::{BTreeMap, BTreeSet};

use proteus_extension::ui::{
    Node, bar, button, disclosure, muted, note, picker_from_matching, row, select_owned, spacer,
    stack, text,
};
use proteus_extension::{Host, Value, ValueExt, json};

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

#[cfg(test)]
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
    let source = selection.source;
    let layout = source.has_feature(POPUP_LAYOUT);
    let selected = selection.current.as_ref();
    let pending = selection.pending();
    let selected_name = selected.map(|model| model.name);
    let name = selected_name.unwrap_or("Model");
    let menu = settings::model_menu(selection);
    let can_choose_model = menu.is_some();
    let error = settings::catalog_error(source);
    // A pending switch owns a read-only preview, never the old model's controls.
    let efforts = settings::adjustable_stepper(selection);
    let mut extra = std::cell::LazyCell::new(|| source.live().and_then(settings::extra_rows));
    let speed = if pending {
        None
    } else {
        source.live().and_then(settings::speed)
    };
    let has_summary = pending || efforts.is_some() || speed.is_some() || extra.is_some();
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
                ModelMenu::Grouped(routes) => grouped_models(source, routes, |provider| {
                    settings::provider_label(source, provider)
                        .unwrap_or_else(|| provider_title(provider))
                }),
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
    let model = if can_choose_model {
        button(name, "models")
            .with("icon", "chevron-right")
            .with("variant", "ghost")
            .with("hint", "Выбрать модель")
    } else {
        text(name)
    };
    let mut rows = vec![summary_header(
        model,
        speed,
        source.has_feature("widgets.controls.v1"),
    )];
    if selection.queued {
        rows.push(note("Модель сменится после ответа"));
    }
    rows.extend(catalog_notice);
    if pending {
        if style.state
            && let Some((labels, index)) =
                selected.and_then(|model| selection.catalog()?.preview(source, model))
        {
            rows.push(steps(style, labels, index).with("disabled", true));
        }
        return Page::Summary.frame(layout, rows);
    }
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
        if let [label] = labels.as_slice() {
            rows.push(
                button(
                    &format!("Effort · {}", label.as_str().unwrap_or_default()),
                    "effort",
                )
                .with("value", 0)
                .with("disabled", shown.is_some()),
            );
        } else {
            rows.push(steps(style, labels, shown));
        }
    }
    rows.extend(extra.take().into_iter().flatten());
    Page::Summary.frame(layout, rows)
}

/// Reserve the right edge for the tier. The model name can shrink without
/// moving the buttons or adding another row above the reasoning control.
fn summary_header(model: Value, speed: Option<settings::Speed<'_>>, compact: bool) -> Value {
    let Some(speed) = speed else {
        return row(vec![model]);
    };
    let mut header = vec![model];
    if compact {
        header.push(spacer());
    }
    let action = format!("setting:{}", speed.id);
    // The descriptor names the wire mode (e.g. `priority` on Codex),
    // while actions must still use the advertised session value (`fast`).
    // An older host may instead expose its internal default caption.
    let caption = |opt: &Value| {
        let name = opt.str("name");
        match (opt.str("value"), name) {
            (settings::DEFAULT, "Профиль" | "По умолчанию" | settings::DEFAULT | "") => {
                "default".to_owned()
            }
            _ => name.to_owned(),
        }
    };
    // Two compact choices (or auto/fast/flex) fit beside a model in the
    // 280px popup. Wider sets use one selector, never a second speed row.
    let explicit = speed.options.iter().any(|v| v.str("value") == "default");
    if !explicit
        && speed.options.len() <= 3
        && speed
            .options
            .iter()
            .map(|v| v.str("name").chars().count())
            .sum::<usize>()
            <= 15
    {
        for option in speed.options {
            header.push(
                button(&caption(option), &action)
                    .with("selected", option.at("value") == speed.selected)
                    .with("disabled", speed.pending)
                    .with("value", option.at("value").clone())
                    .maybe("hint", option.opt_str("description")),
            );
        }
    } else {
        let current = speed
            .options
            .iter()
            .find(|v| v.at("value") == speed.selected)
            .map(caption)
            .unwrap_or_else(|| "service_tier".to_owned());
        let choices = speed.options.iter().map(|v| {
            let mut name = caption(v);
            // The connection's tier can also be pinned explicitly. Distinguish
            // resetting to it from pinning it, without replacing the API name.
            if explicit && v.str("value") == settings::DEFAULT {
                name.push_str(" ↩");
            }
            (v.at("value").clone(), name)
        });
        header.push(select_owned(
            speed.id,
            &current,
            choices,
            speed.selected,
            &action,
        ));
    }
    if compact {
        bar(header).with("border", false)
    } else {
        row(header)
    }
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
    Value::from_iter([
        ("type", "steps".into()),
        ("id", "reasoning".into()),
        ("options", Value::Array(options)),
        ("selected", selected.into()),
        ("action", "effort".into()),
    ])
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
                Value::from_iter([
                    ("label", Value::String(label.into_owned())),
                    ("selected", selected.into()),
                    ("value", route),
                ])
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

fn grouped_models<'a>(
    source: settings::Source<'_>,
    routes: impl Iterator<Item = (&'a str, ModelRoute<'a>)>,
    mut provider_title: impl FnMut(&'a str) -> &'a str,
) -> Value {
    let mut providers = BTreeMap::<_, Vec<_>>::new();
    let mut count = 0;
    for (provider, route) in routes {
        count += 1;
        providers.entry(provider).or_default().push(route);
    }
    // The label is a window preference shared by all models of a provider.
    // Resolve it after grouping, then order by the original (title, ID) key.
    let mut groups: Vec<_> = providers
        .into_iter()
        .map(|(provider, models)| ((provider_title(provider), provider), models))
        .collect();
    groups.sort_unstable_by_key(|(key, _)| *key);
    // Keep groups borrowed and build each final option once with exact map
    // capacity. Moving the array avoids a second serialization of the rows.
    let mut options = Vec::with_capacity(count);
    // The client groups adjacent rows by displayed text. Reserve visible
    // provider IDs before falling back to them: a friendly title equal to an
    // ID could otherwise join the very group this fallback is separating.
    let provider_ids = (groups.len() > 1).then(|| {
        groups
            .iter()
            .map(|((_, provider), _)| *provider)
            .collect::<BTreeSet<_>>()
    });
    let mut groups = groups.into_iter().peekable();
    let mut previous = None;
    while let Some(((title, provider), mut choices)) = groups.next() {
        settings::order(source, provider, &mut choices, |route| route.name);
        let collision = previous == Some(title)
            || groups.peek().is_some_and(|((next, _), _)| *next == title)
            || (title != provider && provider_ids.as_ref().is_some_and(|ids| ids.contains(title)));
        let group = if collision { provider } else { title };
        previous = Some(title);
        for route in choices {
            let value = Value::from_iter([("provider", provider), ("model", route.name)]);
            options.push(Value::from_iter([
                ("group", group.into()),
                ("label", route.label().into()),
                ("value", value),
                ("selected", route.selected.into()),
            ]));
        }
    }
    model_picker(options).with("title", "Model")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_large_model_picker_resolves_each_provider_title_only_once() {
        let config = json!({"model_options": (0..2048).map(|i| json!({
            "provider": if i % 2 == 0 { "backend-z" } else { "backend-a" },
            "name": format!("model-{i:04}")
        })).collect::<Vec<_>>()});
        let source = settings::Source::Example {
            config: &config,
            grouped: true,
        };
        let routes = settings::grouped_routes(source, None).unwrap();
        let mut resolved = Vec::new();
        let picker = grouped_models(source, routes, |provider| {
            resolved.push(provider);
            if provider == "backend-z" {
                "A first"
            } else {
                "Z last"
            }
        });
        let options = picker["options"].as_array().unwrap();
        assert_eq!(options.len(), 2048);
        for (group, title, provider) in [
            (&options[..1024], "A first", "backend-z"),
            (&options[1024..], "Z last", "backend-a"),
        ] {
            assert!(group.iter().all(|row| {
                row["group"] == title
                    && row["value"]["provider"] == provider
                    && row["selected"] == false
            }));
        }
        assert_eq!(resolved.len(), 2, "provider title lookups");
        assert!(resolved.contains(&"backend-a") && resolved.contains(&"backend-z"));
    }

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
