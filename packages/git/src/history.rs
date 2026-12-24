// Адаптировано из Zed: crates/git_ui/src/git_panel.rs (render_commit_history)
//! Commit history: pages of `/workspace/log` drawn as `lanes` in the graph
//! and as two-line `list` rows in the panel, and commits read once.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use proteus_extension::ui::{Node, lane_row, lane_segment, lanes, list, list_row, note};
use proteus_extension::{Host, Result, Value, ValueExt, json};

use crate::Git;
use crate::cache::CommitView;
use crate::graph::{Row, Segment};
use crate::history_data::{Log, LogEntry, RefKind, oid_matches};
use crate::model::Document;

pub const PAGE: usize = 100;

pub fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs_f64())
        .unwrap_or(0.)
}

/// Short age like Zed's history: «5 мин», «2 ч», «3 дн».
pub fn ago(seconds: f64, now: f64) -> String {
    let delta = ((now - seconds) as i64).max(0);
    for (size, unit) in [
        (86400 * 365, "г"),
        (86400 * 30, "мес"),
        (86400 * 7, "нед"),
        (86400, "дн"),
        (3600, "ч"),
        (60, "мин"),
    ] {
        if delta >= size {
            return format!("{} {unit}", delta / size);
        }
    }
    "только что".to_owned()
}

fn tone(kind: RefKind) -> &'static str {
    match kind {
        RefKind::Head | RefKind::Branch => "accent",
        RefKind::Tag => "warning",
        RefKind::Other => "muted",
    }
}

fn segments(segments: &[Segment]) -> Vec<Value> {
    segments
        .iter()
        .map(|segment| lane_segment(segment.from.into(), segment.to.into(), segment.color.into()))
        .collect()
}

/// Project commits newest first into the graph document's lanes widget.
pub(super) fn graph_widget(log: &mut Log, selected: Option<&str>) -> Value {
    let (entries, layout) = log.graph_rows();
    graph_with_layout(entries, &layout, selected)
}

fn graph_with_layout(entries: &[LogEntry], layout: &[Row], selected: Option<&str>) -> Value {
    let rows = entries
        .iter()
        .zip(layout)
        .map(|(entry, lane)| {
            let hash = entry.hash();
            let refs: Vec<Value> = entry
                .refs
                .iter()
                .map(|chip| json!({"label": chip.name.as_ref(), "tone": tone(chip.kind)}))
                .collect();
            let time = crate::history_data::commit_time(entry.time);
            let menu = commit_menu(hash);
            lane_row(hash, entry.summary(), lane.lane.into(), lane.color.into())
                .with("up", segments(lane.up()))
                .with("down", segments(lane.down()))
                .with("refs", refs)
                .with(
                    "cells",
                    Value::Array(vec![
                        "".into(),
                        entry.summary().into(),
                        time.into(),
                        entry.author.as_ref().into(),
                        entry.short().into(),
                    ]),
                )
                .maybe("github_user_id", entry.github_user_id.map(|id| id.get()))
                .with("selected", Some(hash) == selected)
                .with("menu", menu)
        })
        .collect();
    let columns = [
        ("Graph", "graph", 30.),
        ("Description", "text", 37.),
        ("Date", "text", 13.),
        ("Author", "person", 11.),
        ("Commit", "mono", 9.),
    ]
    .into_iter()
    .map(|(label, kind, weight)| json!({"label":label,"kind":kind,"weight":weight}))
    .collect();
    lanes("graph", columns, rows, "graph_log")
}

fn commit_menu(hash: &str) -> Vec<Value> {
    // All three actions have the same fixed shape. Collect the four fields
    // together so each retained menu item owns one right-sized map.
    let action = |label: &str, name: &str, icon: &str| {
        Value::Object(serde_json::Map::from_iter([
            ("label".into(), label.into()),
            ("action".into(), name.into()),
            ("value".into(), hash.into()),
            ("icon".into(), icon.into()),
        ]))
    };
    vec![
        action("View Commit", "open_commit", "git-commit-horizontal"),
        action("Keep Commit", "keep_commit", "pin"),
        action("Копировать хеш", "copy", "copy"),
    ]
}

/// Rows show only properties of the displayed commit, not branch-level counts.
fn panel_rows(entries: &[LogEntry], now: f64) -> Vec<Value> {
    entries
        .iter()
        .map(|entry| {
            let (hash, short) = (entry.hash(), entry.short());
            let tags: Vec<&str> = entry
                .refs
                .iter()
                .filter(|chip| chip.kind == RefKind::Tag)
                .map(|chip| chip.name.as_ref())
                .collect();
            let time = entry.time.map(|time| ago(time, now)).unwrap_or_default();
            list_row(hash, entry.summary())
                .with("chips", tags)
                .with("avatar", true)
                .maybe("github_user_id", entry.github_user_id.map(|id| id.get()))
                .with(
                    "meta",
                    Value::Array(vec![
                        entry.author.as_ref().into(),
                        time.into(),
                        short.into(),
                    ]),
                )
                .with("hint", "View Commit")
                .with("hint_detail", short)
                .with("menu", commit_menu(hash))
        })
        .collect()
}

pub fn panel_contents(entries: &[LogEntry], changes: &Value, now: f64) -> Vec<Value> {
    let mut children = Vec::new();
    // An aggregate ahead count cannot identify the first N log rows after a merge.
    if let Some(upstream) = changes.opt_str("upstream").filter(|name| !name.is_empty())
        && let Some(ahead) = changes.at("ahead").as_u64().filter(|count| *count > 0)
    {
        children.push(note(format!("Коммитов впереди {upstream}: {ahead}.")));
    }
    children.push(list("log", panel_rows(entries, now), "log"));
    children
}

/// Branch and graph own their offsets and pending requests independently.
#[derive(Default)]
pub(super) struct Pages<const ALL: bool> {
    pub(super) loaded: Option<Log>,
    pub(super) pending: bool,
    cache_generation: u64,
}

impl<const ALL: bool> Pages<ALL> {
    pub(super) fn loaded_stamp(&self) -> Option<(u64, usize, bool)> {
        // Existing rows are immutable; only replacement advances the
        // generation and only an append grows the retained rows.
        let log = self.loaded.as_ref()?;
        (!log.entries.is_empty()).then_some((
            self.cache_generation,
            log.entries.len(),
            log.more,
        ))
    }

    pub(super) fn invalidate(&mut self) {
        self.loaded = None;
        // An offset is scoped to the loaded ordering. Don't revive a cached
        // page zero (or its tail) during the SDK's short reuse window.
        self.cache_generation = self.cache_generation.wrapping_add(1);
    }

    fn fetch_log(host: &Host, skip: usize, cache_generation: u64) -> Result<Log> {
        let (limit, skip) = (PAGE.to_string(), skip.to_string());
        let scope = if ALL { "true" } else { "false" };
        let generation = (cache_generation != 0).then(|| cache_generation.to_string());
        let page = host.deferred_shared_api_for_revision(
            "/workspace/log",
            &[("limit", &limit), ("skip", &skip), ("all", scope)],
            generation.as_deref(),
        )?;
        Ok(Log::decode_page(&page, ALL))
    }

    pub(super) fn load(&mut self, host: &Host) -> Result<&mut Log> {
        Ok(match &mut self.loaded {
            Some(log) => log,
            slot => slot.insert(Self::fetch_log(host, 0, self.cache_generation)?),
        })
    }

    pub(super) fn more(&mut self, host: &Host) -> Result {
        let generation = self.cache_generation;
        let log = self.load(host)?;
        // A second click may arrive after the last page removed the button.
        // An exhausted graph has no next offset, just like branch history.
        if !log.more || (!ALL && !log.can_page_branch()) {
            return Ok(());
        }
        let page = Self::fetch_log(host, log.entries.len(), generation)?;
        if !log.append_compatible_page::<ALL>(page) {
            // A different HEAD owns a different offset space. Fence both
            // the loaded rows and the SDK's cached page zero.
            self.invalidate();
        }
        Ok(())
    }

    pub(super) fn request(&mut self, host: &Host, notice: &mut Option<String>) {
        self.pending = match self.more(host) {
            Ok(()) => false,
            Err(error) if error.is::<proteus_extension::HttpPending>() => true,
            Err(error) => {
                *notice = Some(error.to_string());
                false
            }
        };
    }
}

fn inspector_record<'a>(reply: &'a Value, hash: &str) -> Result<(CommitView, &'a Value)> {
    if let Some(summary) = reply.get("commit_summary") {
        if !oid_matches(summary.str("hash"), hash)
            || summary.get("patch").is_some()
            || summary.get("truncated").is_some()
        {
            proteus_extension::bail!("invalid Git commit inspector response");
        }
        return Ok((CommitView::Inspector, summary));
    }
    if reply.opt_str("patch").is_none() {
        proteus_extension::bail!("missing Git commit patch");
    }
    // Older Core may ignore the inspector header. Its full record still
    // cannot seed the cache for a different requested full object ID.
    if matches!(hash.len(), 40 | 64) && !reply.str("hash").eq_ignore_ascii_case(hash) {
        proteus_extension::bail!("invalid Git commit identity");
    }
    Ok((CommitView::Full, reply))
}

impl Git {
    /// HEAD has a parent: «Отменить коммит» has a commit to return to.
    pub fn head_has_parent(&mut self, host: &Host, short: &str) -> bool {
        if let Some((known, parent)) = &self.head_parent
            && known == short
        {
            return *parent;
        }
        let parent = match self.log.loaded.as_ref().and_then(|log| log.entries.first()) {
            Some(entry) if entry.short() == short => entry.parents.has_any(),
            _ => {
                let reply = host
                    .deferred_shared_api(
                        "/workspace/log",
                        &[("limit", "1"), ("skip", "0"), ("all", "false")],
                    )
                    .ok();
                let Some(first) = reply.as_ref().and_then(|log| log.list("entries").first()) else {
                    return false;
                };
                // Status and log are separate reads. A checkout in between
                // must not cache the new HEAD's parents under the old label.
                if first.opt_str("short") != Some(short) {
                    return false;
                }
                !first.list("parents").is_empty()
            }
        };
        self.head_parent = Some((short.to_owned(), parent));
        parent
    }

    /// A full legacy reply also satisfies the graph; an inspector reply never
    /// satisfies the document, even when the eventual patch really is empty.
    pub(crate) fn commit_inspector_data(
        &mut self,
        host: &Host,
        hash: &str,
    ) -> Result<Arc<crate::cache::HistorySnapshot>> {
        if let Some((_, commit)) = self.history_cache.projected_commit(hash) {
            return Ok(commit);
        }
        let mut reply = host.deferred_take_commit_inspector(hash, |reply, bytes| {
            let Ok((_, record)) = inspector_record(reply, hash) else {
                return false;
            };
            self.history_cache.can_own_inspector_reply(
                bytes,
                [hash, record.str("hash"), record.str("short")],
            )
        })?;
        let (view, _) = inspector_record(&reply, hash)?;
        let value = match view {
            CommitView::Inspector => reply["commit_summary"].take(),
            CommitView::Full => reply,
        };
        Ok(self.history_cache.insert_projected(hash, value, view))
    }

    pub(crate) fn commit_details(
        &mut self,
        host: &Host,
        hash: &str,
    ) -> Result<Arc<crate::cache::HistorySnapshot>> {
        let cached = self.history_cache.projected_commit(hash);
        if let Some((CommitView::Full, commit)) = &cached {
            return Ok(Arc::clone(commit));
        }
        // Promote a summary by the complete OID inside this session's cache,
        // never by a possibly reused short UI label.
        let oid = cached.as_ref().map_or(hash, |(_, c)| c.fields.str("hash"));
        let commit = host.deferred_shared_api("/workspace/commit", &[("hash", oid)])?;
        if cached.is_some()
            && (commit.opt_str("hash") != Some(oid) || commit.opt_str("patch").is_none())
        {
            proteus_extension::bail!("Git commit changed while opening the diff");
        }
        Ok(self.history_cache.insert_commit(hash, commit))
    }

    pub(crate) fn commit_diff(
        &mut self,
        host: &Host,
        hash: &str,
        path: &str,
    ) -> Result<Arc<crate::cache::HistorySnapshot>> {
        if let Some(diff) = self.history_cache.diff(hash, path) {
            return Ok(diff);
        }
        let diff =
            host.deferred_shared_api("/workspace/commit/diff", &[("hash", hash), ("path", path)])?;
        Ok(self.history_cache.insert_diff(hash, path, diff))
    }

    pub fn commit_argument(&self, hash: &str) -> String {
        Document::commit_argument(self.short_of(hash))
    }

    pub fn short_of<'a>(&'a self, hash: &'a str) -> &'a str {
        let logs = [self.log.loaded.as_ref(), self.graph.loaded.as_ref()];
        logs.into_iter()
            .flatten()
            .flat_map(|log| &log.entries)
            .find(|entry| entry.hash() == hash)
            .map(LogEntry::short)
            .unwrap_or_else(|| crate::history_data::short_prefix(hash))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(entries: &[LogEntry], selected: Option<&str>) -> Vec<Value> {
        let mut root = graph_with_layout(entries, &crate::history_data::layout(entries), selected);
        assert_eq!((root.str("id"), root.str("action")), ("graph", "graph_log"));
        let Value::Array(rows) = root["rows"].take() else {
            panic!("graph widget must own its projected rows");
        };
        rows
    }

    #[test]
    fn graph_redraw_reuses_topology_until_entries_change() {
        let commit = |i: usize| {
            json!({
                "hash":format!("node{i}"), "summary":format!("change {i}"),
                "parents": [format!("node{}", i + 1)]
            })
        };
        let mut git = Git::default();
        let mut log = Log::from_page(json!({"entries":(0..256).map(commit).collect::<Vec<_>>()}));
        let host = Host::default();
        git.graph.loaded = Some(log);
        crate::graph::LAYOUT_BUILDS.set(0);
        let a = git.graph_document(&host).unwrap();
        git.graph_query.set("change");
        let b = git.graph_document(&host).unwrap();
        assert_ne!(a, b, "the search control still updates");
        let c = git.graph_document(&host).unwrap();
        assert_eq!(b, c, "an unchanged graph renders the same widget tree");
        log = git.graph.loaded.take().unwrap();
        log.entries
            .extend(Log::from_page(json!({"entries":[]})).entries);
        git.graph.loaded = Some(log);
        assert_eq!(c, git.graph_document(&host).unwrap());
        let builds = crate::graph::LAYOUT_BUILDS.get();
        log = git.graph.loaded.take().unwrap();
        log.entries
            .extend(Log::from_page(json!({"entries":[commit(256)]})).entries);
        git.graph.loaded = Some(log);
        assert_ne!(
            c,
            git.graph_document(&host).unwrap(),
            "new page changes the graph"
        );
        eprintln!(
            "topology builds: {builds} before append, {} total",
            crate::graph::LAYOUT_BUILDS.get()
        );
        assert_eq!(builds, 1);
        assert_eq!(crate::graph::LAYOUT_BUILDS.get(), 2);
    }

    #[test]
    fn commit_argument_keeps_cached_short_and_seven_character_fallback() {
        let mut git = Git::default();
        git.log.loaded = Some(Log::from_page(json!({
            "entries": [{"hash": "abcdef012345", "short": "AbCd"}],
        })));
        git.graph.loaded = Some(Log::from_page(json!({
            "entries": [{"hash": "abcdef012345", "short": "ffff"}],
        })));
        assert_eq!(git.commit_argument("abcdef012345"), "Коммит AbCd");
        assert_eq!(git.commit_argument("0123456789"), "Коммит 0123456");
    }

    #[test]
    fn ago_names_the_largest_unit() {
        assert_eq!(ago(1000., 1030.), "только что");
        assert_eq!(ago(0., 7200.), "2 ч");
        assert_eq!(ago(0., 86400. * 3.), "3 дн");
        assert_eq!(ago(0., 86400. * 400.), "1 г");
        assert_eq!(ago(100., 50.), "только что");
    }

    #[test]
    fn avatars_in_history_and_graph_expose_only_public_numbers() {
        for (email, expected) in [
            ("583231+octocat@users.noreply.github.com", Some(583231)),
            ("123+test-bot[bot]@USERS.NOREPLY.GITHUB.COM", Some(123)),
            ("octocat@users.noreply.github.com", None),
            ("583231+octocat@example.invalid", None),
            ("583231+octocat@users.noreply.github.com.evil", None),
            ("0+name@users.noreply.github.com", None),
            ("2+@users.noreply.github.com", None),
            ("22+octo/name@users.noreply.github.com", None),
            ("+42+name@users.noreply.github.com", None),
            ("+@users.noreply.github.com", None),
            ("18446744073709551616+name@users.noreply.github.com", None),
        ] {
            let page = json!({"entries": [{
                "hash":"a", "author":"Author", "email":email, "summary":"text"
            }]});
            let branch = Log::decode_page(&page, false);
            let graph = Log::decode_page(&page, true);
            assert!(branch.entries[0].email.is_empty());
            for row in [panel_rows(&branch.entries, 0.), rows(&graph.entries, None)] {
                assert_eq!(row[0]["github_user_id"].as_u64(), expected);
                assert!(!row[0].to_string().contains(email));
            }
        }
    }

    #[test]
    fn rows_carry_lanes_refs_and_menus() {
        let entries = [
            json!({"hash": "b", "short": "b", "parents": ["a"], "summary": "", "author": "X", "time": 0,
                   "refs": [{"name": "HEAD", "kind": "head"}, {"name": "origin/main", "kind": "remote"}]}),
            json!({"hash": "a", "short": "a", "parents": [], "summary": "Init", "author": "Y", "time": 0}),
        ].map(LogEntry::from);
        let rows = rows(&entries, Some("a"));
        assert_eq!(rows[0].str("label"), "(без описания)");
        assert_eq!(rows[0]["refs"][1]["tone"], "muted");
        assert_eq!(rows[0]["down"], json!([{"from": 0, "to": 0, "color": 0}]));
        assert_eq!(rows[1]["up"], rows[0]["down"]);
        assert!(rows[1].bool("selected"));
        assert_eq!(rows[1]["cells"][3], "Y");
        let open = proteus_extension::ui::item("View Commit", "open_commit")
            .with("value", "a")
            .with("icon", "git-commit-horizontal");
        assert_eq!(rows[1]["menu"][0], open);
        assert_eq!(rows[0]["menu"][1]["value"], "b");
        assert_eq!(rows[0]["menu"][2]["action"], "copy");
    }

    #[test]
    fn graph_dates_do_not_invent_a_timestamp_for_missing_metadata() {
        let entries = [
            json!({"hash":"missing"}),
            json!({"hash":"invalid","time":"unknown"}),
            json!({"hash":"epoch","time":0}),
            json!({"hash":"valid","time":1_700_000_000}),
        ]
        .map(LogEntry::from);
        let rows = rows(&entries, None);
        assert_eq!(rows[0]["cells"][2], "—");
        assert_eq!(rows[1]["cells"][2], "—");
        assert_eq!(rows[2]["cells"][2], proteus_extension::local_time(0.));
        assert_eq!(
            rows[3]["cells"][2],
            proteus_extension::local_time(1_700_000_000.)
        );
    }

    #[test]
    fn panel_rows_follow_zed_history() {
        let tag = |name: &str| json!({"name": name, "kind": "tag"});
        let entries = [
            json!({"hash": "b", "short": "bbbbbbb", "parents": ["a"], "summary": "Fix", "author": "X", "time": 0,
                   "refs": [{"name": "main", "kind": "branch"}, tag("v1"), tag("v2"), tag("v3"), tag("v4")]}),
            json!({"hash": "a", "short": "aaaaaaa", "parents": [], "summary": "Init", "author": "Y", "time": 0}),
        ].map(LogEntry::from);
        let rows = panel_rows(&entries, 7200.);
        assert_eq!(rows[0]["chips"], json!(["v1", "v2", "v3", "v4"]));
        assert!(rows[0].get("mark").is_none());
        assert_eq!(rows[0]["meta"], json!(["X", "2 ч", "bbbbbbb"]));
        assert_eq!(rows[0].str("hint_detail"), "bbbbbbb");
        assert!(rows[1].get("mark").is_none());
        assert_eq!(rows[1].str("hint_detail"), "aaaaaaa");
    }

    #[test]
    fn normal_log_order_does_not_identify_commits_ahead_of_upstream() {
        // M merges P (tracking tip) and L (local). Both P and L descend from B.
        // Newest-first HEAD order can be M, P, L, B. Commits ahead are M and L,
        // not M and P.
        let entries = [
            json!({"hash":"M", "short":"M", "parents":["L","P"], "time":400}),
            json!({"hash":"P", "short":"P", "parents":["B"], "time":300,
                   "refs":[{"name":"origin/main", "kind":"remote"}]}),
            json!({"hash":"L", "short":"L", "parents":["B"], "time":200}),
            json!({"hash":"B", "short":"B", "parents":[], "time":100}),
        ]
        .map(LogEntry::from);
        let changes = json!({"upstream":"origin/main", "ahead":2});
        let body = panel_contents(&entries, &changes, 700.);
        assert_eq!(body[0]["text"], "Коммитов впереди origin/main: 2.");
        let rows = body[1]["rows"].as_array().unwrap();
        assert_eq!(
            rows.iter().map(|r| r.str("id")).collect::<Vec<_>>(),
            ["M", "P", "L", "B"]
        );
        assert!(rows.iter().all(|row| row.get("mark").is_none()));
        assert_eq!(rows[1]["hint_detail"], "P");
    }

    #[test]
    fn page_releases_the_snapshot_and_keeps_malformed_rows_and_nested_order() {
        let raw = json!({"has_more":true,"entries":[
            {"hash":"1234567890-λ","short":"1234567","author":"A","email":"a@example.invalid",
             "summary":"Fix λ","time":2.5,"parents":[null,"base",false],
             "refs":[{"name":"v2","kind":"tag"},null,{"kind":"tag","name":"v1"}],"unused":"drop"},
            null,
            {"hash":42,"short":false,"author":{},"email":[],"summary":"","parents":{},"refs":false,"time":"12"}
        ]});
        let snapshot = Arc::new(raw.clone());
        let shared = Log::decode_page(&snapshot, true);
        assert_eq!(Arc::strong_count(&snapshot), 1);
        assert_eq!(*snapshot, raw);
        let weak = Arc::downgrade(&snapshot);
        drop(snapshot);
        assert!(weak.upgrade().is_none());
        let page = Log::decode_page(&raw, true);
        assert_eq!(rows(&shared.entries, None), rows(&page.entries, None));
        assert!(shared.more && page.more);
        assert_eq!(page.entries.len(), 3);
        let first = &page.entries[0];
        assert_eq!(first.hash(), "1234567890-λ");
        assert_eq!(first.refs[0].name.as_ref(), "v2");
        assert!(first.parents.has_any());
        assert!(first.parents.ids().eq(["base"]));
        assert_eq!(first.time, Some(2.5));
        for entry in &page.entries[1..] {
            assert_eq!(
                (entry.hash(), entry.short(), &*entry.author, &*entry.email),
                ("", "", "", "")
            );
            assert_eq!(entry.summary(), "(без описания)");
            assert!(!entry.parents.has_any() && entry.refs.is_empty() && entry.time.is_none());
        }
        let invalid = LogEntry::from(json!({"parents":[false,{"unread":[1,2,3]}]}));
        assert!(invalid.parents.has_any() && invalid.parents.ids().next().is_none());
        let merge = LogEntry::from(json!({"parents":["a",null,"","a","b"]}));
        assert!(merge.parents.has_any() && merge.parents.ids().eq(["a", "", "a", "b"]));
        let mut git = Git::default();
        git.log.loaded = Some(Log::from_page(
            json!({"entries":[{"short":"broken", "parents":[false]}]}),
        ));
        assert!(git.head_has_parent(&Host::default(), "broken"));
        let graph = rows(&page.entries, None);
        assert_eq!(
            graph[0]["refs"],
            json!([
                {"label":"v2","tone":"warning"},{"label":"","tone":"muted"},{"label":"v1","tone":"warning"}
            ])
        );
        let panel = panel_rows(&page.entries, 7200.);
        assert_eq!(panel[0]["chips"], json!(["v2", "v1"]));
        assert_eq!(panel[1]["meta"][1], "");
        assert!(
            Log::from_page(json!({"entries":{},"has_more":17}))
                .entries
                .is_empty()
        );
    }
}
