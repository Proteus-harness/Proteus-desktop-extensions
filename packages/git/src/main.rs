mod cache;
mod changes;
mod details;
mod document;
mod graph;
mod history;
mod history_data;
mod inline_list;
mod list;
mod model;
mod panel;
mod widgets;

#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use proteus_extension::ui::{badge_preview, muted, tree};
use proteus_extension::{
    ApiError, Extension, HTTP_POLL, Host, PendingHttp, Result, Surface, Value, ValueExt, json, run,
};

use details::GraphHit;
use history_data::Log;
use model::{Document, Group};

const POLL: Duration = Duration::from_secs(5);
const REMOTE: Duration = Duration::from_secs(130);
const HOOKS: Duration = Duration::from_secs(120);

#[derive(Default)]
pub struct Git {
    /// The API replaces this immutable status snapshot as a whole. A panel or
    /// action may borrow its entries while mutating other extension state.
    changes: Arc<Value>,
    // A summary can refresh the badge, but never satisfies a detailed view.
    badge_summary: Option<BadgeSummary>,
    deadline: Option<Instant>,
    /// Branch picker has a separate freshness window from the working-tree snapshot.
    branches: Option<BranchSnapshot>,
    /// History of the current branch and, for the graph document, of every ref.
    log: Option<Log>,
    graph: Option<Log>,
    graph_revision: Option<String>,
    graph_deadline: Option<Instant>,
    legacy_graph_poll: bool,
    /// Whether HEAD has a parent to uncommit to, by HEAD's short hash.
    head_parent: Option<(String, bool)>,
    /// Even a null or partial reply establishes the first detailed baseline.
    has_detailed_snapshot: bool,
    collapsed: HashSet<&'static str>,
    group: Group,
    /// Only panels displaying History need the shared log. The host owns tab selection.
    history_panels: HashSet<String>,
    // Selection is a property of the mounted changes tree, not of the worktree.
    selected_rows: HashMap<String, String>,
    // Selection shown by the graph inspector, not the branch history list.
    commit: Option<String>,
    // Only untouched automatic text belongs to Amend.
    message: Rc<str>,
    draft: AmendDraft,
    amend: bool,
    /// The commit editor is hidden, only its footer shows.
    editor_collapsed: bool,
    signoff: bool,
    no_verify: bool,
    error: Option<String>,
    mutation: Option<(PendingHttp, Mutation)>,
    // Branch history and the graph have independent next pages.
    pending_log_page: bool,
    pending_graph_page: bool,
    /// Revision-invalidated working diffs with a separate 16-entry/8 MiB LRU.
    diffs: cache::WorkingCache,
    change_pages: HashMap<String, changes::Page>,
    /// Immutable commits and file patches share an entry/byte-bounded LRU.
    history_cache: cache::HistoryCache,
    /// File picked in a commit document, by commit hash.
    commit_files: HashMap<String, String>,
    detail_folders: HashSet<String>,
    graph_query: details::GraphQuery,
    graph_case: bool,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum AmendDraft {
    #[default]
    Authored,
    LegacyPrefill,
    Loading,
    Ready,
    Unavailable,
}

impl AmendDraft {
    fn wait(self) -> Option<&'static str> {
        match self {
            Self::Loading => Some("Загрузка исходного сообщения коммита…"),
            Self::Unavailable => Some("Введите сообщение или выберите Amend заново"),
            _ => None,
        }
    }
}

enum Mutation {
    Changes,
    Refresh,
    Remote,
    Checkout(String),
    Commit { clear_draft: bool },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Checkout {
    Branch,
    Detached,
    Unknown,
}

/// The badge owns only its display data, not the detailed status payload
/// that older or partial server replies may still include.
struct BadgeSummary {
    label: String,
    checkout: Checkout,
    repository: bool,
    count: u64,
    truncated: bool,
    sync: String,
}

impl BadgeSummary {
    fn from_changes(changes: &Value) -> Self {
        let (label, checkout) = checkout_label(changes);
        Self {
            label: label.to_owned(),
            checkout,
            repository: changes.bool("repository"),
            count: changes["count"]
                .as_u64()
                .unwrap_or_else(|| changes.list("entries").len() as u64),
            truncated: changes.bool("truncated"),
            sync: match changes.opt_str("upstream").filter(|up| !up.is_empty()) {
                None => match checkout {
                    Checkout::Branch => "Ветка не опубликована",
                    Checkout::Detached => "HEAD не привязан к ветке",
                    Checkout::Unknown => "Нет данных о ветке",
                }
                .to_owned(),
                Some(upstream) => format!(
                    "{upstream}: ↑{} ↓{}",
                    changes.at("ahead"),
                    changes.at("behind")
                ),
            },
        }
    }

    fn title(&self) -> String {
        match self.checkout {
            Checkout::Branch => format!("Branch {}", self.label),
            Checkout::Detached => format!("Commit {}", self.label),
            Checkout::Unknown => "Git".to_owned(),
        }
    }

    fn lines(&self) -> Vec<String> {
        // The summary count bounds the observed records, not the whole worktree.
        let changes = match (self.truncated, self.count) {
            (false, count) => format!("Изменений: {count}"),
            (true, 0) => "Число изменений неизвестно: список обрезан".to_owned(),
            (true, count) => format!("Изменений: не менее {count} (список обрезан)"),
        };
        vec![changes, self.sync.clone()]
    }

    fn symbolic_branch(&self) -> Option<&str> {
        (self.checkout == Checkout::Branch).then_some(&self.label)
    }
}

struct BranchSnapshot {
    current: Option<String>,
    names: Vec<String>,
    truncated: bool,
    refresh_at: Instant,
}

impl BranchSnapshot {
    fn inventory_note(&self, empty: &'static str) -> Option<&'static str> {
        if self.truncated {
            Some("Список веток неполный.")
        } else {
            self.names.is_empty().then_some(empty)
        }
    }
}

fn branch_names(reply: Arc<Value>) -> Vec<String> {
    // A cached GET also contains upstream and commit metadata. Copy only the
    // picker labels; an uncached response can still donate its own strings.
    let mut reply = match Arc::try_unwrap(reply) {
        Ok(reply) => reply,
        Err(shared) => {
            return shared
                .list("branches")
                .iter()
                .map(|row| row.str("name").to_owned())
                .collect();
        }
    };
    let Some(Value::Array(branches)) = reply.get_mut("branches").map(Value::take) else {
        return Vec::new();
    };
    let mut names = Vec::with_capacity(branches.len());
    for mut branch in branches {
        let name = match branch.get_mut("name").map(Value::take) {
            Some(Value::String(name)) => name,
            _ => String::new(),
        };
        names.push(name);
    }
    names
}

/// The settings example owns its sample rows. Grouping, collapsed sections,
/// and the selection of a real worktree do not describe that example.
fn preview(host: &Host) -> Value {
    let entries = [
        json!({"path":"src/main.rs","status":"modified","staged":false}),
        json!({"path":"README.md","status":"added","staged":true}),
    ];
    let (rows, _, _) = panel::change_rows(&entries, Group::default(), &HashSet::new(), None);
    badge_preview(host, badge_face("main"), tree("git-preview", rows, "tree"))
}

impl Extension for Git {
    fn poll(&self) -> Option<Duration> {
        Some(if self.mutation.is_some() {
            HTTP_POLL
        } else {
            POLL
        })
    }

    fn poll_during_input() -> bool {
        true
    }

    fn poll_badges_last() -> bool {
        true
    }

    fn session_changed(&mut self, _: &mut Host) {
        *self = Self {
            group: self.group,
            editor_collapsed: self.editor_collapsed,
            collapsed: std::mem::take(&mut self.collapsed),
            ..Self::default()
        };
    }

    fn event(&mut self, _: &mut Host, event: &str) {
        if matches!(event, "session_opened" | "run_settled") {
            self.deadline = None;
            self.graph_deadline = None;
            self.branches = None;
        }
    }

    fn closed(&mut self, _: &mut Host, view: &str) {
        self.selected_rows.remove(view);
        self.history_panels.remove(view);
        self.change_pages.remove(view);
        self.diffs.release_reader(view);
    }

    fn render(
        &mut self,
        host: &mut Host,
        view: &str,
        surface: Surface,
        argument: Option<&str>,
    ) -> Result {
        // A view ID can change from a panel to a document/preview without a
        // close. Only the currently mounted panel can own its tab selection.
        if surface != Surface::Panel || !host.is_shown(view) {
            self.history_panels.remove(view);
        }
        if surface != Surface::Panel {
            self.selected_rows.remove(view);
        }
        if surface != Surface::Document
            || !matches!(Document::parse(argument.unwrap_or("")), Document::Changes)
        {
            self.change_pages.remove(view);
        }
        if surface != Surface::Document {
            self.diffs.release_reader(view);
        }
        if surface == Surface::Preview {
            host.show(view, preview(host));
            return Ok(());
        }
        if host.session.as_deref().is_none_or(str::is_empty) {
            if surface == Surface::Badge {
                host.hide_badge(view, "Git");
            } else {
                host.show(view, muted("Нет активной сессии."));
            }
            return Ok(());
        }
        self.finish_mutation(host);
        self.continue_history(host);
        if surface == Surface::Badge {
            if self
                .deadline
                .is_none_or(|deadline| Instant::now() >= deadline)
            {
                let changes =
                    host.deferred_shared_api("/workspace/changes", &[("view", "summary")])?;
                self.badge_summary = Some(BadgeSummary::from_changes(&changes));
                self.deadline = Some(Instant::now() + POLL);
            }
            let detailed;
            let badge = if let Some(summary) = &self.badge_summary {
                summary
            } else {
                detailed = BadgeSummary::from_changes(&self.changes);
                &detailed
            };
            host.send_badge(
                view,
                &badge.title(),
                badge.lines(),
                Some(badge_face(&badge.label)),
                !badge.repository,
            );
            return Ok(());
        }
        if surface == Surface::Popup {
            let root = self.branch_picker(host)?;
            host.show(view, root);
            return Ok(());
        }
        match surface {
            Surface::Panel => {
                self.refresh(host)?;
                self.continue_amend(host);
                let root = self.panel(host, view);
                host.show(view, root);
            }
            Surface::Document => {
                let document = Document::parse(argument.unwrap_or(""));
                if matches!(document, Document::Changes | Document::Diff(_)) {
                    self.diffs.read_from(view);
                } else {
                    self.diffs.release_reader(view);
                }
                match &document {
                    Document::Commit(_) => {}
                    Document::Graph => self.refresh_graph(host)?,
                    Document::Changes | Document::Diff(_) => self.refresh(host)?,
                }
                let title = match &document {
                    Document::Commit(hash) => format!("Commit {hash}"),
                    Document::Graph => "Commit Graph".into(),
                    Document::Changes => "Working Tree".into(),
                    Document::Diff(path) => format!("{} · Diff", model::name(path)),
                };
                let root = self.document(host, view, &document)?;
                host.show_with_title(view, root, &title);
            }
            Surface::Badge
            | Surface::Popup
            | Surface::Page
            | Surface::Content
            | Surface::Preview => {}
        }
        Ok(())
    }

    fn action(&mut self, host: &mut Host, view: &str, action: &str, value: &Value) -> Result {
        let surface = host.surface(view);
        if surface == Some(Surface::Preview) || action == "tab" && surface != Some(Surface::Panel) {
            return Ok(());
        }
        if action != "message" {
            self.error = None;
        }
        let paths = || -> Vec<&str> {
            match value {
                Value::String(path) => vec![path.as_str()],
                Value::Array(items) => items.iter().filter_map(Value::as_str).collect(),
                _ => Vec::new(),
            }
        };
        match action {
            "tab" => self.select_panel_tab(view, value),
            "group" => {
                self.group = match value.as_str() {
                    Some("staging") => Group::Staging,
                    _ => Group::Status,
                }
            }
            "message" => self.edit_message(value.as_str().unwrap_or("")),
            "amend" => self.toggle_amend(host),
            "toggle_editor" => self.editor_collapsed = !self.editor_collapsed,
            "signoff" => self.signoff = !self.signoff,
            "no_verify" => self.no_verify = !self.no_verify,
            "commit" => self.commit(host, value.as_str()),
            "stage" | "unstage" | "discard" => {
                let paths = paths();
                if !paths.is_empty() {
                    self.write(
                        host,
                        &format!("/workspace/{action}"),
                        json!({"paths": paths}),
                    );
                }
            }
            "stage_all" | "unstage_all" | "discard_all" => {
                let path = format!("/workspace/{}", action.trim_end_matches("_all"));
                self.write(host, &path, json!({"all": true}));
            }
            "discard_tracked" => {
                let paths: Vec<&str> = self
                    .changes
                    .list("entries")
                    .iter()
                    .filter(|entry| !model::created(entry) && !model::conflict(entry))
                    .map(|entry| entry.str("path"))
                    .collect();
                if !paths.is_empty() {
                    self.write(host, "/workspace/discard", json!({"paths": paths}));
                }
            }
            "trash" | "trash_untracked" => {
                let paths = if action == "trash" {
                    paths()
                } else {
                    self.changes
                        .list("entries")
                        .iter()
                        .filter(|entry| model::untracked(entry))
                        .map(|entry| entry.str("path"))
                        .collect()
                };
                if !paths.is_empty() {
                    self.submit(
                        host,
                        "/workspace/delete",
                        json!({"paths": paths}),
                        POLL,
                        Mutation::Refresh,
                    );
                }
            }
            "ignore" | "exclude" => {
                let target = if action == "ignore" {
                    "gitignore"
                } else {
                    "exclude"
                };
                let body = json!({"paths": paths(), "target": target});
                self.write(host, "/workspace/ignore", body);
            }
            "stash" | "stash_staged" => {
                let body = json!({"staged_only": action == "stash_staged"});
                self.write(host, "/workspace/stash", body);
            }
            "stash_pop" => {
                self.write(host, "/workspace/stash/pop", json!({}));
            }
            "uncommit" => {
                self.write(host, "/workspace/uncommit", json!({}));
            }
            "fetch" | "pull" | "pull_rebase" | "push" | "force_push" | "publish" => {
                let (path, body) = match action {
                    "fetch" => ("/workspace/fetch", json!({})),
                    "pull" => ("/workspace/pull", json!({})),
                    "pull_rebase" => ("/workspace/pull", json!({"rebase": true})),
                    "push" => ("/workspace/push", json!({})),
                    "force_push" => ("/workspace/push", json!({"force": true})),
                    _ => ("/workspace/push", json!({"set_upstream": true})),
                };
                self.submit(host, path, body, REMOTE, Mutation::Remote);
            }
            "checkout" | "create_branch" => {
                let (branch, create) = match action {
                    "checkout" => (value.as_str().unwrap_or("").to_owned(), false),
                    _ => (value.str("text").trim().to_owned(), true),
                };
                if !branch.is_empty() {
                    self.submit(
                        host,
                        "/workspace/checkout",
                        json!({"branch": branch, "create": create}),
                        HOOKS,
                        Mutation::Checkout(view.to_owned()),
                    );
                }
            }
            "copy" => host.clipboard(value.as_str().unwrap_or("")),
            "copy_path" => {
                let path = value.as_str().unwrap_or("");
                let full = match host.workspace.as_deref() {
                    Some(root) => format!("{}/{path}", root.trim_end_matches('/')),
                    None => path.to_owned(),
                };
                host.clipboard(&full);
            }
            "diff" => {
                let path = value.as_str().unwrap_or("");
                self.select_row(host, view, path);
                self.diffs.remove(path);
                host.open_document(&Document::Diff(path).argument(), true, true);
            }
            "changes_page" => {
                if surface == Some(Surface::Document)
                    && host
                        .argument(view)
                        .is_some_and(|arg| matches!(Document::parse(arg), Document::Changes))
                    && let Some(page) = self.change_pages.get_mut(view)
                {
                    page.navigate(value);
                }
            }
            "diff_all" => {
                // The panel opens this document. A retry in the document
                // also drops the failed read before reloading its patches.
                let argument = Document::Changes.argument();
                if host.surface(view) == Some(Surface::Document)
                    && host.argument(view) == Some(argument.as_str())
                {
                    self.invalidate_status_read(host);
                }
                self.diffs.clear();
                for page in self.change_pages.values_mut() {
                    page.refresh();
                }
                host.open_document(&argument, true, true);
            }
            "graph" => {
                // Only an explicit jump from a commit document targets that commit.
                if let Some(hash) = value.as_str() {
                    // A delayed button from a previous document must not retarget the graph.
                    let current = host.argument(view).map(Document::parse);
                    if host.surface(view) != Some(Surface::Document)
                        || !matches!(current, Some(Document::Commit(id)) if hash
                            .get(..id.len()).is_some_and(|prefix| prefix.eq_ignore_ascii_case(id)))
                    {
                        return Ok(());
                    }
                    self.commit = Some(hash.to_owned());
                }
                host.open_document(&Document::Graph.argument(), false, true);
            }
            "open_commit" | "keep_commit" => {
                let hash = value.as_str().unwrap_or("");
                if !hash.is_empty() {
                    if host.surface(view) == Some(Surface::Document)
                        && host.argument(view).map(Document::parse) == Some(Document::Graph)
                    {
                        self.commit = Some(hash.to_owned());
                    }
                    host.open_document(&self.commit_argument(hash), action != "keep_commit", true);
                }
            }
            "more" | "graph_more" => {
                self.request_history_page(host, action == "graph_more");
            }
            "refresh" => {
                self.invalidate_status_read(host);
                self.invalidate_refs();
            }
            "tree" => {
                let changes = Arc::clone(&self.changes);
                self.tree(
                    host,
                    view,
                    value.str("id"),
                    value.str("event"),
                    changes.list("entries"),
                );
            }
            "log" | "graph_log" => {
                let hash = value.str("id");
                if action == "graph_log" {
                    self.commit = Some(hash.to_owned());
                }
                if action == "log" || value.str("event") == "open" {
                    host.browse_document(&self.commit_argument(hash), value.str("event"));
                }
            }
            "close_commit_details" => self.commit = None,
            "graph_search" => {
                self.graph_query.set(value.as_str().unwrap_or(""));
                self.select_graph_hit(GraphHit::First);
            }
            "graph_case" => {
                self.graph_case = !self.graph_case;
                self.select_graph_hit(GraphHit::First);
            }
            "graph_previous" => self.select_graph_hit(GraphHit::Previous),
            "graph_next" => self.select_graph_hit(GraphHit::Next),
            "detail_file" => self.detail_file(host, value.str("id"), value.str("event")),
            "all_commit_files" => {
                if let Some(argument) = host.argument(view)
                    && let Document::Commit(hash) = Document::parse(argument)
                {
                    self.commit_files.remove(hash);
                }
            }
            _ => {}
        }
        Ok(())
    }
}

fn badge_face(branch: &str) -> Value {
    json!({"type":"text", "text":branch, "icon":true, "caret":true, "tone":"muted"})
}

fn branch_name(changes: &Value) -> &str {
    checkout_label(changes).0
}

fn checkout_label(changes: &Value) -> (&str, Checkout) {
    let branch = changes.get("branch");
    if let Some(name) = branch
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
    {
        return (name, Checkout::Branch);
    }
    let detached = changes.str("detached_head");
    if !detached.is_empty() {
        return (detached, Checkout::Detached);
    }
    let short = changes.at("head").str("short");
    if short.is_empty() {
        return ("—", Checkout::Unknown);
    }
    // Full status has an explicit null branch in a detached checkout. A
    // partial response with no branch field only gives us the short hash.
    let checkout = if branch.is_some_and(Value::is_null) {
        Checkout::Detached
    } else {
        Checkout::Unknown
    };
    (short, checkout)
}

// Only a full OID from this detailed status can bind a deferred Amend read.
fn amend_oid(changes: &Value) -> Option<&str> {
    let head = changes.at("head");
    let short = head.str("short");
    head.opt_str("hash").filter(|oid| {
        !short.is_empty()
            && matches!(oid.len(), 40 | 64)
            && oid.bytes().all(|c| c.is_ascii_hexdigit())
            && oid
                .get(..short.len())
                .is_some_and(|s| s.eq_ignore_ascii_case(short))
    })
}

fn refs_identity(changes: &Value) -> (&Value, &Value, &Value) {
    (
        changes.at("branch"),
        changes.at("head").at("short"),
        changes.at("refs_revision"),
    )
}

impl Git {
    fn select_panel_tab(&mut self, view: &str, value: &Value) {
        if value.as_u64().unwrap_or(0) as usize == 1 {
            if !self.history_panels.contains(view) {
                self.history_panels.insert(view.to_owned());
            }
        } else {
            self.history_panels.remove(view);
        }
    }

    fn continue_history(&mut self, host: &Host) {
        if self.pending_log_page {
            self.request_history_page(host, false);
        }
        if self.pending_graph_page {
            self.request_history_page(host, true);
        }
    }

    fn request_history_page(&mut self, host: &Host, all: bool) {
        let pending = match self.more(host, all) {
            Ok(()) => false,
            Err(error) if error.is::<proteus_extension::HttpPending>() => true,
            Err(error) => {
                self.error = Some(error.to_string());
                false
            }
        };
        if all {
            self.pending_graph_page = pending;
        } else {
            self.pending_log_page = pending;
        }
    }

    fn refresh(&mut self, host: &Host) -> Result {
        if self.badge_summary.is_some()
            || self
                .deadline
                .is_none_or(|deadline| Instant::now() >= deadline)
        {
            let changes = host.deferred_shared_api("/workspace/changes", &[])?;
            self.update(changes);
        }
        Ok(())
    }

    fn refresh_graph(&mut self, host: &Host) -> Result {
        if self.legacy_graph_poll
            || host.has_session_view(|surface, argument| match surface {
                Surface::Panel => true,
                Surface::Document => matches!(
                    Document::parse(argument.unwrap_or("")),
                    Document::Changes | Document::Diff(_)
                ),
                _ => false,
            })
        {
            // A visible file view in this session needs full status anyway.
            return self.refresh(host);
        }
        if self
            .graph_deadline
            .is_some_and(|deadline| Instant::now() < deadline)
        {
            return Ok(());
        }
        match host.deferred_shared_api("/workspace/changes/refs", &[]) {
            Ok(reply) => match reply.get("refs_revision") {
                Some(Value::String(revision)) => self.observe_graph_refs(Some(revision)),
                Some(Value::Null) => self.observe_graph_refs(None),
                _ => proteus_extension::bail!("invalid Git refs revision"),
            },
            Err(error)
                if error.downcast_ref::<ApiError>().is_some_and(|error| {
                    error.status == 404 && error.message == "unknown app-server HTTP endpoint"
                }) =>
            {
                self.legacy_graph_poll = true;
                return self.refresh(host);
            }
            Err(error) => return Err(error),
        }
        Ok(())
    }

    fn observe_graph_refs(&mut self, revision: Option<&str>) {
        if self.graph_revision.as_deref() != revision {
            self.graph = None;
            self.graph_revision = revision.map(str::to_owned);
        }
        self.graph_deadline = Some(Instant::now() + POLL);
    }

    fn update(&mut self, changes: impl Into<Arc<Value>>) {
        let changes = changes.into();
        // A status/count snapshot is not a content revision: a same-size
        // edit can retain both the status and +N/−M. Keep only patches whose
        // per-path source token still matches, preserving unrelated caches.
        self.diffs.retain_revisions(changes.list("entries"));
        if !self.change_pages.is_empty() {
            let before = self.changes.list("entries");
            let after = changes.list("entries");
            if before
                .iter()
                .map(|entry| entry.str("path"))
                .ne(after.iter().map(|entry| entry.str("path")))
            {
                self.change_pages.clear();
            } else {
                for page in self.change_pages.values_mut() {
                    page.revalidate(after);
                }
            }
        }
        // The previous detailed reply already owns these fields. The badge
        // may be newer, but does not establish the catalog/history baseline.
        if matches!(self.draft, AmendDraft::Loading | AmendDraft::Ready)
            && !amend_oid(&self.changes)
                .zip(amend_oid(&changes))
                .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
        {
            // Keep Amend selected, but never substitute another commit's text.
            if self.draft == AmendDraft::Ready {
                self.message = Rc::default();
            }
            self.draft = AmendDraft::Unavailable;
        }
        let current_refs = refs_identity(&changes);
        if !self.has_detailed_snapshot || refs_identity(&self.changes) != current_refs {
            // The first detailed view does not invalidate a fresh picker
            // snapshot if both agree on the current symbolic branch.
            let picker = if !self.has_detailed_snapshot {
                self.branches.take().filter(|snapshot| {
                    snapshot.current.as_deref()
                        == current_refs.0.as_str().filter(|name| !name.is_empty())
                })
            } else {
                None
            };
            self.log = None;
            self.branches = picker;
            // Older full replies cannot use the shared token; retain their
            // existing branch/HEAD invalidation rule.
            if current_refs.2.as_str().is_none() {
                self.graph = None;
            }
            self.has_detailed_snapshot = true;
        }
        if let Some(revision) = current_refs.2.as_str() {
            self.observe_graph_refs(Some(revision));
        } else if changes.get("repository") == Some(&Value::Bool(false)) {
            self.observe_graph_refs(None);
        } else {
            self.graph_deadline = None;
        }
        self.changes = changes;
        self.badge_summary = None;
        self.deadline = Some(Instant::now() + POLL);
    }

    fn invalidate_status_read(&mut self, host: &Host) {
        // Drop the SDK's one-second response (including errors), not just our deadline.
        host.invalidate_http_reads();
        self.deadline = None;
    }

    fn invalidate_refs(&mut self) {
        self.branches = None;
        self.log = None;
        self.graph = None;
        self.graph_deadline = None;
        self.pending_log_page = false;
        self.pending_graph_page = false;
    }

    fn submit(
        &mut self,
        host: &Host,
        path: &str,
        body: Value,
        timeout: Duration,
        mutation: Mutation,
    ) -> Option<()> {
        if self.mutation.is_some() {
            self.error = Some("Дождитесь завершения текущей операции Git.".into());
            return None;
        }
        let mut payload = json!({"session_dir": host.session});
        if let (Some(payload), Value::Object(fields)) = (payload.as_object_mut(), body) {
            payload.extend(fields);
        }
        match host.background_post(path, payload, timeout) {
            Err(error) => {
                self.error = Some(error.to_string());
                None
            }
            Ok(request) => {
                self.mutation = Some((request, mutation));
                self.error = None;
                Some(())
            }
        }
    }

    fn write(&mut self, host: &Host, path: &str, body: Value) -> Option<()> {
        self.submit(host, path, body, HOOKS, Mutation::Changes)
    }

    fn finish_mutation(&mut self, host: &Host) -> Option<bool> {
        let result = self.mutation.as_ref()?.0.try_result()?;
        let (_, mutation) = self.mutation.take().expect("completed Git request");
        let mut result = match result {
            Ok(result) => result,
            Err(error) => {
                self.error = Some(error.to_string());
                return Some(false);
            }
        };
        self.error = None;
        host.invalidate_http_reads();
        match mutation {
            Mutation::Refresh => self.deadline = None,
            _ => {
                if result.get("commit").is_some() {
                    result = result
                        .get_mut("changes")
                        .map(Value::take)
                        .unwrap_or_default();
                }
                self.update(result);
            }
        }
        match mutation {
            Mutation::Checkout(view) => {
                self.branches = None;
                host.close_popup_for(&view);
            }
            Mutation::Remote => self.invalidate_refs(),
            Mutation::Commit { clear_draft: true } => {
                self.message = Rc::default();
                self.amend = false;
                self.draft = AmendDraft::Authored;
            }
            _ => {}
        }
        Some(true)
    }

    // A receipt may clear only the draft it submitted. Changing the text or
    // mode and later changing it back is still a new draft; a field echo is not.
    fn preserve_new_draft(&mut self) {
        if let Some((_, Mutation::Commit { clear_draft })) = &mut self.mutation {
            *clear_draft = false;
        }
    }

    fn toggle_amend(&mut self, host: &Host) {
        self.preserve_new_draft();
        self.amend = !self.amend;
        if self.amend {
            if self.message.trim().is_empty() {
                if amend_oid(&self.changes).is_some() {
                    self.draft = AmendDraft::Loading;
                    self.continue_amend(host);
                    return;
                }
                // Legacy status has no exact snapshot identity; keep its old
                // synchronous/cached path, never apply a late short-hash result.
                if self.changes.at("head").get("hash").is_some() {
                    self.draft = AmendDraft::Unavailable;
                    return;
                }
                let short = self.changes.at("head").str("short").to_owned();
                let message = self
                    .commit_details(host, &short)
                    .map(|commit| {
                        let (summary, body) =
                            (commit.fields.str("summary"), commit.fields.str("body"));
                        if body.is_empty() {
                            summary.to_owned()
                        } else {
                            format!("{summary}\n\n{body}")
                        }
                    })
                    .unwrap_or_else(|_| self.changes.at("head").str("summary").to_owned());
                self.message = message.into();
                self.draft = AmendDraft::LegacyPrefill;
            }
        } else if matches!(
            std::mem::take(&mut self.draft),
            AmendDraft::LegacyPrefill | AmendDraft::Ready
        ) {
            self.message = Rc::default();
        }
    }

    fn continue_amend(&mut self, host: &Host) {
        if self.draft != AmendDraft::Loading {
            return;
        }
        let status = Arc::clone(&self.changes);
        let Some(oid) = amend_oid(&status) else {
            self.draft = AmendDraft::Unavailable;
            return;
        };
        let result = self.commit_inspector_data(host, oid).and_then(|snapshot| {
            let commit = &snapshot.fields;
            let Some((subject, body)) = commit.opt_str("summary").zip(commit.opt_str("body"))
            else {
                proteus_extension::bail!("Неполное сообщение коммита");
            };
            if !commit.str("hash").eq_ignore_ascii_case(oid) {
                proteus_extension::bail!("Ответ относится к другому коммиту");
            }
            Ok(if body.is_empty() {
                subject.to_owned()
            } else {
                format!("{subject}\n\n{body}")
            })
        });
        match result {
            Ok(message) => {
                self.message = message.into();
                self.draft = AmendDraft::Ready;
            }
            Err(error) if error.is::<proteus_extension::HttpPending>() => {}
            Err(error) => {
                self.error = Some(error.to_string());
                self.draft = AmendDraft::Unavailable;
            }
        }
    }

    fn edit_message(&mut self, typed: &str) {
        if typed != &*self.message {
            self.preserve_new_draft();
            self.message = typed.into();
            self.draft = AmendDraft::Authored;
        }
    }

    fn commit(&mut self, host: &Host, typed: Option<&str>) {
        if let Some(typed) = typed {
            self.edit_message(typed);
        }
        if let Some(reason) = self.draft.wait() {
            self.error = Some(reason.to_owned());
            return;
        }
        let entries = self.changes.list("entries");
        let (counts, candidate) = model::Counts::scan(entries);
        let suggestion = if self.message.is_empty() {
            model::suggestion(candidate)
        } else {
            None
        };
        let button = model::commit_button(counts, self.amend, &self.message, suggestion.as_deref());
        let message = match button.message {
            Ok(message) => message,
            Err(reason) => {
                self.error = Some(reason.to_owned());
                return;
            }
        };
        let body = json!({"message": message, "amend": self.amend,
                          "signoff": self.signoff, "no_verify": self.no_verify,
                          "all_tracked": button.all_tracked});
        self.submit(
            host,
            "/workspace/commit",
            body,
            HOOKS,
            Mutation::Commit { clear_draft: true },
        );
    }

    fn branch_snapshot(&mut self, host: &Host) -> Result<&BranchSnapshot> {
        if self
            .branches
            .as_ref()
            .is_none_or(|snapshot| Instant::now() >= snapshot.refresh_at)
        {
            let reply = host.deferred_shared_api("/workspace/branches", &[])?;
            let current = match reply.get("current") {
                Some(Value::String(name)) if !name.is_empty() => Some(name.as_str()),
                // Older or partial replies can reuse a known symbolic branch.
                // An explicit null means detached HEAD or no repository.
                None => match &self.badge_summary {
                    Some(badge) => badge.symbolic_branch(),
                    None => self
                        .changes
                        .opt_str("branch")
                        .filter(|name| !name.is_empty()),
                },
                _ => None,
            }
            .map(str::to_owned);
            self.branches = Some(BranchSnapshot {
                current,
                truncated: reply.bool("truncated"),
                names: branch_names(reply),
                refresh_at: Instant::now() + POLL,
            });
        }
        Ok(self.branches.as_ref().expect("branch catalogue was loaded"))
    }
}

fn main() {
    run(Git::default());
}
