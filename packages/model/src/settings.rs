//! Reads of the session config: models, reasoning efforts and extra settings.

use std::collections::{BTreeSet, HashMap};

use proteus_extension::{Host, Value, ValueExt};

pub const DEFAULT: &str = "_default";
pub const GROUPED_PICKER: &str = "widgets.picker.v4";

pub fn config(host: &Host) -> &Value {
    host.state
        .as_ref()
        .map(|state| state.at("config"))
        .unwrap_or(&Value::Null)
}

/// One admitted picker choice. The catalog decides identity and visibility together.
pub struct ModelRoute<'a> {
    pub name: &'a str,
    pub selected: bool,
    entry: &'a Value,
}

impl<'a> ModelRoute<'a> {
    pub fn label(&self) -> &'a str {
        self.entry
            .opt_str("label")
            .filter(|label| !label.is_empty())
            .unwrap_or(self.name)
    }
}

// A visible model can appear twice: in the provider catalog and the legacy
// select. Both pickers use labels, not descriptions. Never descend into values.
pub(super) fn release_descriptions(options: Option<&mut Value>) {
    if let Some(Value::Array(rows)) = options {
        for row in rows {
            if let Value::Object(fields) = row
                && fields.get("description").is_some_and(Value::is_string)
            {
                fields.remove("description");
            }
        }
    }
}

pub(super) fn model_catalog(host: &Host) -> &[Value] {
    config(host).list("model_options")
}

pub fn grouped_routes<'a>(
    host: &'a Host,
    selected: Option<&'a SelectedModel<'a>>,
) -> Option<impl Iterator<Item = (&'a str, ModelRoute<'a>)>> {
    if !host.has_feature(GROUPED_PICKER) {
        return None;
    }
    let mut routes = model_catalog(host)
        .iter()
        .filter_map(move |entry| {
            let provider = entry.opt_str("provider").filter(|id| !id.is_empty())?;
            let model = entry.opt_str("name").filter(|id| !id.is_empty())?;
            let current = selected.is_some_and(|current| current.matches(provider, model));
            (!entry.bool("hidden") || current).then_some((
                provider,
                ModelRoute {
                    name: model,
                    selected: current,
                    entry,
                },
            ))
        })
        .peekable();
    // Existence needs only one visible offer. Index identities only if a caller
    // consumes the catalog; retain the first visible row in its original order.
    routes.peek()?;
    let mut seen = BTreeSet::new();
    Some(routes.filter(move |(provider, route)| seen.insert((*provider, route.name))))
}

/// A model menu has one source. Fall back to the session select only if the
/// client cannot display any grouped route (including a fully hidden catalog).
pub(super) enum ModelMenu<'a, I> {
    Grouped(I),
    Legacy(LegacyMenu<'a>),
}

/// A legacy menu binds one snapshot's bare choices to their provider scope.
/// Older snapshots without a confirmed provider retain catalog-based labels.
pub(super) struct LegacyMenu<'a> {
    scope: LegacyScope<'a>,
    options: &'a [Value],
}

enum LegacyScope<'a> {
    Provider {
        id: &'a str,
        input: &'a ModelInput<'a>,
    },
    // Compatibility for snapshots which do not declare the confirmed provider.
    Catalog(&'a [Value]),
}

pub(super) fn model_menu<'a>(
    selection: &'a ModelSelection<'a>,
) -> Option<ModelMenu<'a, impl Iterator<Item = (&'a str, ModelRoute<'a>)>>> {
    let host = selection.host;
    if let Some(routes) = grouped_routes(host, selection.current.as_ref()) {
        return Some(ModelMenu::Grouped(routes));
    }
    let options = selection.legacy_options()?;
    (!options.is_empty()).then(|| {
        let config = config(host);
        let scope = config
            .at("model")
            .opt_str("provider")
            .filter(|id| !id.is_empty())
            .map(|id| LegacyScope::Provider {
                id,
                input: &selection.input,
            })
            .unwrap_or_else(|| LegacyScope::Catalog(config.list("model_options")));
        ModelMenu::Legacy(LegacyMenu { scope, options })
    })
}

impl<'a> LegacyMenu<'a> {
    /// Bare choices may be rebound only by this menu's confirmed provider;
    /// a provider inferred solely for display from the catalog is not an owner.
    pub(super) fn switching_routes(&self) -> Option<impl Fn(&Value) -> (Value, bool) + use<'a>> {
        let LegacyScope::Provider {
            id: owner,
            input: ModelInput::Pending(pending),
        } = self.scope
        else {
            return None;
        };
        let target = pending.opt_str("provider").filter(|id| !id.is_empty())?;
        pending.opt_str("model").filter(|name| !name.is_empty())?;
        (owner != target).then(|| {
            move |value: &Value| {
                let route = match value.as_str() {
                    Some(name) => proteus_extension::json!({"provider":owner,"model":name}),
                    None => value.clone(),
                };
                let selected = &route == *pending;
                (route, selected)
            }
        })
    }

    /// Return the owning provider or, for old snapshots, catalog-qualified labels.
    pub(super) fn choices(
        self,
    ) -> (
        Option<&'a str>,
        impl Iterator<Item = (&'a Value, std::borrow::Cow<'a, str>)>,
    ) {
        let Self { scope, options } = self;
        let (common, providers) = match scope {
            LegacyScope::Provider { id, .. } => (Some(id), HashMap::new()),
            LegacyScope::Catalog(catalog) => {
                let common = catalog
                    .first()
                    .map(|item| item.str("provider"))
                    .filter(|first| catalog.iter().all(|item| item.str("provider") == *first));
                // In a mixed catalog only advertised choices need provider prefixes.
                let providers = if common.is_none() {
                    first_providers(catalog, options)
                } else {
                    HashMap::new()
                };
                (common, providers)
            }
        };
        let choices = options.iter().map(move |option| {
            let value = option.at("value");
            let name = option.str("name");
            let label = match providers.get(value).copied().flatten() {
                Some(provider) => std::borrow::Cow::Owned(format!("{provider}/{name}")),
                None => std::borrow::Cow::Borrowed(name),
            };
            (value, label)
        });
        (common, choices)
    }
}

/// Index the smaller side of the lookup. The first catalog match wins.
fn first_providers<'a>(
    catalog: &'a [Value],
    options: &'a [Value],
) -> HashMap<&'a Value, Option<&'a str>> {
    if catalog.len() <= options.len() {
        let mut found = HashMap::new();
        for item in catalog {
            found
                .entry(item.at("name"))
                .or_insert_with(|| Some(item.str("provider")));
        }
        return found;
    }
    let mut wanted: HashMap<_, _> = options
        .iter()
        .map(|option| (option.at("value"), None))
        .collect();
    let mut missing = wanted.len();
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

#[cfg(test)]
mod legacy_choice_tests {
    use super::*;
    use proteus_extension::json;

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
        let (common, choices) = LegacyMenu {
            scope: LegacyScope::Catalog(catalog.as_array().unwrap()),
            options: options.as_array().unwrap(),
        }
        .choices();
        assert_eq!(common, None);
        assert_eq!(
            choices.map(|(_, label)| label).collect::<Vec<_>>(),
            ["/", "B/", "B/", ""]
        );
    }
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

/// A confirmed value and the legacy offers come from one saved select.
pub(super) struct ModelSelection<'a> {
    pub current: Option<SelectedModel<'a>>,
    pub host: &'a Host,
    input: ModelInput<'a>,
}

enum ModelInput<'a> {
    Confirmed(Option<&'a Value>),
    // A pending value shadows the select; look it up only if legacy offers are needed.
    Pending(&'a Value),
}

impl<'a> ModelSelection<'a> {
    pub fn pending(&self) -> bool {
        matches!(self.input, ModelInput::Pending(_))
    }

    pub fn legacy_options(&self) -> Option<&'a [Value]> {
        let control = match self.input {
            ModelInput::Confirmed(control) => control,
            ModelInput::Pending(_) => self.host.setting("model"),
        }?;
        Some(control.list("options"))
    }
}

pub(super) fn model_selection(host: &Host) -> ModelSelection<'_> {
    let (chosen, input) = if let Some(value) = host.pending_setting("model") {
        (Some(value), ModelInput::Pending(value))
    } else {
        let control = host.setting("model");
        (
            control.and_then(|row| row.get("value")),
            ModelInput::Confirmed(control),
        )
    };
    ModelSelection {
        host,
        current: selected_from(chosen, config(host).at("model")),
        input,
    }
}

fn selected_from<'a>(chosen: Option<&'a Value>, confirmed: &'a Value) -> Option<SelectedModel<'a>> {
    let chosen = chosen.unwrap_or(&Value::Null);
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
pub fn catalog_efforts<'a>(
    host: &'a Host,
    model: &SelectedModel<'_>,
) -> Option<CatalogEfforts<'a>> {
    let provider = model.provider?;
    find_efforts(model_catalog(host), provider, model.name)
}

fn find_efforts<'a>(rows: &'a [Value], provider: &str, name: &str) -> Option<CatalogEfforts<'a>> {
    rows.iter()
        .find(|entry| {
            entry.opt_str("provider") == Some(provider) && entry.opt_str("name") == Some(name)
        })
        .map(CatalogEfforts)
}

pub struct EffortPreview<'a> {
    pub labels: Vec<&'a str>,
    pub selected: Option<usize>,
}

impl<'a> CatalogEfforts<'a> {
    /// Only a choice between distinct advertised efforts needs a preview.
    pub fn preview(&self) -> Option<EffortPreview<'a>> {
        let mut names = self
            .0
            .list("reasoning_efforts")
            .iter()
            .filter_map(Value::as_str)
            .filter(|name| !name.is_empty());
        let first = names.next()?;
        let second = names.by_ref().find(|&name| name != first)?;
        let mut seen = BTreeSet::from([first, second]);
        let default = self.default();
        let mut selected = None;
        let labels = [first, second]
            .into_iter()
            .chain(names.filter(|name| seen.insert(*name)))
            .enumerate()
            .map(|(i, name)| {
                if Some(name) == default {
                    selected = Some(i);
                }
                name
            })
            .collect();
        Some(EffortPreview { labels, selected })
    }

    pub fn default(&self) -> Option<&'a str> {
        self.0
            .opt_str("default_reasoning_effort")
            .filter(|effort| !effort.is_empty())
    }

    /// Only the advertised catalog and offered control IDs determine the fallback.
    /// Unknown provider levels tie in control order, after all standard levels.
    fn fallback<'v, I: Iterator<Item = &'v str>>(
        &self,
        offers: impl FnOnce() -> I,
    ) -> Option<&'v str> {
        let advertised = self.0.list("reasoning_efforts");
        if self.default().is_some() || advertised.is_empty() {
            return None;
        }
        let levels = ["minimal", "low", "medium", "high", "xhigh", "max", "ultra"];
        let mut index = None;
        let mut best = None;
        for value in offers() {
            let Some(effort) = value.strip_prefix("effort:") else {
                continue;
            };
            if effort.is_empty() || effort == "none" {
                continue;
            }
            let supported = if advertised.len() <= levels.len() {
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
            if !supported {
                continue;
            }
            let rank = levels
                .iter()
                .position(|name| name == &effort)
                .unwrap_or(levels.len());
            if rank == 0 {
                return Some(value);
            }
            if best.is_none_or(|(earlier, _)| rank < earlier) {
                best = Some((rank, value));
            }
        }
        best.map(|(_, value)| value)
    }
}

/// A fallback is only addressable with a confirmed provider and model.
pub(super) struct FallbackTarget<'a> {
    pub provider: &'a str,
    pub name: &'a str,
    config: &'a Value,
}

/// An automatic request has no target until the session is idle and unblocked.
pub(super) fn fallback_target(host: &Host) -> Option<FallbackTarget<'_>> {
    let state = host.state.as_ref()?;
    // A connected draft has no activity entry until its first turn.
    if !state.bool("connected")
        || state
            .at("activity")
            .opt_str("status")
            .is_some_and(|status| status != "idle")
        || host.pending_setting("model").is_some()
        || host.pending_setting("reasoning_effort").is_some()
    {
        return None;
    }
    // Pending values were vetoed above. Read only this snapshot's saved select.
    let config = state.at("config");
    let saved = host.setting("model").and_then(|row| row.get("value"));
    let current = selected_from(saved, config.at("model"))?;
    Some(FallbackTarget {
        provider: current.provider?,
        name: current.name,
        config,
    })
}

impl FallbackTarget<'_> {
    /// The per-view deduplication check runs before the first catalog lookup.
    pub(super) fn effort<'a>(&self, options: &'a [Value]) -> Option<&'a str> {
        find_efforts(self.config.list("model_options"), self.provider, self.name)?
            .fallback(|| options.iter().filter_map(|option| option.opt_str("value")))
    }
}

pub(super) fn changed_model_value<'a>(host: &Host, click: &'a Value) -> Option<&'a Value> {
    // Both the saved value and the legacy offers belong to the same select.
    // A pending qualified switch can decide its command without finding it.
    let control = std::cell::LazyCell::new(|| host.setting("model"));
    let session = || {
        let effective = host
            .pending_setting("model")
            .or_else(|| control.and_then(|control| control.get("value")));
        (effective, config(host).at("model"))
    };
    model_command(click, session, |name| {
        control.is_some_and(|control| {
            control
                .list("options")
                .iter()
                .any(|option| option.opt_str("value") == Some(name))
        })
    })
}

/// Choose the wire form, without mutating state or allocating a command.
/// Only a same-provider, unambiguous legacy switch needs the advertised names.
fn model_command<'a, 's>(
    click: &'a Value,
    session: impl FnOnce() -> (Option<&'s Value>, &'s Value),
    advertised: impl FnOnce(&str) -> bool,
) -> Option<&'a Value> {
    // Reject an unaddressable click before looking up any session state.
    let (name, provider) = match click {
        Value::String(_) => (click, None),
        _ => (click.get("model")?, Some(click.opt_str("provider")?)),
    };
    let model = name.as_str()?;
    let (effective, confirmed) = session();
    let selected = selected_from(effective, confirmed);
    let Some(provider) = provider else {
        return (selected.map(|route| route.name) != Some(model)).then_some(click);
    };
    if selected.is_some_and(|route| route.matches(provider, model)) {
        return None;
    }
    // A queued qualified request can switch away before this command runs.
    Some(
        if confirmed.opt_str("provider") == Some(provider)
            && !effective.is_some_and(Value::is_object)
            && advertised(model)
        {
            name
        } else {
            click
        },
    )
}

#[cfg(test)]
mod command_tests {
    use super::*;
    use proteus_extension::json;

    #[test]
    fn legacy_admission_is_lazy_and_the_command_borrows_the_source() {
        let current = json!({"provider": "a", "name": "old"});
        let qualified = json!({"provider": "a", "model": "new", "vendor": [1, 2]});
        let bare = json!("new");
        let table = |_: &str| -> bool { panic!("this route must not consult the legacy selector") };
        assert!(
            model_command(
                &json!({"model":"bad"}),
                || panic!("invalid click read the session"),
                table
            )
            .is_none()
        );
        assert!(model_command(&qualified, || (Some(&qualified), &current), table).is_none());
        assert!(std::ptr::eq(
            model_command(&bare, || (None, &current), table).unwrap(),
            &bare
        ));
        let queued = json!({"provider": "b", "model": "different"});
        assert!(std::ptr::eq(
            model_command(&qualified, || (Some(&queued), &current), table).unwrap(),
            &qualified
        ));
        assert!(std::ptr::eq(
            model_command(&qualified, || (None, &current), |name| name == "new").unwrap(),
            &qualified["model"]
        ));
        assert!(std::ptr::eq(
            model_command(&qualified, || (None, &current), |_| false).unwrap(),
            &qualified
        ));
    }
}

fn effort_id(option: &Value) -> Option<&str> {
    option.opt_str("value").filter(|&id| id != DEFAULT)
}

/// All choices for one click come from the same admitted effort control.
/// A model switch suppresses this selector until the new controls arrive.
#[derive(Clone, Copy)]
pub(super) struct Efforts<'a>(Option<&'a Value>);

pub(super) fn efforts(host: &Host) -> Efforts<'_> {
    Efforts(if host.pending_setting("model").is_some() {
        None
    } else {
        host.setting("reasoning_effort")
    })
}

impl<'a> Efforts<'a> {
    pub fn options(self) -> impl Iterator<Item = (&'a str, &'a Value)> {
        let options = self.0.map(|control| control.list("options")).unwrap_or(&[]);
        options
            .iter()
            .filter_map(|option| Some((effort_id(option)?, option)))
    }

    pub fn unique(self) -> impl Iterator<Item = (&'a str, &'a Value)> {
        let mut seen = BTreeSet::new();
        self.options().filter(move |(id, _)| seen.insert(*id))
    }
}

// Resolve the wire index before consulting any session state.
fn effort_pick<'a>(host: &'a Host, step: &Value) -> Option<(&'a Value, &'a Value)> {
    let index = usize::try_from(step.as_u64()?).ok()?;
    let source = efforts(host);
    let control = source.0?;
    let option = source.unique().nth(index)?;
    Some((control, option.1.at("value")))
}

/// Only live actions suppress a repeated value; previews can locally reset a step.
pub(super) fn changed_effort_value<'a>(host: &'a Host, step: &Value) -> Option<&'a Value> {
    let (control, choice) = effort_pick(host, step)?;
    let effective = host
        .pending_setting("reasoning_effort")
        .unwrap_or_else(|| control.at("value"));
    (choice != effective).then_some(choice)
}

/// An in-flight default is scoped to its model and cannot override a
/// later confirmed choice. A plain pending edit still shadows the control.
fn displayed_effort<'a>(
    host: &'a Host,
    model: Option<&SelectedModel<'_>>,
    saved: impl FnOnce() -> Option<&'a Value>,
) -> Option<&'a Value> {
    let Some(pending) = host.pending_setting("reasoning_effort") else {
        return saved();
    };
    let Some(target) = pending
        .get("model")
        .filter(|_| pending.opt_str("if_unset").is_some())
    else {
        return Some(pending);
    };
    let saved = saved();
    if saved.and_then(Value::as_str) == Some(DEFAULT)
        && model.is_some_and(|model| {
            target.opt_str("provider") == model.provider
                && target.opt_str("model") == Some(model.name)
        })
    {
        Some(pending)
    } else {
        saved
    }
}

/// Only two distinct actions make a visible stepper. Preserve the full sequence
/// (including the first two) in exactly the order used by action indices.
pub(super) fn adjustable_stepper<'a>(
    host: &'a Host,
    model: Option<&'a SelectedModel<'a>>,
) -> Option<impl FnOnce() -> (Vec<Value>, EffortSelection) + 'a> {
    let source = efforts(host);
    let control = source.0?;
    let mut choices = source.unique();
    let head = [choices.next()?, choices.next()?];
    // Rendering the picker only needs the fact that a stepper exists. Read
    // its selected value and build its labels only for the summary.
    Some(move || {
        let value = displayed_effort(host, model, || control.get("value"));
        let source = current_effort(host, model, value);
        let mut index = None;
        // Keep only references until the iterator drops its set of seen IDs.
        let labels: Vec<_> = head
            .into_iter()
            .chain(choices)
            .enumerate()
            .map(|(position, (id, option))| {
                if index.is_none()
                    && source.as_ref().is_some_and(|source| match source {
                        EffortSource::Session(chosen) => id == *chosen,
                        EffortSource::Provider(name) => id.strip_prefix("effort:") == Some(*name),
                    })
                {
                    index = Some(position);
                }
                option.at("name")
            })
            .collect();
        let selection = match index {
            Some(index) => EffortSelection::Selected(index),
            None if value.and_then(Value::as_str) == Some(DEFAULT) => EffortSelection::ByProvider,
            None => EffortSelection::Unselected,
        };
        (labels.into_iter().cloned().collect(), selection)
    })
}

/// Both live and demo step indices address the same distinct values in display order.
pub fn effort_choice<'a>(host: &'a Host, step: &Value) -> Option<&'a Value> {
    effort_pick(host, step).map(|(_, choice)| choice)
}

/// A session setting is a complete control ID; a provider default is an unprefixed name.
enum EffortSource<'a> {
    Session(&'a str),
    Provider(&'a str),
}

fn current_effort<'a>(
    host: &'a Host,
    model: Option<&SelectedModel<'_>>,
    value: Option<&'a Value>,
) -> Option<EffortSource<'a>> {
    value
        .and_then(|value| value.as_str().or_else(|| value.opt_str("if_unset")))
        .filter(|value| *value != DEFAULT)
        .map(EffortSource::Session)
        .or_else(|| {
            catalog_efforts(host, model?)?
                .default()
                .map(EffortSource::Provider)
        })
}

/// A missing index can mean profile delegation or an unrecognized explicit value.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum EffortSelection {
    Selected(usize),
    ByProvider,
    Unselected,
}

impl<'a> ModelSelection<'a> {
    /// A badge describes one selection. Until a switch is confirmed, it may
    /// show only the target catalog's default, never the old session control.
    pub(super) fn badge_effort(&self) -> Option<&'a str> {
        let host = self.host;
        let model = self.current.as_ref()?;
        if self.pending() {
            return catalog_efforts(host, model)?.default();
        }
        // A pending value shadows the saved value; only its display label may need
        // the select. Otherwise use the very same control for its value and label.
        let control = std::cell::LazyCell::new(|| host.setting("reasoning_effort"));
        let value = displayed_effort(host, Some(model), || {
            control.and_then(|row| row.get("value"))
        });
        match current_effort(host, Some(model), value)? {
            EffortSource::Provider(name) => Some(name),
            EffortSource::Session(id) => Efforts(*control)
                .options()
                .find_map(|(key, option)| (key == id).then(|| option.str("name")))
                .or_else(|| id.strip_prefix("effort:")),
        }
    }
}

/// The popup gets only a control's admitted key, caption, choices and effective value.
pub(super) struct ExtraSelect<'a> {
    pub id: &'a str,
    pub title: &'a str,
    pub selected: &'a Value,
    options: &'a [Value],
}

impl ExtraSelect<'_> {
    pub fn choices(&self) -> impl ExactSizeIterator<Item = (Value, String)> {
        self.options
            .iter()
            .map(|option| (option.at("value").clone(), option.str("name").to_owned()))
    }
}

/// Duplicate selects keep their own labels and options but use the first value
/// for their ID. An unconfirmed write (including null) shadows that value.
pub(super) fn extra_selects(host: &Host) -> Option<impl Iterator<Item = ExtraSelect<'_>>> {
    let mut rows = host
        .iter_session_settings()
        .filter_map(|row| {
            let id = row.opt_str("id")?;
            extra_id(id).then_some((id, row))
        })
        .peekable();
    // Checking availability does not resolve a value or inspect its options.
    rows.peek()?;
    let mut first = None;
    Some(std::iter::from_fn(move || {
        let (id, row) = rows.next()?;
        let control = row.at("control");
        let effective = || host.pending_setting(id).unwrap_or_else(|| control.at("value"));
        let selected = if rows.peek().is_some() {
            *first
                .get_or_insert_with(HashMap::new)
                .entry(id)
                .or_insert_with(effective)
        } else {
            // No later row can use a new key. With one row no map is constructed.
            first
                .as_ref()
                .and_then(|cache| cache.get(id))
                .copied()
                .unwrap_or_else(effective)
        };
        Some(ExtraSelect {
            id,
            title: row.str("name"),
            selected,
            options: control.list("options"),
        })
    }))
}

/// With no selected model or catalog warning, a badge needs at least one control
/// or a visible grouped route. Only the first select for an effort ID is active.
pub(super) fn has_badge_source(selection: &ModelSelection<'_>) -> bool {
    // A saved model select is itself a badge source, even without a value or choices.
    if matches!(selection.input, ModelInput::Confirmed(Some(_))) {
        return true;
    }
    let host = selection.host;
    let model_pending = selection.pending();
    let mut effort = None;
    for row in host.iter_session_settings() {
        let Some(id) = row.opt_str("id") else {
            continue;
        };
        if id == "model" || extra_id(id) {
            return true;
        }
        if id == "reasoning_effort" && !model_pending && effort.is_none() {
            effort = Some(row.at("control"));
        }
    }
    // Do not inspect a possibly large list of effort choices if another
    // control already makes the badge visible.
    effort.is_some_and(|control| {
        control
            .list("options")
            .iter()
            .any(|row| effort_id(row).is_some())
    }) || grouped_routes(host, None).is_some()
}

pub(super) fn mode_id(id: &str) -> bool {
    matches!(id, "mode" | "behavior_mode")
}

fn extra_id(id: &str) -> bool {
    !mode_id(id) && !matches!(id, "model" | "reasoning_effort")
}

/// Resolve an action against the advertised select, independently of popup traversal.
pub fn can_change_extra(host: &Host, id: &str) -> bool {
    extra_id(id)
        && host.pending_setting("model").is_none()
        && host
            .iter_session_settings()
            .any(|row| row.opt_str("id") == Some(id))
}

#[cfg(test)]
mod fallback_catalog_tests {
    use super::*;
    use proteus_extension::json;

    #[test]
    fn fallback_stops_at_an_advertised_minimum_and_preserves_unknown_ties() {
        for data in [
            json!({}),
            json!({"default_reasoning_effort":"high","reasoning_efforts":["minimal"]}),
        ] {
            assert_eq!(
                CatalogEfforts(&data)
                    .fallback(|| -> std::iter::Empty<&str> { panic!("no fallback allowed") }),
                None
            );
        }
        for more in [0, 10] {
            let mut names = vec!["minimal", "alpha", "beta"];
            names.extend(std::iter::repeat_n("extra", more));
            let data = json!({"reasoning_efforts":names});
            let cat = CatalogEfforts(&data);
            let offered =
                ["effort:beta", "effort:minimal"]
                    .into_iter()
                    .chain(std::iter::once_with(|| {
                        panic!("must not visit lower-priority tail")
                    }));
            assert_eq!(cat.fallback(|| offered), Some("effort:minimal"));
            assert_eq!(
                cat.fallback(|| ["effort:beta", "effort:alpha"].into_iter()),
                Some("effort:beta")
            );
        }
    }
}
