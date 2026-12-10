//! The popup: model, reasoning stepper and extra session settings.
//! Адаптировано из Zed: crates/agent_ui/src/language_model_selector.rs.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use proteus_extension::ui::{
    Node, button, disclosure, muted, note, picker_from, row, select_owned, stack, text,
};
use proteus_extension::{Host, Value, ValueExt, json};

use crate::settings::{self, STEPS_STATE, SelectedModel};

const POPUP_LAYOUT: &str = "widgets.popup_layout.v1";
const STEPS_EMPTY_LABEL: &str = "widgets.steps.empty_label.v1";

pub fn render(host: &Host, models_open: bool) -> Value {
    let selected = settings::selected_model(host);
    let name = selected.as_ref().map_or("Model", |model| model.name);
    let grouped = settings::grouped_routes(host, selected.as_ref());
    let options = settings::model_choices(host.setting("model"));
    let can_choose_model = grouped.is_some() || !options.is_empty();
    let error = settings::catalog_error(host);
    let pending = host.pending_setting("model").is_some();
    let steps_state = host.has_feature(STEPS_STATE);
    let mut efforts = settings::unique_efforts(host).peekable();
    let first_effort = efforts.next();
    let stepper = first_effort.is_some() && efforts.peek().is_some();
    let mut extra = settings::extra(host).peekable();
    let has_summary = pending || stepper || extra.peek().is_some();
    if let Some(error) = error
        && !can_choose_model
        && !has_summary
    {
        return page(
            host,
            "catalog-error",
            false,
            vec![
                text(name).with("single_line", true),
                text("Каталог моделей недоступен").with("tone", "warning"),
                error_details("Подробности", error),
            ],
        );
    }
    if !has_summary || (models_open && can_choose_model) {
        let back = has_summary;
        let mut rows = if let Some(routes) = grouped {
            vec![grouped_models(routes, selected.as_ref(), back)]
        } else {
            models(host, options, name, back)
        };
        if let Some(error) = error {
            rows.push(error_details(
                settings::catalog_problem_title(can_choose_model),
                error,
            ));
        }
        return page(host, "models", back, rows);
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
    if let Some(error) = error {
        rows.push(error_details(
            settings::catalog_problem_title(can_choose_model),
            error,
        ));
    }
    if pending {
        if steps_state
            && let Some(efforts) = selected
                .as_ref()
                .map(|model| settings::catalog_efforts(host, model))
        {
            let options = efforts.options();
            let default = efforts.default();
            if options.len() >= 2 {
                let shown = default
                    .and_then(|default| options.iter().position(|option| *option == default));
                rows.push(
                    steps(host, options.into_iter().map(Value::from).collect(), shown)
                        .with("disabled", true),
                );
            }
        }
        return page(host, "summary", false, rows);
    }
    if stepper {
        let efforts: Vec<_> = first_effort.into_iter().chain(efforts).collect();
        let shown = settings::effort_position(host, &efforts, selected.as_ref());
        if shown.is_none() && settings::by_profile(host) {
            rows.push(note("Уровень выбирает провайдер"));
        }
        rows.push(steps(
            host,
            efforts
                .into_iter()
                .map(|option| option.at("name").clone())
                .collect(),
            if steps_state {
                shown
            } else {
                shown.or(Some(0))
            },
        ));
    }
    let mut first_values = None;
    while let Some(setting) = extra.next() {
        let id = setting.str("id");
        let control = setting.at("control");
        let choices = control
            .list("options")
            .iter()
            .map(|option| (option.at("value").clone(), option.str("name").to_owned()));
        let effective = || {
            host.pending_setting(id)
                .unwrap_or_else(|| control.at("value"))
        };
        // The first select for an ID owns the fallback value, even when the
        // popup shows a repeated ID. A single row needs no temporary index.
        let selected = if first_values.is_none() && extra.peek().is_none() {
            effective()
        } else {
            *first_values
                .get_or_insert_with(HashMap::new)
                .entry(id)
                .or_insert_with(effective)
        };
        rows.push(select_owned(
            id,
            setting.str("name"),
            choices,
            selected,
            &format!("setting:{id}"),
        ));
    }
    page(host, "summary", false, rows)
}

fn page(host: &Host, transition: &str, child: bool, rows: Vec<Value>) -> Value {
    stack(rows).with("transition", transition).maybe(
        "popup_layout",
        host.has_feature(POPUP_LAYOUT)
            .then(|| json!({"width": "fixed", "page": if child { "child" } else { "home" }})),
    )
}

fn steps(host: &Host, options: Vec<Value>, selected: Option<usize>) -> Value {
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
        host.has_feature(STEPS_EMPTY_LABEL)
            .then_some("Effort не выбран"),
    )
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
    routes: impl Iterator<Item = (&'a str, &'a str, &'a Value)>,
    selected: Option<&SelectedModel<'_>>,
    back: bool,
) -> Value {
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    let mut seen = BTreeSet::new();
    for (provider, model, entry) in routes {
        if seen.insert((provider, model)) {
            let group = provider_title(provider);
            let label = entry
                .opt_str("label")
                .filter(|label| !label.is_empty())
                .unwrap_or(model);
            groups
                .entry((group, provider))
                .or_default()
                .push((model, label));
        }
    }
    // Keep groups borrowed and build each final option once with exact map
    // capacity. Moving the array avoids a second serialization of the rows.
    let count = seen.len();
    drop(seen);
    let mut options = Vec::with_capacity(count);
    for ((group, provider), choices) in groups {
        for (model, label) in choices {
            let value = Value::Object(
                [
                    ("provider".into(), provider.into()),
                    ("model".into(), model.into()),
                ]
                .into_iter()
                .collect(),
            );
            let picked = selected.is_some_and(|current| current.matches(provider, model));
            options.push(Value::Object(
                [
                    ("group".into(), group.into()),
                    ("label".into(), label.into()),
                    ("value".into(), value),
                    ("selected".into(), picked.into()),
                ]
                .into_iter()
                .collect(),
            ));
        }
    }
    picker_header(
        json!({"type": "picker", "id": "models", "action": "model"})
            .with("options", Value::Array(options)),
        "Model",
        back,
    )
}

fn models(host: &Host, options: &[Value], name: &str, back: bool) -> Vec<Value> {
    if options.is_empty() {
        return vec![
            text(name).with("single_line", true),
            muted("Выбор модели недоступен"),
        ];
    }
    let catalog = settings::config(host).list("model_options");
    let common = catalog
        .first()
        .map(|item| item.str("provider"))
        .filter(|first| catalog.iter().all(|item| item.str("provider") == *first));
    let title = match common {
        Some(provider) if !provider.is_empty() => format!("Model · {provider}"),
        _ => "Model".to_owned(),
    };
    // In a mixed catalog only advertised choices need provider prefixes.
    let providers = if common.is_none() {
        first_providers(catalog, options)
    } else {
        HashMap::new()
    };
    let choices = options.iter().map(|option| {
        let value = option.at("value");
        let name = option.str("name");
        let label = match providers.get(value).copied().flatten() {
            Some(provider) => std::borrow::Cow::Owned(format!("{provider}/{name}")),
            None => std::borrow::Cow::Borrowed(name),
        };
        (value, label)
    });
    vec![picker_header(
        picker_from("models", choices, &json!(name), "model"),
        &title,
        back,
    )]
}

/// Keep first catalog matches, but do not index an unbounded catalog for a
/// short menu. A catalog with many duplicate names stays on the small map.
fn first_providers<'a>(
    catalog: &'a [Value],
    options: &'a [Value],
) -> HashMap<&'a Value, Option<&'a str>> {
    let mut catalog = catalog.iter();
    let mut providers = HashMap::new();
    for item in catalog.by_ref() {
        providers
            .entry(item.at("name"))
            .or_insert_with(|| Some(item.str("provider")));
        if providers.len() == options.len() {
            break;
        }
    }
    if catalog.len() == 0 {
        return providers;
    }

    // Carry resolved choices across; the remaining catalog is read only once.
    let mut wanted = HashMap::new();
    for option in options {
        let value = option.at("value");
        wanted.insert(value, providers.get(value).copied().flatten());
    }
    drop(providers);
    let mut missing = wanted
        .values()
        .filter(|provider| provider.is_none())
        .count();
    for item in catalog {
        if missing == 0 {
            break;
        }
        if let Some(slot @ None) = wanted.get_mut(item.at("name")) {
            *slot = Some(item.str("provider"));
            missing -= 1;
        }
    }
    wanted
}

fn picker_header(chooser: Value, title: &str, back: bool) -> Value {
    chooser
        .with("title", title)
        .with("back_action", back.then_some("back"))
        .with("placeholder", "Поиск Model")
        .with("empty", "Подходящих Model нет")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_picker_keeps_first_matches_on_both_sides_of_its_index_limit() {
        let catalog = json!([
            {"name":"a", "provider":""}, {"name":"x","provider":"X"},
            {"name":"y","provider":"Y"}, {"name":"z","provider":"Z"},
            {"name":"a","provider":"later"}, {"name":"b","provider":"B"},
            {"name":"b","provider":"later"}
        ]);
        let options = json!([{"value":"a"}, {"value":"b"}, {"value":"b"}, {"value":"missing"}]);
        let labels = first_providers(catalog.as_array().unwrap(), options.as_array().unwrap());
        assert_eq!(labels.len(), 3);
        assert_eq!(labels[&options[0]["value"]], Some(""));
        assert_eq!(labels[&options[1]["value"]], Some("B"));
        assert_eq!(labels[&options[3]["value"]], None);
    }

    #[test]
    fn reasoning_stepper_moves_already_owned_labels() {
        let options = vec![Value::from("Низкое"), Value::from("Высокое")];
        let source = options[0].as_str().unwrap().as_ptr();
        let widget = steps(&Host::default(), options, Some(1));
        assert_eq!(
            widget.to_string(),
            r#"{"type":"steps","id":"reasoning","options":["Низкое","Высокое"],"selected":1,"action":"effort"}"#,
        );
        assert_eq!(widget["options"][0].as_str().unwrap().as_ptr(), source);
    }

    #[test]
    fn popup_layout_and_empty_label_are_sent_only_to_supporting_hosts() {
        let mut host = Host::default();
        assert!(
            page(&host, "models", true, Vec::new())
                .get("popup_layout")
                .is_none()
        );
        assert!(
            steps(&host, vec!["high".into()], None)
                .get("empty_label")
                .is_none()
        );

        host.features.insert(POPUP_LAYOUT.into());
        host.features.insert(STEPS_EMPTY_LABEL.into());
        assert_eq!(
            page(&host, "models", true, Vec::new())["popup_layout"],
            json!({"width": "fixed", "page": "child"})
        );
        assert_eq!(
            page(&host, "summary", false, Vec::new())["popup_layout"],
            json!({"width": "fixed", "page": "home"})
        );
        assert_eq!(
            steps(&host, vec!["high".into()], None)["empty_label"],
            "Effort не выбран"
        );
    }
}
