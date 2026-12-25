//! Session config: models, reasoning efforts and extension-provided selects.

use std::collections::{BTreeSet, HashMap, HashSet};

use proteus_extension::{
    Host, Value, ValueExt,
    ui::{Node, button, row as buttons, select_owned},
};

pub const DEFAULT: &str = "_default";
pub const GROUPED_PICKER: &str = "widgets.picker.v4";

pub fn config(host: &Host) -> &Value {
    host.state
        .as_ref()
        .map(|state| state.at("config"))
        .unwrap_or(&Value::Null)
}

/// The example projects only its own data, never the session command host.
#[derive(Clone, Copy)]
pub(super) enum Source<'a> {
    Live(&'a Host),
    Example { config: &'a Value, grouped: bool },
}

impl<'a> Source<'a> {
    pub(super) fn live(self) -> Option<&'a Host> {
        match self {
            Self::Live(host) => Some(host),
            Self::Example { .. } => None,
        }
    }

    pub(super) fn config(self) -> &'a Value {
        match self {
            Self::Live(host) => config(host),
            Self::Example { config, .. } => config,
        }
    }

    pub(super) fn has_feature(self, feature: &str) -> bool {
        match self {
            Self::Live(host) => host.has_feature(feature),
            Self::Example { grouped, .. } => grouped && feature == GROUPED_PICKER,
        }
    }

    fn setting(self, id: &str) -> Option<&'a Value> {
        match self {
            Self::Live(host) => host.setting(id),
            Self::Example { config, .. } => config.at("controls").get(id),
        }
    }

    fn pending_setting(self, id: &str) -> Option<&'a Value> {
        self.live()?.pending_setting(id)
    }
}

impl<'a> From<&'a Host> for Source<'a> {
    fn from(host: &'a Host) -> Self {
        Self::Live(host)
    }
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

fn model_catalog(source: Source<'_>) -> &[Value] {
    source.config().list("model_options")
}

// Window-local presentation only. Never mutate a catalog or a session setting:
// the same session can appear in two windows with different preferences.
fn picker<'a>(source: Source<'a>, provider: &str) -> &'a Value {
    source
        .live()
        .and_then(|host| host.preferences().get("picker"))
        .and_then(|all| all.get(provider))
        .unwrap_or(&Value::Null)
}

fn hidden_index(hidden: &[Value]) -> HashSet<&str> {
    hidden.iter().filter_map(Value::as_str).collect()
}

fn visible(prefs: &Value, name: &str) -> bool {
    !prefs.list("hidden").iter().any(|id| id == name)
}

fn version_parts(id: &str) -> (&str, &str) {
    let i = id.find(|c: char| c.is_ascii_digit()).unwrap_or(id.len());
    let (family, rest) = id.split_at(i);
    let end = rest
        .find(|c: char| c != '.' && !c.is_ascii_digit())
        .unwrap_or(rest.len());
    (family, &rest[..end])
}

// Compare dotted numeric sections without parsing integers or losing large values.
struct Version<'a>(&'a str);

impl Version<'_> {
    fn numbers(&self) -> impl Iterator<Item = (usize, &str)> {
        self.0.split('.').filter(|n| !n.is_empty()).map(|n| {
            let n = n.trim_start_matches('0');
            (n.len(), n)
        })
    }
}

impl PartialEq for Version<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for Version<'_> {}

impl PartialOrd for Version<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Version<'_> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.numbers().cmp(other.numbers())
    }
}

pub(super) fn provider_label<'a>(source: Source<'a>, provider: &str) -> Option<&'a str> {
    picker(source, provider)
        .get("label")?
        .as_str()
        .filter(|s| !s.trim().is_empty())
}

pub(super) fn order<'a, T>(
    source: Source<'_>,
    provider: &str,
    items: &mut [T],
    name: impl Fn(&T) -> &'a str,
) {
    order_models(items, name, picker(source, provider).list("order"));
}

fn order_models<'a, T>(items: &mut [T], name: impl Fn(&T) -> &'a str, preferred: &[Value]) {
    if items.len() < 2 {
        return;
    }
    let explicit: HashMap<_, _> = preferred
        .iter()
        .enumerate()
        .filter_map(|(i, id)| Some((id.as_str()?, i)))
        .collect();
    let mut families = HashMap::new();
    for (i, item) in items.iter().enumerate() {
        let id = name(item);
        let family = id.find(|c: char| c.is_ascii_digit()).unwrap_or(id.len());
        families.entry(&id[..family]).or_insert(i);
    }
    // An explicit rank takes priority. Within that rank keep first-seen
    // families, descending numeric versions and stable ties, as before.
    items.sort_by_cached_key(|item| {
        let id = name(item);
        let (family, version) = version_parts(id);
        (
            explicit.get(id).copied().unwrap_or(usize::MAX),
            families[family],
            std::cmp::Reverse(Version(version)),
        )
    });
}

fn hidden_efforts<'a>(source: Source<'a>, model: &SelectedModel<'_>) -> &'a [Value] {
    model.provider.map_or(&[], |provider| {
        picker(source, provider)
            .at("hidden_efforts")
            .list(model.name)
    })
}

pub fn grouped_routes<'a>(
    source: Source<'a>,
    selected: Option<&'a SelectedModel<'a>>,
) -> Option<impl Iterator<Item = (&'a str, ModelRoute<'a>)>> {
    if !source.has_feature(GROUPED_PICKER) {
        return None;
    }
    let mut routes = model_catalog(source)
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
    // An empty user-filtered list is still authoritative. Falling back to
    // the unfiltered legacy select would bring back every hidden model.
    let mut hidden = HashMap::new();
    Some(routes.filter(move |(provider, route)| {
        let prefs = picker(source, provider);
        let ids = prefs.list("hidden");
        // Index large lists once per provider; small lists stay allocation-free.
        let concealed = if ids.len() < 16 {
            !visible(prefs, route.name)
        } else {
            hidden
                .entry(*provider)
                .or_insert_with(|| hidden_index(ids))
                .contains(route.name)
        };
        !concealed && seen.insert((*provider, route.name))
    }))
}

/// A model menu has one source. Fall back to the session select only if the
/// client cannot display any grouped route (including a fully hidden catalog).
pub(super) enum ModelMenu<'a, I> {
    Grouped(I),
    Legacy(LegacyMenu<'a>),
}

/// A bare choice belongs only to the confirmed provider. A label inferred
/// from the catalog can never become a route owner.
pub(super) struct LegacyMenu<'a> {
    owner: Option<&'a str>,
    selection: &'a ModelSelection<'a>,
    options: &'a [Value],
}

pub(super) fn model_menu<'a>(
    selection: &'a ModelSelection<'a>,
) -> Option<ModelMenu<'a, impl Iterator<Item = (&'a str, ModelRoute<'a>)>>> {
    if let Some(routes) = grouped_routes(selection.source, selection.current.as_ref()) {
        let mut routes = routes.peekable();
        routes.peek()?;
        return Some(ModelMenu::Grouped(routes));
    }
    let options = selection.legacy_options()?;
    if options.is_empty() {
        return None;
    }
    let owner = selection
        .confirmed
        .opt_str("provider")
        .filter(|id| !id.is_empty());
    if let Some(provider) = owner {
        let prefs = picker(selection.source, provider);
        if !prefs.list("hidden").is_empty()
            && options.iter().all(|o| !visible(prefs, o.str("value")))
        {
            return None;
        }
    }
    Some(ModelMenu::Legacy(LegacyMenu {
        owner,
        selection,
        options,
    }))
}

impl<'a> LegacyMenu<'a> {
    pub(super) fn switching_routes(&self) -> Option<impl Fn(&Value) -> (Value, bool) + use<'a>> {
        let owner = self.owner?;
        let ModelInput::Pending(pending) = self.selection.input else {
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
                let selected = &route == pending;
                (route, selected)
            }
        })
    }

    pub(super) fn choices(
        self,
    ) -> (
        Option<&'a str>,
        impl Iterator<Item = (&'a Value, std::borrow::Cow<'a, str>)>,
    ) {
        let options = self.options;
        let mut common = self.owner;
        let mut providers = HashMap::new();
        if common.is_none() {
            let catalog = model_catalog(self.selection.source);
            common = catalog
                .first()
                .map(|item| item.str("provider"))
                .filter(|first| catalog.iter().all(|item| item.str("provider") == *first));
            if common.is_none() {
                providers = first_providers(catalog, options);
            }
        }
        let mut rows = options.iter().collect::<Vec<_>>();
        if let Some(provider) = self.owner {
            let prefs = picker(self.selection.source, provider);
            rows.retain(|option| visible(prefs, option.str("value")));
            order(self.selection.source, provider, &mut rows, |option| {
                option.str("value")
            });
        }
        let choices = rows.into_iter().map(move |option| {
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
        let mut host = Host::default();
        host.state = Some(json!({"config":{"model_options":catalog}}));
        let selection = model_selection(&host);
        let (common, choices) = LegacyMenu {
            owner: None,
            selection: &selection,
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

pub fn catalog_error(source: Source<'_>) -> Option<&str> {
    source
        .config()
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
    pub source: Source<'a>,
    confirmed: &'a Value,
    input: ModelInput<'a>,
    catalog_index: std::cell::OnceCell<Option<usize>>,
    pub queued: bool,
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

    pub(super) fn catalog(&self) -> Option<CatalogEfforts<'a>> {
        let entries = model_catalog(self.source);
        let index = *self
            .catalog_index
            .get_or_init(|| catalog_index(entries, self.current.as_ref()?));
        index.map(|index| CatalogEfforts(&entries[index]))
    }

    pub fn legacy_options(&self) -> Option<&'a [Value]> {
        let control = match self.input {
            ModelInput::Confirmed(control) => control,
            ModelInput::Pending(_) => self.source.setting("model"),
        }?;
        Some(control.list("options"))
    }
}

impl<'a> ModelInput<'a> {
    fn value(&self) -> Option<&'a Value> {
        match *self {
            Self::Confirmed(control) => control?.get("value"),
            Self::Pending(value) => Some(value),
        }
    }
}

pub(super) fn model_selection<'a>(source: impl Into<Source<'a>>) -> ModelSelection<'a> {
    selection_with_queue(source, None)
}

pub(super) fn selection_with_queue<'a>(
    source: impl Into<Source<'a>>,
    queued: Option<&'a Value>,
) -> ModelSelection<'a> {
    let source = source.into();
    let input = match queued.or_else(|| source.pending_setting("model")) {
        Some(value) => ModelInput::Pending(value),
        None => ModelInput::Confirmed(source.setting("model")),
    };
    let confirmed = source.config().at("model");
    ModelSelection {
        source,
        queued: queued.is_some(),
        current: selected_from(input.value(), confirmed),
        confirmed,
        input,
        catalog_index: std::cell::OnceCell::new(),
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

#[derive(Clone, Copy)]
pub struct CatalogEfforts<'a>(&'a Value);

/// A pending switch can only preview the target's advertised capabilities.
/// Core may apply an explicit effort from that provider's profile on success.
#[cfg(test)]
pub fn catalog_efforts<'a>(
    source: impl Into<Source<'a>>,
    model: &SelectedModel<'_>,
) -> Option<CatalogEfforts<'a>> {
    let entries = model_catalog(source.into());
    Some(CatalogEfforts(&entries[catalog_index(entries, model)?]))
}

fn catalog_index(entries: &[Value], model: &SelectedModel<'_>) -> Option<usize> {
    let provider = model.provider?;
    entries.iter().position(|entry| {
        entry.opt_str("provider") == Some(provider) && entry.opt_str("name") == Some(model.name)
    })
}

impl<'a> CatalogEfforts<'a> {
    /// Only a choice between distinct advertised efforts needs a preview.
    pub fn preview(
        &self,
        source: Source<'_>,
        model: &SelectedModel<'_>,
    ) -> Option<(Vec<Value>, Option<usize>)> {
        let hidden = hidden_efforts(source, model);
        let mut names = self
            .0
            .list("reasoning_efforts")
            .iter()
            .filter_map(|label| Some((label.as_str()?, label)))
            .filter(|(name, _)| !name.is_empty() && !hidden.iter().any(|id| id == *name));
        let first = names.next()?;
        let second = names.by_ref().find(|(name, _)| *name != first.0)?;
        let mut seen = BTreeSet::from([first.0, second.0]);
        let default = self.default();
        Some(step_labels(
            [first, second]
                .into_iter()
                .chain(names.filter(move |(name, _)| seen.insert(*name))),
            |name| Some(name) == default,
        ))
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

/// Only a confirmed, provider-qualified route can own an automatic effort.
pub(super) struct FallbackEffort<'a> {
    pub provider: &'a str,
    pub name: &'a str,
    pub effort: &'a str,
}

pub(super) fn fallback_effort<'a>(
    selection: &ModelSelection<'a>,
    control: &'a Value,
) -> Option<FallbackEffort<'a>> {
    let host = selection.source.live()?;
    let state = host.state.as_ref()?;
    // A connected draft has no activity entry until its first turn.
    if !state.bool("connected")
        // The session-list activity can lag both start and settlement.
        || crate::Model::busy(host)
        || selection.pending()
        || host.pending_setting("reasoning_effort").is_some()
    {
        return None;
    }
    let model = selection.current.as_ref()?;
    let provider = model.provider?;
    let effort = selection.catalog()?.fallback(|| {
        control
            .list("options")
            .iter()
            .filter_map(|option| option.opt_str("value"))
    })?;
    Some(FallbackEffort {
        provider,
        name: model.name,
        effort,
    })
}

pub(super) fn changed_model_value<'a>(host: &Host, click: &'a Value) -> Option<&'a Value> {
    // Reject an unaddressable click before looking up any session state.
    let (name, provider) = match click {
        Value::String(_) => (click, None),
        _ => (click.get("model")?, Some(click.opt_str("provider")?)),
    };
    let model = name.as_str()?;
    // Resolve the click against the same model and offers as the picker.
    let selection = model_selection(host);
    let current = selection.current.as_ref();
    let Some(provider) = provider else {
        return (current.map(|route| route.name) != Some(model)).then_some(click);
    };
    if current.is_some_and(|route| route.matches(provider, model)) {
        return None;
    }
    // Never demote a grouped choice to a name. The active provider may
    // change while this request is behind another command in Desktop.
    Some(click)
}

#[cfg(test)]
mod command_tests {
    use super::*;
    use proteus_extension::json;

    #[test]
    fn legacy_command_borrows_the_click_and_respects_the_effective_route() {
        let mut host = Host::default();
        host.session = Some("fixture".into());
        host.features.insert("session.settings.v1".into());
        host.state = Some(json!({"config":{
            "model":{"provider":"a","name":"old"},
            "session_settings":[{"id":"model","control":{
                "type":"select","value":"old","options":[{"value":"new"}]
            }}]
        }}));
        let qualified = json!({"provider":"a","model":"new","vendor":[1,2]});
        let bare = json!("new");
        let missing = json!({"provider":"a","model":"missing"});
        let command = |host: &Host| changed_model_value(host, &qualified).unwrap();
        assert!(changed_model_value(&host, &json!({"model":"bad"})).is_none());
        assert!(std::ptr::eq(
            changed_model_value(&host, &bare).unwrap(),
            &bare
        ));
        assert!(std::ptr::eq(
            changed_model_value(&host, &missing).unwrap(),
            &missing
        ));
        assert!(std::ptr::eq(command(&host), &qualified));
        host.set_session("model", qualified.clone()).unwrap();
        assert!(changed_model_value(&host, &qualified).is_none());
        host.set_session("model", json!({"provider":"b","model":"different"}))
            .unwrap();
        assert!(std::ptr::eq(command(&host), &qualified));
        host.set_session("model", Value::Null).unwrap();
        assert!(std::ptr::eq(command(&host), &qualified));
    }
}

// The badge needs just the first matching label, not a set of all step IDs.
fn effort_options(control: &Value) -> impl Iterator<Item = (&str, &Value)> {
    control.list("options").iter().filter_map(|option| {
        let id = option.opt_str("value")?;
        (id != DEFAULT).then_some((id, option))
    })
}

impl<'a> ModelSelection<'a> {
    fn effort_control(&self) -> Option<(&'a Value, &'a [Value])> {
        if self.pending() {
            return None;
        }
        let control = self.source.setting("reasoning_effort")?;
        let hidden = self
            .current
            .as_ref()
            .map_or(&[][..], |model| hidden_efforts(self.source, model));
        Some((control, hidden))
    }
}

// Popup indices and clicks keep the first offered row for each visible ID.
fn effort_choices<'a>(
    control: &'a Value,
    hidden: &'a [Value],
) -> impl Iterator<Item = (&'a str, &'a Value)> {
    let mut seen = BTreeSet::new();
    effort_options(control).filter(move |(id, _)| {
        let name = id.strip_prefix("effort:").unwrap_or(id);
        !hidden.iter().any(|item| item == name) && seen.insert(*id)
    })
}

pub(super) fn efforts(
    source: Source<'_>,
) -> Option<(&Value, impl Iterator<Item = (&str, &Value)>)> {
    let (control, hidden) = model_selection(source).effort_control()?;
    Some((control, effort_choices(control, hidden)))
}

// Resolve the wire index before consulting any session state.
fn effort_pick<'a>(source: Source<'a>, step: &Value) -> Option<(&'a Value, &'a Value)> {
    let index = usize::try_from(step.as_u64()?).ok()?;
    let (control, mut choices) = efforts(source)?;
    let option = choices.nth(index)?;
    Some((control, option.1.at("value")))
}

/// Only live actions suppress a repeated value; previews can locally reset a step.
pub(super) fn changed_effort_value<'a>(host: &'a Host, step: &Value) -> Option<&'a Value> {
    let (control, choice) = effort_pick(Source::Live(host), step)?;
    let effective = host
        .pending_setting("reasoning_effort")
        .unwrap_or_else(|| control.at("value"));
    (choice != effective).then_some(choice)
}

/// An in-flight default is scoped to its model and cannot override a
/// later confirmed choice. A plain pending edit still shadows the control.
fn displayed_effort<'a>(
    source: Source<'a>,
    model: Option<&SelectedModel<'_>>,
    saved: impl FnOnce() -> Option<&'a Value>,
) -> Option<&'a Value> {
    let Some(pending) = source.pending_setting("reasoning_effort") else {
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

// Match IDs, not labels. Copy the labels only after the deduplication set drops.
fn step_labels<'a>(
    choices: impl Iterator<Item = (&'a str, &'a Value)>,
    selected: impl Fn(&str) -> bool,
) -> (Vec<Value>, Option<usize>) {
    let mut labels = Vec::new();
    let mut index = None;
    for (id, label) in choices {
        if index.is_none() && selected(id) {
            index = Some(labels.len());
        }
        labels.push(label);
    }
    (labels.into_iter().cloned().collect(), index)
}

/// A single remaining choice renders as a button. Preserve the full sequence
/// (including the first two) in exactly the order used by action indices.
pub(super) fn adjustable_stepper<'a, 's>(
    selection: &'s ModelSelection<'a>,
) -> Option<impl FnOnce() -> (Vec<Value>, EffortSelection) + use<'a, 's>> {
    let (control, hidden) = selection.effort_control()?;
    let mut choices = effort_choices(control, hidden);
    let first = choices.next()?;
    let second = choices.next();
    // A filtered list with one remaining level needs an actionable button,
    // even if the active effort is now hidden. Naturally fixed models do not.
    if second.is_none() && hidden.is_empty() {
        return None;
    }
    // Rendering the picker only needs the fact that a stepper exists. Read
    // its selected value and build its labels only for the summary.
    Some(move || {
        let value = displayed_effort(selection.source, selection.current.as_ref(), || {
            control.get("value")
        });
        let source = current_effort(value, || selection.catalog());
        let labels = std::iter::once(first)
            .chain(second)
            .chain(choices)
            .map(|(id, option)| (id, option.at("name")));
        let (labels, index) = step_labels(labels, |id| match &source {
            Some(EffortSource::Session(chosen)) => id == *chosen,
            Some(EffortSource::Provider(name)) => id.strip_prefix("effort:") == Some(*name),
            None => false,
        });
        let selection = match index {
            Some(index) => EffortSelection::Selected(index),
            None if value.and_then(Value::as_str) == Some(DEFAULT) => EffortSelection::ByProvider,
            None => EffortSelection::Unselected,
        };
        (labels, selection)
    })
}

/// Both live and demo step indices address the same distinct values in display order.
pub fn effort_choice<'a>(source: impl Into<Source<'a>>, step: &Value) -> Option<&'a Value> {
    effort_pick(source.into(), step).map(|(_, choice)| choice)
}

/// A session setting is a complete control ID; a provider default is an unprefixed name.
enum EffortSource<'a> {
    Session(&'a str),
    Provider(&'a str),
}

fn current_effort<'a>(
    value: Option<&'a Value>,
    catalog: impl FnOnce() -> Option<CatalogEfforts<'a>>,
) -> Option<EffortSource<'a>> {
    value
        .and_then(|value| value.as_str().or_else(|| value.opt_str("if_unset")))
        .filter(|value| *value != DEFAULT)
        .map(EffortSource::Session)
        .or_else(|| catalog()?.default().map(EffortSource::Provider))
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
        let source = self.source;
        let model = self.current.as_ref()?;
        if self.pending() {
            return self.catalog()?.default();
        }
        // A pending value shadows the saved value; only its display label may need
        // the select. Otherwise use the very same control for its value and label.
        let control = std::cell::LazyCell::new(|| source.setting("reasoning_effort"));
        let value = displayed_effort(source, Some(model), || {
            control.and_then(|row| row.get("value"))
        });
        match current_effort(value, || self.catalog())? {
            EffortSource::Provider(name) => Some(name),
            EffortSource::Session(id) => control
                .and_then(|row| {
                    effort_options(row)
                        .find_map(|(key, option)| (key == id).then(|| option.str("name")))
                })
                .or_else(|| id.strip_prefix("effort:")),
        }
    }
}

// The badge, popup and action must agree on the rows that have an address.
// A missing or non-string ID is not a setting whose ID is the empty string.
fn addressed_selects(host: &Host) -> impl Iterator<Item = (&str, &Value)> {
    host.iter_session_settings()
        .filter_map(|row| Some((row.opt_str("id")?, row)))
}

/// Duplicate selects keep their own labels and options but use the first value
/// for their ID. An unconfirmed write (including null) shadows that value.
pub(super) fn extra_rows(host: &Host) -> Option<impl Iterator<Item = Value>> {
    let mut rows = addressed_selects(host)
        .filter(|(id, _)| extra_id(id))
        .peekable();
    // Checking availability does not resolve a value or inspect its options.
    rows.peek()?;
    let mut first = HashMap::new();
    Some(std::iter::from_fn(move || {
        let (id, row) = rows.next()?;
        let control = row.at("control");
        let effective = || {
            host.pending_setting(id)
                .unwrap_or_else(|| control.at("value"))
        };
        let selected = if rows.peek().is_some() {
            *first.entry(id).or_insert_with(effective)
        } else {
            // The last key need not be stored. A single row allocates no table.
            first.get(id).copied().unwrap_or_else(effective)
        };
        let offered = control.list("options");
        if speed_id(id) && (2..=4).contains(&offered.len()) {
            let action = format!("setting:{id}");
            let pending = host.pending_setting(id).is_some();
            return Some(buttons(
                offered
                    .iter()
                    .map(|option| {
                        let value = option.at("value");
                        button(option.str("name"), &action)
                            .with("value", value.clone())
                            .with("selected", value == selected)
                            .with("disabled", pending)
                            .maybe("hint", option.opt_str("description"))
                    })
                    .collect(),
            ));
        }
        let choices = control
            .list("options")
            .iter()
            .map(|option| (option.at("value").clone(), option.str("name").to_owned()));
        Some(select_owned(
            id,
            row.str("name"),
            choices,
            selected,
            &format!("setting:{id}"),
        ))
    }))
}

/// With no selected model or catalog warning, a badge needs at least one control
/// or a visible grouped route. Only the first select for an effort ID is active.
pub(super) fn has_badge_source(selection: &ModelSelection<'_>) -> bool {
    // A saved model select is itself a badge source, even without a value or choices.
    if matches!(selection.input, ModelInput::Confirmed(Some(_))) {
        return true;
    }
    let source = selection.source;
    let model_pending = selection.pending();
    let mut effort = None;
    for (id, row) in source.live().into_iter().flat_map(addressed_selects) {
        if id == "model" || extra_id(id) {
            return true;
        }
        if id == "reasoning_effort" && !model_pending && effort.is_none() {
            effort = Some(row.at("control"));
        }
    }
    // Do not inspect a possibly large list of effort choices if another
    // control already makes the badge visible.
    effort.is_some_and(|control| effort_options(control).next().is_some())
        || grouped_routes(source, None).is_some()
}

pub(super) fn mode_id(id: &str) -> bool {
    matches!(id, "mode" | "behavior_mode")
}

fn extra_id(id: &str) -> bool {
    !mode_id(id) && !matches!(id, "model" | "reasoning_effort")
}

/// Resolve an action against the advertised select, independently of popup traversal.
fn speed_id(id: &str) -> bool {
    id.starts_with("model/") && id.ends_with("/service_tier")
}

pub fn can_change_extra(host: &Host, id: &str, value: &Value) -> bool {
    extra_id(id)
        && host.pending_setting("model").is_none()
        && addressed_selects(host).any(|(key, row)| {
            key == id
                && (!speed_id(id)
                    || (host.pending_setting(id).is_none()
                        && row.at("control").at("value") != value
                        && row
                            .at("control")
                            .list("options")
                            .iter()
                            .any(|v| v.at("value") == value)))
        })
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

#[cfg(test)]
mod hidden_model_tests {
    use super::*;

    #[test]
    fn hidden_model_index_matches_legacy_membership() {
        for count in [0, 1, 15, 16, 17, 1024] {
            let rows: Vec<_> = (0..count)
                .map(|i| {
                    if i % 3 == 0 {
                        proteus_extension::json!(i)
                    } else {
                        proteus_extension::json!(format!("模型-{i}"))
                    }
                })
                .collect();
            let prefs = proteus_extension::json!({"hidden": rows});
            let hidden = hidden_index(prefs.list("hidden"));
            for i in 0..=count {
                let name = format!("模型-{i}");
                assert_eq!(hidden.contains(name.as_str()), !visible(&prefs, &name));
                let numeric = i.to_string();
                assert_eq!(
                    hidden.contains(numeric.as_str()),
                    !visible(&prefs, &numeric)
                );
            }
        }
    }
}

#[cfg(test)]
mod rank_tests {
    use super::*;

    #[test]
    fn combined_order_matches_two_stable_passes_with_ties() {
        let names = [
            "alpha-2",
            "alpha-10",
            "alpha-02-old",
            "beta-1",
            "beta-1.3",
            "other",
        ];
        let preferred = [
            Value::from("other"),
            Value::from("beta-1"),
            Value::from(42),
            Value::from("other"),
        ];
        for size in [0, 1, 17, 127, 128, 4096] {
            let mut actual: Vec<_> = (0..size)
                .map(|i| (names[(i * 5) % names.len()], i))
                .collect();
            let mut expected = actual.clone();
            let mut families = HashMap::new();
            for (i, (name, _)) in expected.iter().enumerate() {
                families.entry(version_parts(name).0).or_insert(i);
            }
            expected.sort_by(|a, b| {
                let (af, av) = version_parts(a.0);
                let (bf, bv) = version_parts(b.0);
                families[af]
                    .cmp(&families[bf])
                    .then_with(|| Version(bv).cmp(&Version(av)))
            });
            expected.sort_by_key(|row| {
                preferred
                    .iter()
                    .rposition(|item| item.as_str() == Some(row.0))
                    .unwrap_or(usize::MAX)
            });

            order_models(&mut actual, |row| row.0, &preferred);
            assert_eq!(actual, expected);
        }
    }
}

#[cfg(test)]
#[test]
fn effort_catalog_lookup_belongs_to_the_selected_route_and_this_snapshot() {
    use proteus_extension::json;
    let mut host = Host::default();
    host.state = Some(json!({"config": {
        "model":{"provider":"a","name":"shared"},
        "model_options":[
            {"provider":"b","name":"shared","default_reasoning_effort":"high"},
            {"provider":"a","name":"shared","default_reasoning_effort":"low"},
            {"provider":"a","name":"shared","default_reasoning_effort":"ultra"}
        ]
    }}));
    let selection = model_selection(&host);
    assert!(selection.catalog_index.get().is_none());
    assert_eq!(selection.badge_effort(), Some("low"));
    assert_eq!(selection.catalog_index.get(), Some(&Some(1)));
    let queued = json!({"provider":"b","model":"shared"});
    let pending = selection_with_queue(&host, Some(&queued));
    assert!(pending.effort_control().is_none());
    assert_eq!(pending.badge_effort(), Some("high"));
    assert_eq!(selection.catalog().unwrap().default(), Some("low"));
}

#[cfg(test)]
mod order_tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn large_model_groups_resolve_name_at_most_twice_per_option() {
        let names: Vec<_> = (0..257)
            .map(|i| format!("model-family{}-build", (i * 97) % 257))
            .collect();
        let mut options: Vec<_> = names.iter().map(String::as_str).collect();
        let calls = Cell::new(0);
        order(
            Source::Example {
                config: &Value::Null,
                grouped: true,
            },
            "provider",
            &mut options,
            |name| {
                calls.set(calls.get() + 1);
                name
            },
        );
        assert_eq!(options[0], "model-family256-build");
        assert_eq!(options[256], "model-family0-build");
        eprintln!(
            "{} model name lookups for {} rows",
            calls.get(),
            options.len()
        );
        assert!(calls.get() <= 2 * options.len());
    }
}
