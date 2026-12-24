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
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use proteus_extension::ui::{badge_preview, muted, tree};
use proteus_extension::{
    ApiError, Extension, HTTP_POLL, Host, PendingHttp, Result, Surface, Value, ValueExt,
    ViewReaders, json, run,
};

use details::GraphHit;
use history::Pages;
use model::{AmendDraft, CollapsedSections, Document, Group};

const POLL: Duration = Duration::from_secs(5);
const REMOTE: Duration = Duration::from_secs(130);
const HOOKS: Duration = Duration::from_secs(120);

#[derive(Default)]
pub struct Git {
    /// The API replaces this immutable status snapshot as a whole. A panel or
    /// action may borrow its entries while mutating other extension state.
    changes: Arc<Value>,
    // A redraw of History only needs scalar worktree counts. The weak key
    // detects a new snapshot without retaining its predecessor's entries.
    history_counts: Option<(Weak<Value>, model::Counts)>,
    status_readers: ViewReaders,
    // A summary can refresh the badge, but never satisfies a detailed view.
    badge_summary: Option<BadgeSummary>,
    deadline: Option<Instant>,
    // Only mounted pickers that have published the clean current inventory.
    shown_branches: HashSet<String>,
    /// Panels and popups share branch inventory, separate from the worktree snapshot.
    branches: Option<BranchSnapshot>,
    branch_readers: ViewReaders,
    /// History of the current branch and, for the graph document, of every ref.
    log: Pages<false>,
    /// Pagination errors belong to History, not worktree operations.
    branch_page_error: Option<String>,
    graph: Pages<true>,
    graph_readers: ViewReaders,
    // Only the clean, unselected graph can skip an identical timer redraw.
    shown_graph_pages: HashMap<String, (u64, usize, bool)>,
    graph_revision: Option<String>,
    graph_deadline: Option<Instant>,
    legacy_graph_poll: bool,
    /// Whether HEAD has a parent to uncommit to, by HEAD's short hash.
    head_parent: Option<(String, bool)>,
    /// Even a null or partial reply establishes the first detailed baseline.
    has_detailed_snapshot: bool,
    collapsed: CollapsedSections,
    group: Group,
    /// One sparse record per panel, not per worktree. The host owns tab selection.
    panels: HashMap<String, PanelSelection>,
    // Selection shown by the graph inspector, not the branch history list.
    commit: Option<String>,
    // Only untouched automatic text belongs to Amend.
    message: Rc<str>,
    draft: AmendDraft,
    /// The commit editor is hidden, only its footer shows.
    editor_collapsed: bool,
    signoff: bool,
    no_verify: bool,
    error: Option<String>,
    mutation: Option<(PendingHttp, Mutation)>,
    /// Revision-invalidated working diffs with a separate 16-entry/8 MiB LRU.
    diffs: cache::WorkingCache,
    change_pages: HashMap<String, changes::Page>,
    /// Immutable commits and file patches share an entry/byte-bounded LRU.
    history_cache: cache::HistoryCache,
    /// File picked in a commit document, by commit hash.
    commit_files: HashMap<String, String>,
    /// Only nondefault folder states, keyed by the exact inspector commit.
    detail_folders: HashMap<String, HashSet<String>>,
    graph_query: details::GraphQuery,
    // A read failure in the graph page does not describe worktree mutations.
    graph_page_error: Option<String>,
}

#[derive(Default)]
struct PanelSelection {
    row: Option<String>,
    history: bool,
}

fn amend_text(subject: &str, body: &str) -> Rc<str> {
    if body.is_empty() {
        subject.into()
    } else {
        format!("{subject}\n\n{body}").into()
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

fn branch_names(reply: &Value) -> impl ExactSizeIterator<Item = &str> + DoubleEndedIterator {
    reply.list("branches").iter().map(|row| row.str("name"))
}

/// The settings example owns its sample rows. Grouping, collapsed sections,
/// and the selection of a real worktree do not describe that example.
fn preview(host: &Host) -> Value {
    let entries = [
        json!({"path":"src/main.rs","status":"modified","staged":false}),
        json!({"path":"README.md","status":"added","staged":true}),
    ];
    let collapsed = CollapsedSections::default();
    let (rows, _) = panel::change_rows(&entries, Group::default(), &collapsed, None);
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

    fn event(&mut self, _: &mut Host, event: &str) {
        if matches!(event, "session_opened" | "run_settled") {
            self.deadline = None;
            self.graph_deadline = None;
            self.branches = None;
        }
    }

    fn closed(&mut self, _: &mut Host, view: &str) {
        self.panels.remove(view);
        self.release_branch_reader(view);
        self.release_status_reader(view);
        self.change_pages.remove(view);
        self.diffs.release_reader(view);
        self.release_graph(view);
    }

    fn render(
        &mut self,
        host: &mut Host,
        view: &str,
        surface: Surface,
        argument: Option<&str>,
    ) -> Result {
        let has_session = host.session.as_deref().is_some_and(|s| !s.is_empty());
        if !has_session || !matches!(surface, Surface::Panel | Surface::Popup) {
            self.release_branch_reader(view);
        } else if surface != Surface::Popup {
            self.shown_branches.remove(view);
        }
        // Rebinding drops the panel. A fresh mount resets only the host tab.
        if surface != Surface::Panel {
            self.panels.remove(view);
        } else if !host.is_shown(view) {
            self.select_panel_tab(view, None);
        }
        let document =
            (surface == Surface::Document).then(|| Document::parse(argument.unwrap_or_default()));
        // Older servers use full status even for the graph. Keep its reader
        // until the graph closes rather than changing that fallback.
        if has_session && (surface == Surface::Panel
            || document.as_ref().is_some_and(|doc| doc.reads_worktree() || *doc == Document::Graph))
        {
            self.status_readers.acquire(host, view);
        } else {
            self.release_status_reader(view);
        }
        if document == Some(Document::Graph) && has_session {
            self.graph_readers.acquire(host, view);
        } else {
            self.release_graph(view);
        }
        if document != Some(Document::Changes) {
            self.change_pages.remove(view);
        }
        if document.is_none() {
            self.diffs.release_reader(view);
        }
        if surface == Surface::Preview {
            host.show(view, preview(host));
            return Ok(());
        }
        if !has_session {
            if surface == Surface::Badge {
                host.hide_badge(view, "Git");
            } else {
                host.show(view, muted("Нет активной сессии."));
            }
            return Ok(());
        }
        if self.finish_mutation(host).is_some() && self.status_readers.is_empty() {
            self.release_status_rows();
        }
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
            self.branch_readers.acquire(host, view);
            if let Some(root) = self.branch_picker(host, view)? {
                host.show(view, root);
            }
            return Ok(());
        }
        let Some(document) = document else {
            if surface == Surface::Panel {
                self.refresh(host)?;
                if self.changes.bool("repository") {
                    self.branch_readers.acquire(host, view);
                } else {
                    self.release_branch_reader(view);
                }
                self.continue_amend(host);
                let root = self.panel(host, view);
                host.show_panel_on_change(view, root);
            }
            return Ok(());
        };
        if document.reads_worktree() {
            self.diffs.read_from(host, view);
            self.refresh(host)?;
        } else {
            self.diffs.release_reader(view);
            if document == Document::Graph {
                if let Err(error) = self.refresh_graph(host) {
                    if !error.is::<proteus_extension::HttpPending>() {
                        self.shown_graph_pages.remove(view);
                    }
                    return Err(error);
                }
                if host.is_poll_render()
                    && host.is_shown(view)
                    && let Some(stamp) = self.clean_graph_stamp()
                    && self.shown_graph_pages.get(view) == Some(&stamp)
                {
                    return Ok(());
                }
            }
        }
        let title = match &document {
            Document::Commit(hash) => format!("Commit {hash}"),
            Document::Graph => "Commit Graph".into(),
            Document::Changes => "Working Tree".into(),
            Document::Diff(path) => format!("{} · Diff", model::name(path)),
        };
        let root = self.document(host, view, &document)?;
        if document == Document::Graph {
            if let Some(stamp) = self.clean_graph_stamp() {
                match self.shown_graph_pages.get_mut(view) {
                    Some(seen) => *seen = stamp,
                    None => {
                        self.shown_graph_pages.insert(view.to_owned(), stamp);
                    }
                }
            } else {
                self.shown_graph_pages.remove(view);
            }
        }
        host.show_with_title(view, root, &title);
        Ok(())
    }

    fn action(&mut self, host: &mut Host, view: &str, action: &str, value: &Value) -> Result {
        let surface = host.surface(view);
        if surface == Some(Surface::Preview) || action == "tab" && surface != Some(Surface::Panel) {
            return Ok(());
        }
        if action == "more" {
            // A delayed History click in a rebound/Changes view owns no read
            // and must not clear a separate worktree error.
            if surface == Some(Surface::Panel)
                && self.panels.get(view).is_some_and(|panel| panel.history)
            {
                self.branch_page_error = None;
                self.log.pending = true;
            }
            return Ok(());
        }
        // Navigation and presentation do not resolve a worktree failure.
        // Admitted mutations replace their own notice in submit/finish.
        if matches!(action, "amend" | "more" | "refresh") {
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
            "tab" => self.select_panel_tab(view, value.as_u64()),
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
                self.write_paths(host, action, &paths());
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
                host.open_document(&Document::diff_argument(path), true, true);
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
                let argument = Document::CHANGES_ARGUMENT;
                if host.surface(view) == Some(Surface::Document)
                    && host.argument(view) == Some(argument)
                {
                    self.error = None;
                    self.invalidate_status_read(host);
                }
                self.diffs.clear();
                for page in self.change_pages.values_mut() {
                    page.refresh();
                }
                host.open_document(argument, true, true);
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
                host.open_document(Document::GRAPH_ARGUMENT, false, true);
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
            "graph_more" => {
                self.graph_page_error = None;
                self.graph.request(host, &mut self.graph_page_error);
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
                self.graph_query.toggle_case();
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
    head.opt_str("hash")
        .filter(|oid| !short.is_empty() && history_data::oid_matches(oid, short))
}

fn refs_identity(changes: &Value) -> (&Value, &Value, &Value) {
    (
        changes.at("branch"),
        changes.at("head").at("short"),
        changes.at("refs_revision"),
    )
}

impl Git {
    fn edit_panel(&mut self, view: &str, edit: impl FnOnce(&mut PanelSelection)) {
        let panel = match self.panels.get_mut(view) {
            Some(panel) => panel,
            None => self.panels.entry(view.to_owned()).or_default(),
        };
        edit(panel);
    }

    fn select_panel_tab(&mut self, view: &str, index: Option<u64>) {
        if index.unwrap_or(0) as usize == 1 {
            self.edit_panel(view, |panel| panel.history = true);
        } else if let Some(panel) = self.panels.get_mut(view) {
            panel.history = false;
            if panel.row.is_none() {
                self.panels.remove(view);
            }
        }
    }

    fn clean_graph_stamp(&self) -> Option<(u64, usize, bool)> {
        if self.commit.is_some()
            || !self.graph_query.is_default()
            || self.graph.pending
            || self.graph_page_error.is_some()
            || self.error.is_some()
        {
            return None;
        }
        self.graph.loaded_stamp()
    }

    fn release_graph(&mut self, view: &str) {
        self.shown_graph_pages.remove(view);
        if self.graph_readers.release(view) {
            // Branch history and immutable commit inspectors have independent
            // owners. Only graph pagination and its derived layout are retired.
            self.invalidate_graph_pages();
            self.graph_deadline = None;
            self.graph_page_error = None;
        }
    }

    fn continue_history(&mut self, host: &Host) {
        if self.graph.pending {
            self.graph.request(host, &mut self.graph_page_error);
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
                Surface::Document => Document::parse(argument.unwrap_or_default()).reads_worktree(),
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

    fn invalidate_graph_pages(&mut self) {
        self.graph.invalidate();
        // A pending "more" click belongs to the discarded graph order, not
        // whichever page zero loads at the next revision.
        self.graph.pending = false;
    }

    fn observe_graph_refs(&mut self, revision: Option<&str>) {
        if self.graph_revision.as_deref() != revision {
            self.invalidate_graph_pages();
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
            if before.len() != after.len() {
                self.change_pages.clear();
            } else {
                let unchanged_prefix = before
                    .iter()
                    .zip(after)
                    .position(|(before, after)| before.str("path") != after.str("path"))
                    .unwrap_or(after.len());
                let same_heading =
                    changes::Heading::read(&self.changes) == changes::Heading::read(&changes);
                self.change_pages.retain(|_, page| {
                    // Earlier paths determine the offsets in the back stack.
                    // A later path is read only if the user navigates to it.
                    if !page.has_unchanged_path_prefix(unchanged_prefix, after.len()) {
                        return false;
                    }
                    page.update_rows(before, after, same_heading);
                    true
                });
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
            self.log.invalidate();
            self.branches = picker;
            // Older full replies cannot use the shared token; retain their
            // existing branch/HEAD invalidation rule.
            if current_refs.2.as_str().is_none() {
                self.invalidate_graph_pages();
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
        self.log = Pages::default();
        self.graph = Pages::default();
        self.shown_graph_pages.clear();
        self.graph_deadline = None;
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

    fn write_paths(&mut self, host: &Host, action: &str, paths: &[&str]) {
        let endpoint = match action {
            "stage" => "/workspace/stage",
            "unstage" => "/workspace/unstage",
            "discard" => "/workspace/discard",
            _ => return,
        };
        if !paths.is_empty() {
            self.write(host, endpoint, json!({"paths": paths}));
        }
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
                self.draft = AmendDraft::Off;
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

    // Only an enabled Amend can own an automatic prefill or wait for HEAD.
    fn amend(&self) -> bool {
        self.draft != AmendDraft::Off
    }

    fn toggle_amend(&mut self, host: &Host) {
        self.preserve_new_draft();
        if self.amend() {
            if matches!(
                std::mem::take(&mut self.draft),
                AmendDraft::LegacyPrefill | AmendDraft::Ready
            ) {
                self.message = Rc::default();
            }
        } else if !self.message.trim().is_empty() {
            self.draft = AmendDraft::Authored;
        } else if amend_oid(&self.changes).is_some() {
            self.draft = AmendDraft::Loading;
            self.continue_amend(host);
        } else if self.changes.at("head").get("hash").is_some() {
            self.draft = AmendDraft::Unavailable;
        } else {
            // Legacy status has no exact snapshot identity; keep its old
            // synchronous/cached path, never apply a late short-hash result.
            let short = self.changes.at("head").str("short").to_owned();
            self.message = self
                .commit_details(host, &short)
                .map(|commit| amend_text(commit.fields.str("summary"), commit.fields.str("body")))
                .unwrap_or_else(|_| self.changes.at("head").str("summary").into());
            self.draft = AmendDraft::LegacyPrefill;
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
            Ok(amend_text(subject, body))
        });
        match result {
            Ok(message) => {
                self.message = message;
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
            if self.amend() {
                self.draft = AmendDraft::Authored;
            }
        }
    }

    fn commit(&mut self, host: &Host, typed: Option<&str>) {
        if let Some(typed) = typed {
            self.edit_message(typed);
        }
        let entries = self.changes.list("entries");
        let (message, all_tracked) = match model::commit_request(
            || model::Counts::scan(entries),
            self.draft,
            &self.message,
            |counts| counts.suggestion(entries).map(std::borrow::Cow::Owned),
        ) {
            Ok(request) => request,
            Err(reason) => {
                self.error = Some(reason.to_owned());
                return;
            }
        };
        let body = json!({"message": message, "amend": self.amend(),
                          "signoff": self.signoff, "no_verify": self.no_verify,
                          "all_tracked": all_tracked});
        self.submit(
            host,
            "/workspace/commit",
            body,
            HOOKS,
            Mutation::Commit { clear_draft: true },
        );
    }

    fn release_status_reader(&mut self, view: &str) {
        if self.status_readers.release(view) {
            self.release_status_rows();
        }
    }

    fn release_status_rows(&mut self) {
        if self.changes.get("entries").is_none() {
            return;
        }
        // Preserve badge count and headers (including HEAD for drafts). The
        // summary also requires a new full read when a worktree view mounts.
        self.badge_summary
            .get_or_insert_with(|| BadgeSummary::from_changes(&self.changes));
        if let Some(fields) = Arc::get_mut(&mut self.changes).and_then(Value::as_object_mut) {
            fields.swap_remove("entries");
        } else {
            // The SDK may temporarily share the response. Don't clone the
            // large entry list merely to remove it from this owner.
            let headers = self.changes.as_object().unwrap().iter()
                .filter(|(key, _)| *key != "entries")
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
            self.changes = Arc::new(Value::Object(headers));
        }
    }

    fn release_branch_reader(&mut self, view: &str) {
        self.shown_branches.remove(view);
        if self.branch_readers.release(view) {
            self.branches = None;
        }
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
            };
            let truncated = reply.bool("truncated");
            accept_branch_snapshot(
                &mut self.branches,
                &mut self.shown_branches,
                &reply,
                current,
                truncated,
                Instant::now() + POLL,
            );
        }
        Ok(self.branches.as_ref().expect("branch catalogue was loaded"))
    }
}

fn accept_branch_snapshot(
    branches: &mut Option<BranchSnapshot>,
    shown: &mut HashSet<String>,
    reply: &Value,
    current: Option<&str>,
    truncated: bool,
    refresh_at: Instant,
) {
    if let Some(snapshot) = branches.as_mut() {
        let new_len = branch_names(reply).len();
        let old_len = snapshot.names.len();
        let prefix = branch_names(reply)
            .zip(&snapshot.names)
            .take_while(|(new, old)| *new == old.as_str())
            .count();
        let names_changed = prefix != old_len || prefix != new_len;
        // A small edit to a wide ordered inventory need not reallocate its
        // unchanged prefix and suffix, even when their positions shift.
        if names_changed {
            let suffix = branch_names(reply)
                .rev()
                .zip(snapshot.names.iter().rev())
                .take(old_len.min(new_len) - prefix)
                .take_while(|(new, old)| *new == old.as_str())
                .count();
            snapshot.names.splice(
                prefix..old_len - suffix,
                branch_names(reply)
                    .skip(prefix)
                    .take(new_len - prefix - suffix)
                    .map(str::to_owned),
            );
            let capacity = snapshot.names.capacity();
            if capacity >= 128 && new_len <= capacity / 4 {
                snapshot.names.shrink_to_fit();
            }
        }
        let selection_changed = snapshot.current.as_deref() != current;
        if names_changed || selection_changed || snapshot.truncated != truncated {
            shown.clear();
        }
        if selection_changed {
            snapshot.current = current.map(str::to_owned);
        }
        snapshot.truncated = truncated;
        snapshot.refresh_at = refresh_at;
    } else {
        shown.clear();
        *branches = Some(BranchSnapshot {
            current: current.map(str::to_owned),
            names: branch_names(reply).map(str::to_owned).collect(),
            truncated,
            refresh_at,
        });
    }
}


#[cfg(test)]
mod inventory_refresh_tests {
    use super::*;

    #[test]
    fn inventory_insert_and_remove_preserve_stable_names() {
        let mut git = Git::default();
        let now = Instant::now();
        let mut names: Vec<_> = (0..4096)
            .map(|index| format!("feature/{index:04}/{}", "long-component/".repeat(8)))
            .collect();
        let update = |git: &mut Git, names: &[String], truncated: bool| {
            let reply = json!({"branches": names.iter().map(|name| json!({"name": name})).collect::<Vec<_>>()});
            accept_branch_snapshot(
                &mut git.branches, &mut git.shown_branches, &reply, Some("main"), truncated, now,
            );
            let snapshot = git.branches.as_ref().unwrap();
            assert_eq!(snapshot.names, names);
            assert_eq!(snapshot.truncated, truncated);
            snapshot.names.iter().map(|name| name.as_ptr()).collect::<Vec<_>>()
        };
        let initial = update(&mut git, &names, false);
        git.shown_branches.insert("picker".into());
        names.insert(2048, "feature/2047/new".into());
        let inserted = update(&mut git, &names, true);
        assert!(git.shown_branches.is_empty());
        let survivor = inserted[..2048].iter().chain(&inserted[2049..]);
        assert_eq!(initial.iter().zip(survivor).filter(|(a, b)| a == b).count(), 4096);

        git.shown_branches.insert("picker".into());
        names.remove(2048);
        assert_eq!(update(&mut git, &names, false), initial);
        assert!(git.shown_branches.is_empty());

        names.truncate(4);
        assert_eq!(update(&mut git, &names, false), initial[..4]);
        assert!(git.branches.as_ref().unwrap().names.capacity() < 128);
    }

    #[test]
    fn metadata_refresh_invalidates_picker_but_keeps_branch_buffer() {
        let names = |reversed| {
            json!({"branches": (0..4096).map(|index| {
                let index = if reversed { 4095 - index } else { index };
                json!({"name":format!("feature/{index}/{}", "long-component/".repeat(8))})
            }).collect::<Vec<_>>()})
        };
        let mut git = Git::default();
        let refresh = |git: &mut Git, reply: &Value, current, truncated, time| {
            accept_branch_snapshot(
                &mut git.branches, &mut git.shown_branches, reply, current, truncated, time,
            );
        };
        let initial = names(false);
        let time = Instant::now();
        refresh(&mut git, &initial, Some("old"), false, time);
        git.shown_branches.insert("picker".into());
        let pointers = |git: &Git| {
            git.branches.as_ref().unwrap().names.iter()
                .map(|name| name.as_ptr()).collect::<Vec<_>>()
        };
        let old = pointers(&git);

        let time = time + POLL;
        refresh(&mut git, &initial, Some("new"), true, time);
        let snapshot = git.branches.as_ref().unwrap();
        assert_eq!(snapshot.current.as_deref(), Some("new"));
        assert!(snapshot.truncated);
        assert_eq!(snapshot.refresh_at, time);
        assert!(!git.shown_branches.contains("picker"));
        let reused = pointers(&git).into_iter().zip(old).filter(|(a, b)| a == b).count();
        assert_eq!(reused, 4096, "reused branch name allocations");
        git.shown_branches.insert("picker".into());
        refresh(&mut git, &initial, Some("new"), true, time);
        assert!(git.shown_branches.contains("picker"), "identical inventory remains mounted");
        refresh(&mut git, &names(true), Some("new"), true, time);
        assert!(git.shown_branches.is_empty());
        assert!(git.branches.as_ref().unwrap().names[0].starts_with("feature/4095/"));

    }
}

fn main() {
    run(Git::default());
}
