//! Reads of the session config: models, reasoning efforts and extra settings.

use std::collections::BTreeSet;

use proteus_extension::{Host, Value, ValueExt};

pub const DEFAULT: &str = "_default";
pub const GROUPED_PICKER: &str = "widgets.picker.v4";
pub const STEPS_STATE: &str = "widgets.steps.state.v1";

pub fn config(host: &Host) -> &Value {
    host.state
        .as_ref()
        .map(|state| state.at("config"))
        .unwrap_or(&Value::Null)
}

pub fn grouped_routes<'a>(
    host: &'a Host,
    selected: Option<&'a SelectedModel<'a>>,
) -> Option<impl Iterator<Item = (&'a str, &'a str, &'a Value)>> {
    if !host.has_feature(GROUPED_PICKER) {
        return None;
    }
    let mut routes = config(host)
        .list("model_options")
        .iter()
        .filter_map(move |entry| {
            let provider = entry.opt_str("provider").filter(|id| !id.is_empty())?;
            let model = entry.opt_str("name").filter(|id| !id.is_empty())?;
            let current = selected.is_some_and(|current| current.matches(provider, model));
            (!entry.bool("hidden") || current).then_some((provider, model, entry))
        })
        .peekable();
    // Keep the first visible route rather than scanning the hidden prefix again.
    routes.peek().is_some().then_some(routes)
}

pub fn model_choices(control: Option<&Value>) -> &[Value] {
    control.map(|model| model.list("options")).unwrap_or(&[])
}

pub fn catalog_problem_title(has_choices: bool) -> &'static str {
    if has_choices {
        "Часть моделей недоступна"
    } else {
        "Каталог моделей недоступен"
    }
}

pub fn catalog_error(host: &Host) -> Option<&str> {
    config(host)
        .opt_str("model_catalog_error")
        .filter(|error| !error.trim().is_empty())
}

pub struct SelectedModel<'a> {
    pub provider: Option<&'a str>,
    pub name: &'a str,
}

impl SelectedModel<'_> {
    pub fn matches(&self, provider: &str, model: &str) -> bool {
        self.provider == Some(provider) && self.name == model
    }
}

/// A pending qualified choice carries its own provider until Core acknowledges it.
pub fn selected_model(host: &Host) -> Option<SelectedModel<'_>> {
    let chosen = host.setting_value_ref("model").unwrap_or(&Value::Null);
    let confirmed = config(host).at("model");
    let name = chosen
        .opt_str("model")
        .or_else(|| chosen.as_str())
        .filter(|name| !name.is_empty())
        .or_else(|| confirmed.opt_str("name").filter(|name| !name.is_empty()))?;
    let provider = chosen
        .opt_str("provider")
        .or_else(|| confirmed.opt_str("provider"))
        .filter(|provider| !provider.is_empty());
    Some(SelectedModel { provider, name })
}

pub struct CatalogEfforts<'a>(&'a Value);

/// A pending switch can only preview the target's advertised capabilities.
/// Core may apply an explicit effort from that provider's profile on success.
pub fn catalog_efforts<'a>(host: &'a Host, model: &SelectedModel<'_>) -> CatalogEfforts<'a> {
    CatalogEfforts(if model.provider.is_some() {
        model_option(host, model)
    } else {
        &Value::Null
    })
}

impl<'a> CatalogEfforts<'a> {
    pub fn options(&self) -> Vec<&'a str> {
        let mut seen = BTreeSet::new();
        self.0
            .list("reasoning_efforts")
            .iter()
            .filter_map(Value::as_str)
            .filter(|effort| !effort.is_empty() && seen.insert(*effort))
            .collect()
    }

    pub fn default(&self) -> Option<&'a str> {
        self.0
            .opt_str("default_reasoning_effort")
            .filter(|effort| !effort.is_empty())
    }
}

pub fn fallback_effort<'a>(host: &'a Host, model: &SelectedModel<'_>) -> Option<&'a str> {
    let state = host.state.as_ref()?;
    // A connected draft has no activity entry until its first turn.
    if !state.bool("connected")
        || state
            .at("activity")
            .opt_str("status")
            .is_some_and(|status| status != "idle")
        || host.pending_setting("model").is_some()
        || host.pending_setting("reasoning_effort").is_some()
        || !by_profile(host)
    {
        return None;
    }
    let catalog = catalog_efforts(host, model);
    if catalog.default().is_some() {
        return None;
    }
    let advertised = catalog.0.list("reasoning_efforts");
    let mut index = None;
    let rank = ["minimal", "low", "medium", "high", "xhigh", "max", "ultra"];
    effort_options(host)
        .filter_map(|option| {
            let value = option.str("value");
            let effort = value.strip_prefix("effort:")?;
            if effort.is_empty() || effort == "none" {
                return None;
            }
            // The usual short list needs no intermediate collection. Build a
            // membership index only for longer provider-defined catalogs.
            let supported = if advertised.len() <= rank.len() {
                advertised.iter().any(|v| v.as_str() == Some(effort))
            } else {
                index
                    .get_or_insert_with(|| {
                        advertised
                            .iter()
                            .filter_map(Value::as_str)
                            .collect::<BTreeSet<_>>()
                    })
                    .contains(effort)
            };
            supported.then_some((value, effort))
        })
        .min_by_key(|(_, effort)| {
            rank.iter()
                .position(|level| level == effort)
                .unwrap_or(rank.len())
        })
        .map(|(value, _)| value)
}

/// Keep the bare name accepted by older Core versions when the current
/// provider and its advertised control establish an unambiguous route.
pub fn changed_model_value(host: &Host, value: &Value) -> Option<Value> {
    let selected = selected_model(host);
    if let (Some(provider), Some(model)) = (value.opt_str("provider"), value.opt_str("model")) {
        if selected
            .as_ref()
            .is_some_and(|selected| selected.matches(provider, model))
        {
            return None;
        }
        // A queued qualified choice may change the provider before this
        // command runs, even when its target matches the confirmed provider.
        let same_provider = config(host).at("model").opt_str("provider") == Some(provider)
            && host
                .setting_value_ref("model")
                .is_none_or(|value| !value.is_object());
        if same_provider
            && host.setting("model").is_some_and(|control| {
                control
                    .list("options")
                    .iter()
                    .any(|option| option.opt_str("value") == Some(model))
            })
        {
            return Some(model.into());
        }
        return Some(value.clone());
    }
    let name = value.as_str()?;
    (selected.map(|model| model.name) != Some(name)).then(|| value.clone())
}

/// Explicit effort options in provider order, without constructing an index.
pub fn effort_options(host: &Host) -> impl Iterator<Item = &Value> + Clone {
    let options = if host.pending_setting("model").is_some() {
        &[]
    } else {
        host.setting("reasoning_effort")
            .map(|control| control.list("options"))
            .unwrap_or(&[])
    };
    options.iter().filter(|option| {
        option
            .at("value")
            .as_str()
            .is_some_and(|value| value != DEFAULT)
    })
}

/// Unique explicit efforts for the action stepper, in provider order.
pub fn unique_efforts(host: &Host) -> impl Iterator<Item = &Value> {
    let mut seen = BTreeSet::new();
    effort_options(host).filter(move |option| seen.insert(option.str("value")))
}

/// The effort follows the profile instead of an explicit choice.
pub fn by_profile(host: &Host) -> bool {
    host.setting_value_ref("reasoning_effort")
        .and_then(Value::as_str)
        == Some(DEFAULT)
}

pub fn effort_position(
    host: &Host,
    efforts: &[&Value],
    model: Option<&SelectedModel<'_>>,
) -> Option<usize> {
    if let Some(value) = explicit_effort(host) {
        return efforts
            .iter()
            .position(|option| option.str("value") == value);
    }
    let effort = catalog_efforts(host, model?).default()?;
    efforts
        .iter()
        .position(|option| option.str("value").strip_prefix("effort:") == Some(effort))
}

fn explicit_effort(host: &Host) -> Option<&str> {
    let value = host.setting_value_ref("reasoning_effort")?;
    value
        .as_str()
        .or_else(|| value.opt_str("if_unset"))
        .filter(|value| *value != DEFAULT)
}

pub fn badge_effort<'a>(host: &'a Host, model: &SelectedModel<'_>) -> Option<&'a str> {
    if let Some(value) = explicit_effort(host) {
        return effort_options(host)
            .find(|option| option.str("value") == value)
            .map(|option| option.str("name"))
            .or_else(|| value.strip_prefix("effort:"));
    }
    catalog_efforts(host, model).default()
}

fn model_option<'a>(host: &'a Host, model: &SelectedModel<'_>) -> &'a Value {
    config(host)
        .list("model_options")
        .iter()
        .find(|option| {
            option.opt_str("name") == Some(model.name)
                && model
                    .provider
                    .is_none_or(|provider| option.opt_str("provider") == Some(provider))
        })
        .unwrap_or(&Value::Null)
}

/// Provider and additional select settings that belong in the model menu.
pub fn extra(host: &Host) -> impl Iterator<Item = &Value> {
    host.iter_session_settings().filter(|setting| {
        !matches!(
            setting.str("id"),
            "mode" | "behavior_mode" | "model" | "reasoning_effort"
        )
    })
}
