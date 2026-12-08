//! The popup: model, reasoning stepper and extra session settings.
//! Адаптировано из Zed: crates/agent_ui/src/language_model_selector.rs.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use proteus_extension::ui::{
    Node, button, disclosure, muted, note, picker_from, row, select_owned, stack, text,
};
use proteus_extension::{Host, Value, ValueExt, json};

use crate::settings::{self, GROUPED_PICKER, STEPS_STATE, SelectedModel};

const POPUP_LAYOUT: &str = "widgets.popup_layout.v1";
const STEPS_EMPTY_LABEL: &str = "widgets.steps.empty_label.v1";

pub fn render(host: &Host, models_open: bool) -> Value {
    let selected = settings::selected_model(host);
    let name = selected.as_ref().map_or("Model", |model| model.name);
    let grouped = if host.has_feature(GROUPED_PICKER) {
        let mut routes = catalog_routes(host, selected.as_ref()).peekable();
        // Keep the first admitted route instead of scanning the hidden prefix again.
        routes.peek().is_some().then_some(routes)
    } else {
        None
    };
    let error = settings::catalog_error(host);
    if let Some(error) = error
        && grouped.is_none()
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
    let model = host.setting("model");
    let pending = host.pending_setting("model").is_some();
    let steps_state = host.has_feature(STEPS_STATE);
    let efforts: Vec<_> = settings::unique_efforts(host).collect();
    let mut extra = settings::extra(host).peekable();
    let stepper = efforts.len() >= 2;
    let has_summary = pending || stepper || extra.peek().is_some();
    if models_open || !has_summary {
        let back = has_summary;
        let mut rows = if let Some(routes) = grouped {
            vec![grouped_models(routes, selected.as_ref(), back)]
        } else {
            models(host, model, name, back)
        };
        if let Some(error) = error {
            rows.push(error_details("Часть моделей недоступна", error));
        }
        return page(host, "models", back, rows);
    }
    let header = vec![if grouped.is_some() || model.is_some() {
        button(name, "models")
            .with("icon", "chevron-right")
            .with("variant", "ghost")
            .with("hint", "Выбрать модель")
    } else {
        text(name)
    }];
    if pending {
        let mut rows = vec![row(header)];
        if let Some(efforts) = selected
            .as_ref()
            .map(|model| settings::catalog_efforts(host, model))
        {
            let options = efforts.options();
            let default = efforts.default();
            if steps_state && options.len() >= 2 {
                let shown = default
                    .and_then(|default| options.iter().position(|option| *option == default));
                rows.push(steps(host, json!(options), shown).with("disabled", true));
            }
        }
        return page(host, "summary", false, rows);
    }
    let mut rows = vec![row(header)];
    if stepper {
        let shown = settings::effort_position(host, &efforts, selected.as_ref());
        if shown.is_none() && settings::by_profile(host) {
            rows.push(note("Уровень выбирает провайдер"));
        }
        let options: Vec<&Value> = efforts.iter().map(|option| option.at("name")).collect();
        rows.push(steps(
            host,
            json!(options),
            if steps_state {
                shown
            } else {
                shown.or(Some(0))
            },
        ));
    }
    for setting in extra {
        let id = setting.str("id");
        let choices = setting
            .at("control")
            .list("options")
            .iter()
            .map(|option| (option.at("value").clone(), option.str("name").to_owned()));
        let selected = host.setting_value_ref(id).unwrap_or(&Value::Null);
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

fn steps(host: &Host, options: Value, selected: Option<usize>) -> Value {
    json!({"type": "steps", "id": "reasoning", "options": options, "selected": selected, "action": "effort"})
        .maybe("empty_label", host.has_feature(STEPS_EMPTY_LABEL).then_some("Effort не выбран"))
}

fn error_details(title: &str, error: &str) -> Value {
    disclosure("model-catalog-error", title, vec![note(error)])
}

pub fn has_groups(host: &Host, selected: Option<&SelectedModel<'_>>) -> bool {
    host.has_feature(GROUPED_PICKER) && catalog_routes(host, selected).next().is_some()
}

fn catalog_routes<'a>(
    host: &'a Host,
    selected: Option<&'a SelectedModel<'a>>,
) -> impl Iterator<Item = (&'a str, &'a str, &'a Value)> {
    settings::config(host)
        .list("model_options")
        .iter()
        .filter_map(move |entry| {
            let provider = entry.opt_str("provider").filter(|id| !id.is_empty())?;
            let model = entry.opt_str("name").filter(|id| !id.is_empty())?;
            let current = selected.is_some_and(|current| current.matches(provider, model));
            (!entry.bool("hidden") || current).then_some((provider, model, entry))
        })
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

fn models(host: &Host, model: Option<&Value>, name: &str, back: bool) -> Vec<Value> {
    let options = model.map(|model| model.list("options")).unwrap_or(&[]);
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
    // Values stay borrowed for this render. Repeated names keep the first
    // catalog match, just as a per-choice linear search would.
    let mut providers = HashMap::new();
    if common.is_none() {
        for item in catalog {
            providers
                .entry(item.at("name"))
                .or_insert_with(|| item.str("provider"));
        }
    }
    let choices = options.iter().map(|option| {
        let value = option.at("value");
        let name = option.str("name");
        let label = match providers.get(value) {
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
    fn popup_layout_and_empty_label_are_sent_only_to_supporting_hosts() {
        let mut host = Host::default();
        assert!(
            page(&host, "models", true, Vec::new())
                .get("popup_layout")
                .is_none()
        );
        assert!(
            steps(&host, json!(["high"]), None)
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
            steps(&host, json!(["high"]), None)["empty_label"],
            "Effort не выбран"
        );
    }
}
