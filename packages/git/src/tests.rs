//! Behaviour of the git panel against a loopback API.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use proteus_extension::{Extension, Host, Server, Value, ValueExt, json};

use crate::Git;
use crate::history_data::Log;

fn changes() -> Value {
    json!({"repository": true, "refs_revision": "refs-1", "branch": "main", "head": {"short": "abc1234", "summary": "Last"}, "upstream": null,
           "ahead": 0, "behind": 0, "truncated": false, "entries": [
        {"path": "src/a.rs", "original": null, "status": "modified", "staged": "modified", "unstaged": "modified", "added": 3, "deleted": 1},
        {"path": "b.py", "original": null, "status": "deleted", "staged": null, "unstaged": "deleted"},
        {"path": "new.md", "original": null, "status": "untracked", "staged": null, "unstaged": "untracked"},
        {"path": "both.txt", "original": null, "status": "conflict", "staged": "conflict", "unstaged": "conflict"}]})
}

#[test]
fn git_badge_distinguishes_an_incomplete_change_count() {
    for (record, line) in [
        (json!({"count": 0}), "Изменений: 0"),
        (json!({"count": 9, "truncated": false}), "Изменений: 9"),
        (
            json!({"count": 9, "truncated": true}),
            "Изменений: не менее 9 (список обрезан)",
        ),
        (
            json!({"count": 0, "truncated": true}),
            "Число изменений неизвестно: список обрезан",
        ),
        (
            json!({"entries": [{"path": "a"}, {"path": "b"}], "truncated": true}),
            "Изменений: не менее 2 (список обрезан)",
        ),
    ] {
        assert_eq!(
            super::BadgeSummary::from_changes(&record).lines(),
            [line, "Нет данных о ветке"]
        );
    }
}

#[test]
fn truncated_branch_inventory_does_not_claim_it_is_empty() {
    for (truncated, names, expected) in [
        (false, vec![], Some("Веток нет")),
        (false, vec!["main".to_owned()], None),
        (true, vec![], Some("Список веток неполный.")),
        (
            true,
            vec!["main".to_owned()],
            Some("Список веток неполный."),
        ),
    ] {
        let snapshot = super::BranchSnapshot {
            current: None,
            names,
            truncated,
            refresh_at: std::time::Instant::now(),
        };
        assert_eq!(snapshot.inventory_note("Веток нет"), expected);
    }
}

fn reply(path: &str) -> Value {
    match path {
        "/workspace/branches" => {
            json!({"current":"main","branches": [{"name": "main"}, {"name": "topic"}]})
        }
        "/workspace/log" => {
            json!({"head": "abc1234000000000000000000000000000000000", "has_more": true, "entries": [
            {"hash": "abc1234", "short": "abc1234", "parents": ["0000000"], "summary": "Last", "author": "A",
             "email": "a@x", "time": 0, "refs": [{"name": "main", "kind": "branch"}]}]})
        }
        "/workspace/commit" => {
            json!({"commit": {"short": "x", "summary": "y"}, "changes": changes(),
                   "hash": "abc1234000000000000000000000000000000000", "short": "abc1234", "summary": "Last", "body": "Body", "parents": ["0000000"]})
        }
        "/workspace/delete" => json!({"ok": true}),
        _ => changes(),
    }
}

#[derive(Default)]
struct Replies(HashMap<String, Arc<String>>);

impl Replies {
    fn insert(&mut self, path: String, response: Value) {
        // Overrides can be large and repeats must return the same wire bytes.
        self.0.insert(path, Arc::new(response.to_string()));
    }

    fn body(&self, path: &str) -> Option<Arc<String>> {
        self.0.get(path).cloned()
    }
}

struct Fake {
    git: Git,
    host: Host,
    calls: Arc<Mutex<Vec<(String, Value)>>>,
    fail: Arc<AtomicBool>,
    responses: Arc<Mutex<Replies>>,
}

impl Fake {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let (calls, fail) = (
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(AtomicBool::new(false)),
        );
        let responses = Arc::new(Mutex::new(Replies::default()));
        let (log, failing, replies) = (calls.clone(), fail.clone(), responses.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let path = line
                    .split(' ')
                    .nth(1)
                    .unwrap_or("")
                    .split('?')
                    .next()
                    .unwrap_or("")
                    .to_owned();
                let mut length = 0;
                loop {
                    let mut header = String::new();
                    reader.read_line(&mut header).unwrap();
                    let Some((key, value)) = header.trim().split_once(':') else {
                        break;
                    };
                    if key.eq_ignore_ascii_case("content-length") {
                        length = value.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                log.lock().unwrap().push((
                    path.clone(),
                    serde_json::from_slice(&body).unwrap_or(Value::Null),
                ));
                if failing.load(Ordering::SeqCst) {
                    write_reply(
                        &mut stream,
                        400,
                        &json!({"error": "nothing is staged to commit"}).to_string(),
                    );
                    continue;
                }
                let cached = replies.lock().unwrap().body(&path);
                if let Some(body) = cached {
                    write_reply(&mut stream, 200, &body);
                } else {
                    write_reply(&mut stream, 200, &reply(&path).to_string());
                }
            }
        });
        let mut host = Host::default();
        host.server = Some(Server {
            origin,
            token: "fixture".to_owned(),
        });
        host.session = Some("/s".to_owned());
        let mut fake = Self {
            git: Git::default(),
            host,
            calls,
            fail,
            responses,
        };
        fake.git.refresh(&fake.host).unwrap();
        fake
    }

    fn act(&mut self, action: &str, value: Value) {
        self.git
            .action(&mut self.host, "panel", action, &value)
            .unwrap();
        if self.git.mutation.is_some() {
            self.finish_mutation();
        }
    }

    fn finish_mutation(&mut self) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            if let Some(success) = self.git.finish_mutation(&self.host) {
                return success;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "Git fixture timed out"
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    fn last(&self) -> (String, Value) {
        self.calls.lock().unwrap().last().cloned().unwrap()
    }
}

fn write_reply(stream: &mut TcpStream, status: u16, body: &str) {
    let _ = write!(
        stream,
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

fn find<'a>(node: &'a Value, kind: &str) -> Option<&'a Value> {
    if node.str("type") == kind {
        return Some(node);
    }
    let tabs = node
        .list("tabs")
        .iter()
        .flat_map(|tab| tab.list("children"));
    node.list("children")
        .iter()
        .chain(tabs)
        .find_map(|child| find(child, kind))
}

fn buttons(node: &Value, out: &mut Vec<Value>) {
    if node.str("type") == "button" {
        out.push(node.clone());
    }
    let tabs = node
        .list("tabs")
        .iter()
        .flat_map(|tab| tab.list("children"));
    for child in node.list("children").iter().chain(tabs) {
        buttons(child, out);
    }
}

fn button<'a>(all: &'a [Value], action: &str) -> &'a Value {
    all.iter()
        .find(|node| node.str("action") == action)
        .unwrap()
}

#[test]
fn closing_last_graph_reader_drops_rows_and_pagination_not_branch_history() {
    let mut fake = Fake::new();
    for view in ["first", "last"] {
        fake.git
            .render(
                &mut fake.host,
                view,
                proteus_extension::Surface::Document,
                Some(super::Document::GRAPH_ARGUMENT),
            )
            .unwrap();
    }
    let Fake { mut git, mut host, .. } = fake;
    let count = 8_192;
    git.graph.loaded = Some(Log::from_page(json!({
        "entries": (0..count).map(|i| json!({"hash":format!("{i:040x}")})).collect::<Vec<_>>()
    })));
    git.graph.pending = true;
    git.log.loaded = Some(Log::from_page(reply("/workspace/log")));
    git.log.pending = true;
    git.closed(&mut host, "first");
    assert_eq!(git.graph.loaded.as_ref().unwrap().entries.len(), count);
    assert!(git.graph.pending);
    git.closed(&mut host, "last");
    assert!(git.graph.loaded.is_none(), "closed graph retained {count} rows");
    assert!(!git.graph.pending);
    assert_eq!(git.log.loaded.as_ref().unwrap().entries.len(), 1);
    assert!(git.log.pending);
}

#[test]
fn completing_one_history_page_preserves_the_other_request() {
    let mut fake = Fake::new();
    fake.git.log.load(&fake.host).unwrap();
    fake.git.graph.load(&fake.host).unwrap();
    // A graph click arrived while the branch page was awaiting its HTTP reply.
    fake.git.log.pending = true;
    fake.act("graph_more", Value::Null);
    assert!(fake.git.log.pending);
    assert_eq!(fake.git.graph.loaded.as_ref().unwrap().entries.len(), 2);
    let reads = log_reads(&fake);
    fake.git.continue_history(&fake.host);
    assert_eq!(
        log_reads(&fake),
        reads,
        "no branch read while History is hidden"
    );
    assert!(fake.git.log.pending);
    assert_eq!(fake.git.log.loaded.as_ref().unwrap().entries.len(), 1);
    fake.git.select_panel_tab("test", Some(1));
    fake.git.panel(&fake.host, "test");
    assert_eq!(fake.git.log.loaded.as_ref().unwrap().entries.len(), 2);
    assert!(!fake.git.log.pending);
    let reads = log_reads(&fake);
    fake.git.panel(&fake.host, "test");
    assert_eq!(log_reads(&fake), reads, "both requests have settled");
}

#[test]
fn graph_pages_do_not_mix_different_heads() {
    let mut fake = Fake::new();
    let page = |head: &str, row: &str, more: bool| json!({"head":head,"has_more":more,"entries":[{"hash":row,"summary":row}]});
    let update = |fake: &Fake, page: Value| {
        fake.responses
            .lock()
            .unwrap()
            .insert("/workspace/log".into(), page);
    };
    let old_head = "a".repeat(40);
    let new_head = "b".repeat(40);
    update(&fake, page(&old_head, "old-top", true));
    fake.git.graph.load(&fake.host).unwrap();
    update(&fake, page(&new_head, "new-older", false));
    fake.act("graph_more", Value::Null);
    assert!(
        fake.git.graph.loaded.is_none(),
        "a next page from another HEAD cannot be joined to the old offset"
    );
    assert!(!fake.git.graph.pending && fake.git.error.is_none());
    update(&fake, page(&new_head, "new-top", true));
    fake.git.graph.load(&fake.host).unwrap();
    update(&fake, page(&new_head, "new-older", false));
    fake.act("graph_more", Value::Null);
    let log = fake.git.graph.loaded.as_ref().unwrap();
    assert_eq!(
        log.entries.iter().map(|row| row.hash()).collect::<Vec<_>>(),
        ["new-top", "new-older"]
    );
    assert!(!log.more);
    assert_eq!(log_reads(&fake), 4);
}

#[test]
fn late_graph_more_does_not_probe_beyond_the_final_page() {
    let mut fake = Fake::new();
    fake.git.graph.load(&fake.host).unwrap();
    let reads = log_reads(&fake);
    fake.responses.lock().unwrap().insert(
        "/workspace/log".into(),
        json!({"has_more":false,"entries":[{"hash":"older","summary":"last"}]}),
    );
    fake.act("graph_more", Value::Null);
    let graph = fake.git.graph.loaded.as_ref().unwrap();
    assert_eq!(graph.entries.len(), 2);
    assert!(!graph.more);
    assert_eq!(log_reads(&fake), reads + 1);

    fake.fail.store(true, Ordering::SeqCst);
    fake.act("graph_more", Value::Null);
    assert_eq!(log_reads(&fake), reads + 1);
    assert!(fake.git.error.is_none());
    assert_eq!(fake.git.graph.loaded.as_ref().unwrap().entries.len(), 2);
}

#[test]
fn pagination_preserves_the_owned_history_on_success_and_error() {
    let mut fake = Fake::new();
    fake.git.log.load(&fake.host).unwrap();
    let summary = fake.git.log.loaded.as_ref().unwrap().entries[0]
        .summary()
        .as_ptr();
    fake.fail.store(true, Ordering::SeqCst);
    assert!(fake.git.log.more(&fake.host).is_err());
    let log = fake.git.log.loaded.as_ref().unwrap();
    assert!(log.more);
    assert_eq!(log.entries.len(), 1);
    assert_eq!(log.entries[0].summary().as_ptr(), summary);

    fake.fail.store(false, Ordering::SeqCst);
    fake.responses.lock().unwrap().insert(
        "/workspace/log".into(),
        json!({"head":"abc1234000000000000000000000000000000000","has_more":false,"entries":[{"hash":"older","summary":"старый"}]}),
    );
    fake.git.log.more(&fake.host).unwrap();
    let log = fake.git.log.loaded.as_ref().unwrap();
    assert!(!log.more);
    assert_eq!(log.entries.len(), 2);
    assert_eq!(log.entries[1].summary(), "старый");
    assert_eq!(log.entries[0].summary().as_ptr(), summary);
    assert!(fake.git.graph.loaded.is_none());
}

#[test]
fn remote_operations_and_explicit_refresh_reload_branches_with_an_unchanged_head() {
    for action in ["fetch", "push", "refresh"] {
        let mut fake = Fake::new();
        let original = &fake.git.branch_snapshot(&fake.host).unwrap().names;
        assert_eq!(original.len(), 2);
        fake.git.log.loaded = Some(Log::default());
        fake.git.graph.loaded = Some(Log::default());
        fake.responses.lock().unwrap().insert(
            "/workspace/branches".into(),
            json!({"branches":[{"name":"main"},{"name":"topic"},{"name":"origin/new"}]}),
        );
        fake.act(action, Value::Null);
        assert!(fake.git.log.loaded.is_none());
        assert!(fake.git.graph.loaded.is_none());
        let next = &fake.git.branch_snapshot(&fake.host).unwrap().names;
        assert_eq!(next.len(), 3, "{action}");
        assert_eq!(
            fake.calls
                .lock()
                .unwrap()
                .iter()
                .filter(|(path, _)| path == "/workspace/branches")
                .count(),
            2
        );
    }
}

#[test]
fn branch_names_release_the_snapshot_and_keep_legacy_blank_rows() {
    let response = json!({"current":"not the picker sentinel","branches":[
        {"name":"папка/β","upstream":"unused","last_commit_summary":"unused"},
        {"name":"папка/β"},
        {"name":null},
        {"name":7},
        {"name":""},
        {"not_name":"ignored"},
        ["a"],
        true,
    ]});
    let first = response["branches"][0].str("name").as_ptr();
    let names: Vec<_> = crate::branch_names(&response).map(str::to_owned).collect();
    let shared = Arc::new(response);
    let source = Arc::downgrade(&shared);
    let projected: Vec<_> = crate::branch_names(&shared).map(str::to_owned).collect();
    assert_eq!(Arc::strong_count(&shared), 1);
    assert_eq!(shared["branches"][0]["upstream"], "unused");
    assert_eq!(shared["branches"][0].str("name").as_ptr(), first);
    assert_ne!(projected[0].as_ptr(), first);
    drop(shared);
    assert!(source.upgrade().is_none());
    assert_eq!(projected, names);
    assert_eq!(names, ["папка/β", "папка/β", "", "", "", "", "", ""]);
    assert!(
        crate::branch_names(&json!({"branches":{}}))
            .next()
            .is_none()
    );
    assert!(crate::branch_names(&Value::Null).next().is_none());
}

#[test]
fn last_status_reader_releases_dirty_file_rows_but_keeps_badge_and_refs() {
    use proteus_extension::Surface;
    let mut fake = Fake::new();
    for view in ["left", "right"] {
        fake.git.render(&mut fake.host, view, Surface::Panel, None).unwrap();
    }
    let heavy = Arc::new(json!({
        "repository":true, "branch":"main","refs_revision":"refs-1",
        "head":{"short":"abc1234","summary":"Last"},
        "entries":(0..4096).map(|i| json!({
            "path":format!("src/file-{i}/{}", "component-".repeat(12)),
            "status":"modified"
        })).collect::<Vec<_>>()
    }));
    let weak = Arc::downgrade(&heavy);
    fake.git.update(heavy);
    fake.git.closed(&mut fake.host, "left");
    assert_eq!(fake.git.changes["entries"].as_array().unwrap().len(), 4096);
    assert!(weak.upgrade().is_some());
    fake.git.render(&mut fake.host, "right", Surface::Preview, None).unwrap();
    assert!(weak.upgrade().is_none(), "retained worktree status after last panel");
    assert_eq!(fake.git.changes["refs_revision"], "refs-1");
    assert_eq!(fake.git.changes["head"]["short"], "abc1234");
    assert_eq!(
        fake.git.badge_summary.as_ref().unwrap().lines()[0],
        "Изменений: 4096",
    );
    fake.git.render(&mut fake.host, "right", Surface::Panel, None).unwrap();
    assert_eq!(fake.git.changes["entries"], changes()["entries"]);
}

#[test]
fn branch_inventory_is_released_when_the_last_panel_or_popup_rebinds() {
    let mut fake = Fake::new();
    fake.responses.lock().unwrap().insert(
        "/workspace/branches".into(),
        json!({"current":"main","branches": (0..4096).map(|i| {
            json!({"name":format!("feature/{i}/{}", "component-".repeat(16))})
        }).collect::<Vec<_>>() }),
    );
    let calls = |fake: &Fake| {
        fake.calls.lock().unwrap().iter()
            .filter(|(path, _)| path == "/workspace/branches").count()
    };
    for (view, surface) in [
        ("picker", proteus_extension::Surface::Popup),
        ("sidebar", proteus_extension::Surface::Panel),
    ] {
        fake.git.render(&mut fake.host, view, surface, None).unwrap();
    }
    let names = fake.git.branches.as_ref().unwrap().names.as_ptr();
    let retained_bytes: usize = fake.git.branches.as_ref().unwrap().names
        .iter().map(String::capacity).sum();
    assert!(retained_bytes > 512 * 1024);
    assert_eq!(calls(&fake), 1);
    fake.git.closed(&mut fake.host, "picker");
    assert_eq!(fake.git.branches.as_ref().unwrap().names.as_ptr(), names);
    fake.git.render(&mut fake.host, "sidebar", proteus_extension::Surface::Preview, None).unwrap();
    assert!(fake.git.branches.is_none(), "retained {retained_bytes} name bytes without a reader");
    fake.responses.lock().unwrap().insert(
        "/workspace/branches".into(),
        json!({"current":"main","branches":[{"name":"fresh-after-close"}]}),
    );
    fake.git.render(&mut fake.host, "picker", proteus_extension::Surface::Popup, None).unwrap();
    assert_eq!(calls(&fake), 2);
    assert_eq!(fake.git.branches.as_ref().unwrap().names, ["fresh-after-close"]);
    fake.git.closed(&mut fake.host, "picker");
    assert!(fake.git.branches.is_none());
}

#[test]
fn branch_catalogue_warm_empty_and_error_retry_keep_request_semantics() {
    let mut fake = Fake::new();
    fake.fail.store(true, Ordering::SeqCst);
    assert!(fake.git.branch_snapshot(&fake.host).is_err());
    assert!(fake.git.branches.is_none());

    fake.fail.store(false, Ordering::SeqCst);
    let start = fake.git.branch_snapshot(&fake.host).unwrap().names.as_ptr();
    let warm = &fake.git.branch_snapshot(&fake.host).unwrap().names;
    assert_eq!(warm.as_slice(), ["main", "topic"]);
    assert_eq!(warm.as_ptr(), start);

    fake.git.invalidate_refs();
    fake.responses
        .lock()
        .unwrap()
        .insert("/workspace/branches".into(), json!({"branches":false}));
    assert!(
        fake.git
            .branch_snapshot(&fake.host)
            .unwrap()
            .names
            .is_empty()
    );
    assert!(
        fake.git
            .branches
            .as_ref()
            .is_some_and(|snapshot| snapshot.names.is_empty())
    );
    assert!(
        fake.git
            .branch_snapshot(&fake.host)
            .unwrap()
            .names
            .is_empty()
    );
    assert_eq!(
        fake.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(path, _)| path.ends_with("/branches"))
            .count(),
        3,
    );
}

#[test]
fn branch_only_picker_uses_its_own_snapshot_and_does_not_scan_changes() {
    let mut fake = Fake::new();
    fake.git = Git::default();
    fake.calls.lock().unwrap().clear();
    fake.git
        .render(
            &mut fake.host,
            "badge",
            proteus_extension::Surface::Badge,
            None,
        )
        .unwrap();
    fake.git
        .render(
            &mut fake.host,
            "popup",
            proteus_extension::Surface::Popup,
            None,
        )
        .unwrap();
    assert_eq!(
        fake.calls
            .lock()
            .unwrap()
            .iter()
            .map(|(path, _)| path.as_str())
            .collect::<Vec<_>>(),
        ["/workspace/changes", "/workspace/branches"]
    );
    assert_eq!(
        fake.git
            .branch_snapshot(&fake.host)
            .unwrap()
            .current
            .as_deref(),
        Some("main")
    );

    // External checkout/new branches are picked up without a worktree read.
    fake.responses.lock().unwrap().insert(
        "/workspace/branches".into(),
        json!({"current":"new","branches":[{"name":"new"},{"name":"main"}]}),
    );
    fake.git.branches.as_mut().unwrap().refresh_at = std::time::Instant::now();
    let root = fake
        .git
        .branch_picker(&fake.host, "popup")
        .unwrap()
        .unwrap();
    let picker = find(&root, "picker").unwrap();
    assert_eq!(picker["options"][0]["value"], "new");
    assert_eq!(picker["options"][0]["selected"], true);

    // Detached HEAD cannot select a similarly named local branch.
    fake.responses.lock().unwrap().insert(
        "/workspace/branches".into(),
        json!({"current":null,"branches":[{"name":"main"}]}),
    );
    fake.git.branches.as_mut().unwrap().refresh_at = std::time::Instant::now();
    let root = fake
        .git
        .branch_picker(&fake.host, "popup")
        .unwrap()
        .unwrap();
    assert_eq!(
        find(&root, "picker").unwrap()["options"][0]["selected"],
        false
    );
    assert_eq!(
        fake.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(path, _)| path == "/workspace/changes")
            .count(),
        1
    );

    fake.git
        .render(
            &mut fake.host,
            "panel",
            proteus_extension::Surface::Panel,
            None,
        )
        .unwrap();
    assert_eq!(
        fake.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(path, _)| path == "/workspace/changes")
            .count(),
        2
    );
}

#[test]
fn external_ref_changes_invalidate_catalog_and_decorations_without_a_head_change() {
    let mut fake = Fake::new();
    fake.git.branch_snapshot(&fake.host).unwrap();
    fake.git.log.loaded = Some(Log::default());
    fake.git.graph.loaded = Some(Log::default());
    // An ordinary status poll with unchanged refs preserves paginated history.
    fake.git.update(changes());
    assert!(
        fake.git.branches.is_some()
            && fake.git.log.loaded.is_some()
            && fake.git.graph.loaded.is_some()
    );
    let mut next = changes();
    next["refs_revision"] = json!("refs-2");
    fake.git.update(next);
    assert!(
        fake.git.branches.is_none()
            && fake.git.log.loaded.is_none()
            && fake.git.graph.loaded.is_none()
    );
}

#[test]
fn branch_picker_publication_tracks_exact_order_selection_and_truncation() {
    let mut fake = Fake::new();
    let route = "/workspace/branches";
    for (response, unchanged) in [
        (
            json!({"current":"main","branches":[{"name":"main"},{"name":"topic"}]}),
            true,
        ),
        (
            json!({"current":"main","branches":[{"name":"main","extra":true},{"name":"topic"}]}),
            true,
        ),
        (
            json!({"current":"main","branches":[{"name":"topic"},{"name":"main"}]}),
            false,
        ),
        (
            json!({"current":"topic","branches":[{"name":"topic"},{"name":"main"}]}),
            false,
        ),
        (
            json!({"current":"topic","truncated":true,"branches":[{"name":"topic"},{"name":"main"}]}),
            false,
        ),
    ] {
        for id in ["popup-a", "popup-b"] {
            assert!(fake.git.branch_picker(&fake.host, id).unwrap().is_some());
        }
        fake.git.closed(&mut fake.host, "popup-a");
        assert!(!fake.git.shown_branches.contains("popup-a"));
        assert!(fake.git.shown_branches.contains("popup-b"));

        fake.responses
            .lock()
            .unwrap()
            .insert(route.into(), response);
        fake.git.branches.as_mut().unwrap().refresh_at = std::time::Instant::now();
        fake.git.branch_snapshot(&fake.host).unwrap();
        assert_eq!(fake.git.shown_branches.contains("popup-b"), unchanged);
    }
}

#[test]
fn branch_menu_uses_catalog_selection_when_worktree_status_is_stale() {
    let mut fake = Fake::new();
    fake.responses.lock().unwrap().insert(
        "/workspace/branches".into(),
        json!({"current":"topic","branches":[{"name":"main"},{"name":"topic"}]}),
    );
    let menu = fake.git.branch_menu(&fake.host, &changes()).unwrap();
    assert_eq!(menu.str("label"), "topic");
    let selected: Vec<_> = menu
        .list("items")
        .iter()
        .filter(|item| item.bool("selected"))
        .map(|item| item.str("value"))
        .collect();
    assert_eq!(selected, ["topic"]);

    fake.git.branches = None;
    fake.responses.lock().unwrap().insert(
        "/workspace/branches".into(),
        json!({"current":null,"branches":[{"name":"main"},{"name":"topic"}]}),
    );
    let detached = fake.git.branch_menu(&fake.host, &changes()).unwrap();
    assert_eq!(detached.str("label"), "—");
    assert!(
        !detached
            .list("items")
            .iter()
            .any(|item| item.bool("selected"))
    );
    let mut detail = changes();
    detail["branch"] = Value::Null;
    detail["detached_head"] = json!("def5678");
    assert_eq!(
        fake.git
            .branch_menu(&fake.host, &detail)
            .unwrap()
            .str("label"),
        "def5678"
    );
}

#[test]
fn menus_distinguish_exclusive_values_from_boolean_toggles() {
    let mut fake = Fake::new();
    let root = fake.git.panel(&fake.host, "panel");
    let grouping = find(&root, "menu").unwrap().list("items");
    let status = grouping
        .iter()
        .find(|item| item.str("value") == "status")
        .unwrap();
    let staging = grouping
        .iter()
        .find(|item| item.str("value") == "staging")
        .unwrap();
    assert!(status.bool("selected") && !staging.bool("selected"));
    assert!(status.get("checked").is_none() && staging.get("checked").is_none());
    fake.act("group", json!("staging"));
    let root = fake.git.panel(&fake.host, "panel");
    let grouping = find(&root, "menu").unwrap().list("items");
    assert!(
        grouping
            .iter()
            .find(|item| item.str("value") == "staging")
            .unwrap()
            .bool("selected")
    );

    let menu = fake.git.branch_menu(&fake.host, &changes()).unwrap();
    let branches = menu.list("items");
    let main = branches
        .iter()
        .find(|item| item.str("value") == "main")
        .unwrap();
    let topic = branches
        .iter()
        .find(|item| item.str("value") == "topic")
        .unwrap();
    assert!(main.bool("selected") && !topic.bool("selected"));
    assert!(main.get("checked").is_none() && topic.get("checked").is_none());

    let mut all = Vec::new();
    buttons(&root, &mut all);
    for action in ["signoff", "no_verify"] {
        let option = button(&all, "commit")
            .list("menu")
            .iter()
            .find(|item| item.str("action") == action)
            .unwrap();
        assert!(option.get("checked").is_some() && option.get("selected").is_none());
    }
}

#[test]
fn panel_follows_zed() {
    let mut fake = Fake::new();
    let root = fake.git.panel(&fake.host, "panel");
    let tabs = find(&root, "tabs").unwrap();
    assert_eq!(
        (tabs["tabs"][0].str("label"), &tabs["tabs"][0]["count"]),
        ("Changes", &json!(4))
    );
    let tree = find(&root, "tree").unwrap();
    assert_eq!(tree["chevrons"], false);
    let rows = tree.list("rows");
    let headers: Vec<&str> = rows
        .iter()
        .filter(|row| row.str("kind") == "header")
        .map(|row| row.str("label"))
        .collect();
    assert_eq!(headers, ["Conflicts", "Tracked", "Новые"]);
    let row = |id: &str| rows.iter().find(|row| row.str("id") == id).unwrap();
    let partial = row("file:src/a.rs");
    assert_eq!(partial["checked"], "mixed");
    assert_eq!(
        (
            partial.str("label"),
            partial.str("detail"),
            partial.str("icon")
        ),
        ("a.rs", "src", "square-dot")
    );
    assert_eq!(partial["stats"], json!({"added": 3, "deleted": 1}));
    let deleted = row("file:b.py");
    assert!(deleted.bool("strike"));
    assert_eq!(deleted.str("icon_tone"), "danger");
    assert_eq!(row("section:tracked")["checked"], "mixed");
    assert_eq!(row("section:tracked")["count"], 2);
    let menu: Vec<&str> = row("file:new.md")
        .list("menu")
        .iter()
        .map(|item| item.str("label"))
        .collect();
    assert_eq!(menu[1], "Удалить файл");
    let mut all = Vec::new();
    buttons(&root, &mut all);
    assert_eq!(button(&all, "stage_all").str("label"), "Stage All");
    let changes = button(&all, "diff_all");
    assert_eq!(changes.str("icon"), "file-diff");
    assert!(changes.str("hint").starts_with("Все изменения"));
    assert_eq!(changes.str("label"), "");
    let commit = button(&all, "commit");
    assert!(commit.bool("disabled"));
    assert_eq!(commit.str("hint"), "Сначала разрешите конфликты");
    assert_eq!(commit.str("variant"), "default");
    assert!(commit.get("icon").is_none());
    assert_eq!(button(&all, "publish").str("label"), "Publish");
    assert!(all.iter().any(|node| node.str("action") == "uncommit"));
    assert_eq!(
        button(&all, "toggle_editor").str("hint"),
        "Скрыть редактор коммита"
    );
    // Zed's footer order: branch bar, commit editor with its bar, last commit.
    let body = tabs["tabs"][0].list("children");
    let kinds: Vec<&str> = body.iter().map(|node| node.str("type")).collect();
    assert_eq!(kinds[kinds.len() - 3..], ["bar", "panel_editor", "bar"]);
    let branch_bar = &body[kinds.len() - 3];
    assert!(!branch_bar.bool("border"));
    assert_eq!(branch_bar["children"][0]["name"], "git-branch");
    assert_eq!(branch_bar["children"][1].str("label"), "main");
    let input = find(&root, "input").unwrap();
    assert_eq!((&input["lines"], input.bool("flush")), (&json!(6), true));
    assert_eq!(input.str("placeholder"), "Введите сообщение коммита");

    fake.act("toggle_editor", Value::Null);
    let root = fake.git.panel(&fake.host, "panel");
    assert!(find(&root, "input").is_none());
    let mut all = Vec::new();
    buttons(&root, &mut all);
    assert_eq!(button(&all, "toggle_editor").str("icon"), "chevron-up");
    fake.act("toggle_editor", Value::Null);

    fake.act("group", json!("staging"));
    let root = fake.git.panel(&fake.host, "panel");
    let rows = find(&root, "tree").unwrap().list("rows").to_vec();
    for (id, checked) in [("staged:src/a.rs", true), ("unstaged:src/a.rs", false)] {
        let row = rows.iter().find(|row| row.str("id") == id).unwrap();
        assert_eq!(row["checked"], checked);
        // The checkbox is per section, but the menu acts on the whole file.
        assert_eq!(row["menu"][0]["action"], "stage");
    }
    fake.act("tree", json!({"id": "section:staged", "event": "collapse"}));
    let root = fake.git.panel(&fake.host, "panel");
    let rows = find(&root, "tree").unwrap().list("rows").to_vec();
    assert!(!rows.iter().any(|row| row.str("id") == "staged:src/a.rs"));
}

#[test]
fn checkboxes_stage_and_unstage() {
    let mut fake = Fake::new();
    fake.act("tree", json!({"id": "file:b.py", "event": "check"}));
    assert_eq!(
        fake.last(),
        (
            "/workspace/stage".to_owned(),
            json!({"session_dir": "/s", "paths": ["b.py"]})
        )
    );
    fake.act("tree", json!({"id": "file:src/a.rs", "event": "check"}));
    assert_eq!(fake.last().0, "/workspace/stage");
    fake.act("tree", json!({"id": "staged:src/a.rs", "event": "check"}));
    assert_eq!(fake.last().0, "/workspace/unstage");
    fake.act("tree", json!({"id": "section:tracked", "event": "check"}));
    assert_eq!(
        fake.last(),
        (
            "/workspace/stage".to_owned(),
            json!({"session_dir": "/s", "paths": ["src/a.rs", "b.py"]})
        )
    );
}

#[test]
fn amend_owns_only_an_untouched_prefill_not_an_equal_authored_draft() {
    use std::rc::Rc;

    let seed = "ordinary source paragraph\n".repeat(4096);
    let mut git = Git {
        message: Rc::from(seed.as_str()),
        draft: super::AmendDraft::LegacyPrefill,
        ..Git::default()
    };
    let initial = Rc::downgrade(&git.message);
    // An unmodified input echo must not allocate another copy or turn the
    // untouched prefill into a user edit.
    git.edit_message(&seed);
    assert!(Rc::ptr_eq(&initial.upgrade().unwrap(), &git.message));
    assert!(git.draft == super::AmendDraft::LegacyPrefill);
    git.edit_message("author changed the text");
    assert!(initial.upgrade().is_none());
    git.edit_message(&seed);
    git.toggle_amend(&Host::default());
    assert_eq!(&*git.message, seed);
    assert!(!git.amend());

    git.draft = super::AmendDraft::LegacyPrefill;
    git.edit_message(&seed);
    git.toggle_amend(&Host::default());
    assert!(git.message.is_empty());
}

#[test]
fn commit_sends_options_and_amend_prefills_the_message() {
    let mut fake = Fake::new();
    let mut changes = changes();
    changes["entries"].as_array_mut().unwrap().pop();
    fake.git.update(changes);
    fake.act("amend", Value::Null);
    assert_eq!(fake.git.message.as_ref(), "Last\n\nBody");
    fake.act("signoff", Value::Null);
    fake.act("commit", json!("Fix"));
    assert_eq!(
        fake.last(),
        (
            "/workspace/commit".to_owned(),
            json!({"session_dir": "/s", "message": "Fix", "amend": true, "signoff": true,
                   "no_verify": false, "all_tracked": false})
        )
    );
    assert_eq!((fake.git.message.as_ref(), fake.git.amend()), ("", false));
    fake.act("amend", Value::Null);
    fake.act("amend", Value::Null);
    assert_eq!(fake.git.message.as_ref(), "");
}

#[test]
fn completed_commit_leaves_a_new_amend_choice_and_its_draft_alone() {
    for initial_amend in [false, true] {
        let mut fake = Fake::new();
        let mut changes = changes();
        changes["entries"].as_array_mut().unwrap().pop();
        fake.git.update(changes);
        fake.act("message", json!("Same text"));
        if initial_amend {
            fake.act("amend", Value::Null);
        }
        // Submit, but do not process the worker's response until after the next edit.
        fake.git.commit(&fake.host, None);
        assert!(fake.git.mutation.is_some());
        fake.git
            .action(&mut fake.host, "panel", "amend", &Value::Null)
            .unwrap();
        assert!(fake.finish_mutation());
        assert_eq!(fake.last().1["amend"], initial_amend);
        assert_eq!(&*fake.git.message, "Same text");
        assert_eq!(fake.git.amend(), !initial_amend);
    }
}

#[test]
fn accepted_commit_clears_only_its_unmodified_draft() {
    for initial_amend in [false, true] {
        for (events, keep) in [
            (vec![("message", json!("same"))], false),
            (
                vec![("message", json!("different")), ("message", json!("same"))],
                true,
            ),
            (vec![("amend", Value::Null), ("amend", Value::Null)], true),
        ] {
            let mut fake = Fake::new();
            let mut status = changes();
            status["entries"].as_array_mut().unwrap().pop();
            fake.git.update(status);
            fake.act("message", json!("same"));
            if initial_amend {
                fake.act("amend", Value::Null);
            }
            let submitted = std::rc::Rc::downgrade(&fake.git.message);
            fake.git.commit(&fake.host, None);
            assert!(fake.git.mutation.is_some());
            for (action, value) in events {
                fake.git
                    .action(&mut fake.host, "panel", action, &value)
                    .unwrap();
                if value.as_str() == Some("different") {
                    assert!(submitted.upgrade().is_none(), "receipt retained old text");
                }
            }
            assert!(fake.finish_mutation());
            assert_eq!(&*fake.git.message, if keep { "same" } else { "" });
            assert_eq!(fake.git.amend(), keep && initial_amend);
            let calls = fake.calls.lock().unwrap();
            assert_eq!(
                calls
                    .iter()
                    .filter(|(p, _)| p == "/workspace/commit")
                    .count(),
                1
            );
        }
    }
}

#[test]
fn write_response_updates_only_the_selected_payload() {
    let mut fake = Fake::new();
    let route = "/workspace/stage";
    let body = json!({"paths": ["src/a.rs"]});
    let bare = json!({"changes": ["not a commit"], "marker": "keep the envelope"});
    for (response, expected) in [
        (changes(), changes()),
        (bare.clone(), bare),
        (json!({"commit": null, "changes": changes()}), changes()),
        (json!({"commit": false, "changes": 7}), json!(7)),
        (json!({"commit": {}}), Value::Null),
        (Value::Null, Value::Null),
        (json!(["сырой ответ"]), json!(["сырой ответ"])),
    ] {
        fake.responses
            .lock()
            .unwrap()
            .insert(route.into(), response);
        fake.git.error = Some("previous failure".into());
        fake.git.deadline = None;
        assert!(fake.git.write(&fake.host, route, body.clone()).is_some());
        assert!(fake.finish_mutation());
        assert_eq!(fake.git.changes.as_ref(), &expected);
        assert!(fake.git.error.is_none() && fake.git.deadline.is_some());
    }
    assert_eq!(
        fake.last(),
        (
            route.into(),
            json!({"session_dir": "/s", "paths": ["src/a.rs"]})
        ),
    );

    let previous = fake.git.changes.clone();
    let deadline = fake.git.deadline;
    fake.fail.store(true, Ordering::SeqCst);
    assert!(fake.git.write(&fake.host, route, body).is_some());
    assert!(!fake.finish_mutation());
    assert!(Arc::ptr_eq(&fake.git.changes, &previous));
    assert_eq!(fake.git.deadline, deadline);
    assert_eq!(
        fake.git.error.as_deref(),
        Some("nothing is staged to commit")
    );
}

#[test]
fn conflicts_block_the_commit_without_a_request() {
    let mut fake = Fake::new();
    let calls = fake.calls.lock().unwrap().len();
    fake.act("commit", json!("Fix"));
    assert_eq!(fake.calls.lock().unwrap().len(), calls);
    assert_eq!(
        fake.git.error.as_deref(),
        Some("Сначала разрешите конфликты")
    );
}

#[test]
fn panel_actions_reach_the_api() {
    let mut fake = Fake::new();
    for (action, value, path, body) in [
        (
            "publish",
            Value::Null,
            "/workspace/push",
            json!({"set_upstream": true}),
        ),
        (
            "pull_rebase",
            Value::Null,
            "/workspace/pull",
            json!({"rebase": true}),
        ),
        (
            "stash_staged",
            Value::Null,
            "/workspace/stash",
            json!({"staged_only": true}),
        ),
        (
            "exclude",
            json!(["new.md"]),
            "/workspace/ignore",
            json!({"paths": ["new.md"], "target": "exclude"}),
        ),
        (
            "trash_untracked",
            Value::Null,
            "/workspace/delete",
            json!({"paths": ["new.md"]}),
        ),
        (
            "create_branch",
            json!({"value": null, "text": " topic "}),
            "/workspace/checkout",
            json!({"branch": "topic", "create": true}),
        ),
        ("uncommit", Value::Null, "/workspace/uncommit", json!({})),
    ] {
        fake.act(action, value);
        let mut expected = json!({"session_dir": "/s"});
        expected
            .as_object_mut()
            .unwrap()
            .extend(body.as_object().unwrap().clone());
        assert_eq!(fake.last(), (path.to_owned(), expected), "{action}");
    }
}

#[test]
fn history_and_documents_render() {
    let mut fake = Fake::new();
    let root = fake.git.panel(&fake.host, "panel");
    let history = &find(&root, "tabs").unwrap()["tabs"][1];
    assert_eq!(history["children"][0]["text"], "Загрузка истории…");
    select_panel_tab(&mut fake, "panel", json!(1));
    let root = fake.git.panel(&fake.host, "panel");
    let list = find(&root, "list").unwrap();
    let row = &list["rows"][0];
    let meta = row.list("meta");
    assert_eq!(
        (meta[0].as_str(), meta[2].as_str()),
        (Some("A"), Some("abc1234"))
    );
    assert!(row.bool("avatar"));
    assert_eq!(row["menu"][0].str("action"), "open_commit");
    assert!(find(&root, "lanes").is_none());
    let mut all = Vec::new();
    buttons(&root, &mut all);
    assert!(all.iter().any(|node| node.str("action") == "more"));
    fake.git.commit = Some("feedface".into());
    fake.act("log", json!({"id": "abc1234", "event": "open"}));
    assert_eq!(fake.git.commit.as_deref(), Some("feedface"));
    assert_eq!(fake.git.commit_argument("abc1234"), "Коммит abc1234");
    let document = crate::model::Document::parse("Коммит abc1234");
    let root = fake.git.document(&fake.host, "test", &document).unwrap();
    assert!(find(&root, "diff").is_some());
    let root = fake
        .git
        .document(&fake.host, "test", &crate::model::Document::Graph)
        .unwrap();
    assert!(find(&root, "lanes").is_some());
}

#[test]
fn worktree_operation_failure_survives_read_only_navigation_until_retry() {
    let mut fake = Fake::new();
    fake.git.branch_snapshot(&fake.host).unwrap();
    let notice = "nothing is staged to commit";
    fake.fail.store(true, Ordering::SeqCst);
    fake.act("stage", json!(["src/a.rs"]));
    assert_eq!(fake.last().0, "/workspace/stage");
    assert_eq!(fake.git.error.as_deref(), Some(notice));
    let initial_requests = fake.calls.lock().unwrap().len();
    for (action, value) in [
        ("copy_path", json!("src/a.rs")),
        ("toggle_editor", Value::Null),
        ("group", json!("staging")),
        ("open_commit", json!("abc1234")),
        ("graph_search", json!("Last")),
    ] {
        fake.act(action, value);
        assert_eq!(
            fake.git.error.as_deref(),
            Some(notice),
            "{action} erased an unrelated worktree error"
        );
    }
    assert_eq!(fake.calls.lock().unwrap().len(), initial_requests);
    assert!(
        fake.git
            .panel(&fake.host, "panel")
            .to_string()
            .contains(notice)
    );

    fake.fail.store(false, Ordering::SeqCst);
    fake.act("stage", json!(["src/a.rs"]));
    assert_eq!(fake.last().0, "/workspace/stage");
    assert!(fake.git.error.is_none());

    fake.fail.store(true, Ordering::SeqCst);
    fake.act("stage", json!(["src/a.rs"]));
    assert_eq!(fake.git.error.as_deref(), Some(notice));
    fake.act("refresh", Value::Null);
    assert!(fake.git.error.is_none());
}

#[test]
fn selected_file_needs_metadata_and_its_patch_but_not_the_aggregate() {
    let mut fake = Fake::new();
    let short = "abc1234";
    let oid = "abc1234000000000000000000000000000000000";
    let mut detail = json!({"hash":oid, "short":short, "files":[], "files_truncated":true});
    {
        let mut replies = fake.responses.lock().unwrap();
        replies.insert("/workspace/commit".into(), json!({"commit_summary":detail}));
        replies.insert(
            "/workspace/commit/diff".into(),
            json!({"path":"large.log", "kind":"too_large", "patch":""}),
        );
    }
    fake.calls.lock().unwrap().clear();
    fake.git
        .commit_files
        .insert(short.into(), "large.log".into());
    let doc = crate::model::Document::Commit(short);
    let file = fake.git.document(&fake.host, "test", &doc).unwrap();
    assert_eq!(
        find(&file, "diff").unwrap()["files"][0]["message"],
        "Diff превышает предел 512 КБ"
    );
    assert!(!file.to_string().contains("Общий diff обрезан"));
    assert!(!file.to_string().contains("Список файлов коммита неполный"));
    let routes = || {
        fake.calls
            .lock()
            .unwrap()
            .iter()
            .map(|(p, _)| p.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(routes(), ["/workspace/commit", "/workspace/commit/diff"]);

    detail["patch"] = json!("actual aggregate");
    detail["truncated"] = json!(true);
    fake.responses
        .lock()
        .unwrap()
        .insert("/workspace/commit".into(), detail);
    fake.git.commit_files.remove(short);
    let all = fake.git.document(&fake.host, "test", &doc).unwrap();
    assert_eq!(find(&all, "diff").unwrap()["patch"], "actual aggregate");
    assert!(all.to_string().contains("Общий diff обрезан"));
    assert!(all.to_string().contains("Список файлов коммита неполный"));
    assert_eq!(
        routes(),
        [
            "/workspace/commit",
            "/workspace/commit/diff",
            "/workspace/commit"
        ]
    );
}

#[test]
fn truncated_commit_targets_its_own_graph_position() {
    let mut fake = Fake::new();
    fake.git.commit = Some("feedface".into());
    let full = "abc1234000000000000000000000000000000000";
    fake.responses.lock().unwrap().insert(
        "/workspace/commit".into(),
        json!({"hash":full,"short":"abc1234","truncated":true,"files":[]}),
    );
    let root = fake
        .git
        .document(
            &fake.host,
            "test",
            &crate::model::Document::Commit("abc1234"),
        )
        .unwrap();
    let mut items = Vec::new();
    buttons(&root, &mut items);
    assert_eq!(button(&items, "graph").str("value"), full);
    assert_eq!(fake.git.commit.as_deref(), Some("feedface"));
}

#[test]
fn server_errors_are_shown() {
    let mut fake = Fake::new();
    fake.fail.store(true, Ordering::SeqCst);
    fake.act("fetch", Value::Null);
    assert_eq!(
        fake.git.error.as_deref(),
        Some("nothing is staged to commit")
    );
}

#[test]
fn a_changed_graph_query_starts_at_first_match_and_navigation_wraps() {
    let mut fake = Fake::new();
    fake.git.graph.loaded = Some(Log::from_page(json!({
        "entries": [
            json!({"hash":"a", "summary":"Fix parser"}),
            json!({"hash":"b", "summary":"Fix picker"}),
            json!({"hash":"c", "summary":"fix lower"}),
        ],
        "has_more": false
    })));
    fake.git.commit = Some("b".into());
    fake.act("graph_search", json!("Fi"));
    assert_eq!(fake.git.commit.as_deref(), Some("a"));
    fake.act("graph_next", Value::Null);
    assert_eq!(fake.git.commit.as_deref(), Some("b"));
    fake.act("graph_search", json!("Fix"));
    assert_eq!(fake.git.commit.as_deref(), Some("a"));
    fake.act("graph_case", Value::Null);
    assert_eq!(fake.git.commit.as_deref(), Some("a"));
    fake.act("graph_previous", Value::Null);
    assert_eq!(fake.git.commit.as_deref(), Some("b"));
    fake.git.commit = None;
    fake.act("graph_previous", Value::Null);
    assert_eq!(fake.git.commit.as_deref(), Some("b"));
    fake.act("graph_search", json!(""));
    assert_eq!(fake.git.commit.as_deref(), Some("b"));
}

#[test]
fn inspector_and_short_document_share_one_immutable_commit_request() {
    let mut fake = Fake::new();
    let full = "abc1234000000000000000000000000000000000";
    let inspector = fake.git.commit_details(&fake.host, full).unwrap();
    let document = fake.git.commit_details(&fake.host, "abc1234").unwrap();
    assert!(Arc::ptr_eq(&inspector, &document));
    let calls = fake.calls.lock().unwrap();
    assert_eq!(
        calls
            .iter()
            .filter(|(path, _)| path == "/workspace/commit")
            .count(),
        1
    );
}

#[test]
fn source_revisions_expire_only_changed_working_patches() {
    let mut fake = Fake::new();
    let mut initial = changes();
    initial["entries"][0]["revision"] = json!("a-v1");
    initial["entries"][1]["revision"] = json!("b-v1");
    fake.git.update(initial.clone());
    fake.git.diffs.insert(
        "src/a.rs".into(),
        crate::cache::WorkingDiff::shared(json!({"revision":"a-v1", "patch":"old a"})),
    );
    fake.git.diffs.insert(
        "b.py".into(),
        crate::cache::WorkingDiff::shared(json!({"revision":"b-v1", "patch":"b"})),
    );
    fake.git.update(initial.clone());
    assert_eq!(fake.git.diffs.len(), 2);
    // Same statuses and +N/−M; only source bytes/revision changed.
    initial["entries"][0]["revision"] = json!("a-v2");
    fake.git.update(initial.clone());
    assert!(!fake.git.diffs.contains_key("src/a.rs"));
    assert_eq!(fake.git.diffs.get("b.py").unwrap().data()["patch"], "b");
    initial["entries"].as_array_mut().unwrap().remove(1);
    fake.git.update(initial);
    assert!(!fake.git.diffs.contains_key("b.py"));
}

#[test]
fn aggregate_changes_bounds_encoded_payload_and_rereads_evicted_working_diffs() {
    let mut fake = Fake::new();
    let entries = (0..40)
        .map(|n| json!({"path":format!("file-{n}"), "revision":"r"}))
        .collect::<Vec<_>>();
    fake.git.update(json!({"entries":entries}));
    // Each raw patch is within Core's 512KiB limit, but JSON escaping doubles it.
    fake.responses.lock().unwrap().insert("/workspace/diff".into(),
        json!({"path":"synthetic", "revision":"r", "kind":"text", "patch":"\n\\\"".repeat(160_000)}));
    let root = fake
        .git
        .document(&fake.host, "test", &crate::model::Document::Changes)
        .unwrap();
    let encoded = {
        let mut frame = json!({"type":"render", "view":"test", "root":null});
        frame["root"] = root;
        serde_json::to_vec(&frame).unwrap()
    };
    assert!(encoded.len() < 5 * 1024 * 1024);
    assert!(
        String::from_utf8(encoded)
            .unwrap()
            .contains("предел объёма")
    );
    for n in 0..40 {
        fake.git
            .document(
                &fake.host,
                "test",
                &crate::model::Document::Diff(&format!("file-{n}")),
            )
            .unwrap();
        assert!(fake.git.diffs.len() <= 16);
    }
    let before = fake.calls.lock().unwrap().len();
    fake.git
        .document(&fake.host, "test", &crate::model::Document::Diff("file-0"))
        .unwrap();
    assert_eq!(fake.calls.lock().unwrap().len(), before + 1);
}

#[test]
fn cached_file_diffs_share_full_and_short_commit_aliases_without_http() {
    let mut fake = Fake::new();
    let full = "abc1234000000000000000000000000000000000";
    fake.git.commit_details(&fake.host, "abc1234").unwrap();
    let first = fake
        .git
        .commit_diff(&fake.host, full, "synthetic.txt")
        .unwrap();
    let second = fake
        .git
        .commit_diff(&fake.host, "abc1234", "synthetic.txt")
        .unwrap();
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(
        fake.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(path, _)| path == "/workspace/commit/diff")
            .count(),
        1
    );
}

#[test]
fn oversized_history_is_rendered_without_becoming_a_cache_owner() {
    let mut fake = Fake::new();
    const PATCH_BYTES: usize = 8 * 1024 * 1024 + 1;
    const EXPECTED_CHUNK: &[u8; 4096] = &[b'x'; 4096];
    let mut commit = json!({"hash":"abc1234000000000000000000000000000000000", "short":"abc1234", "summary":"Synthetic oversized", "patch":null, "files":[]});
    commit["patch"] = Value::String("x".repeat(PATCH_BYTES));
    fake.responses
        .lock()
        .unwrap()
        .insert("/workspace/commit".into(), commit);
    let document = crate::model::Document::Commit("abc1234");
    for _ in 0..2 {
        let root = fake.git.document(&fake.host, "test", &document).unwrap();
        let patch = find(&root, "diff").unwrap().str("patch").as_bytes();
        assert_eq!(patch.len(), PATCH_BYTES);
        assert!(
            patch
                .chunks(EXPECTED_CHUNK.len())
                .all(|bytes| bytes == &EXPECTED_CHUNK[..bytes.len()]),
            "patch contents changed"
        );
    }
    assert_eq!(
        fake.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(path, _)| path == "/workspace/commit")
            .count(),
        2
    );
}

#[test]
fn closing_one_preview_keeps_sibling_data() {
    let mut fake = Fake::new();
    let document = crate::model::Document::Commit("abc1234");
    let first = fake.git.document(&fake.host, "test", &document).unwrap();
    let sibling = fake.git.document(&fake.host, "test", &document).unwrap();
    fake.git.closed(&mut fake.host, "first-preview");
    assert_eq!(sibling, first);
    assert_eq!(
        fake.git.document(&fake.host, "test", &document).unwrap(),
        sibling
    );
    assert_eq!(
        fake.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(path, _)| path == "/workspace/commit")
            .count(),
        1
    );
}

// Tab ownership tests use the existing read-only fixture paths. Freeze its
// refresh deadline and seed the independent last-commit parent check so log
// request counts measure lazy History loading, not unrelated panel metadata.
fn panel_view_fixture() -> Fake {
    let mut fake = Fake::new();
    fake.git.deadline = Some(std::time::Instant::now() + std::time::Duration::from_secs(3600));
    fake.git.head_parent = Some(("abc1234".into(), true));
    fake.calls.lock().unwrap().clear();
    fake
}

fn render_panel_view(fake: &mut Fake, view: &str) -> Value {
    fake.git
        .render(
            &mut fake.host,
            view,
            proteus_extension::Surface::Panel,
            None,
        )
        .unwrap();
    // Inspect the same production builder after render has applied its
    // new/unshown-view reset. This is not an SDK wire/GPUI test.
    fake.git.panel(&fake.host, view)
}

fn select_panel_tab(fake: &mut Fake, view: &str, value: Value) {
    // Direct unit fixtures have no SDK routes; stdio exercises the action gate.
    fake.git.select_panel_tab(view, value.as_u64());
}

fn panel_history(root: &Value) -> &Value {
    &find(root, "tabs").unwrap()["tabs"][1]
}

fn log_reads(fake: &Fake) -> usize {
    fake.calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(path, _)| path == "/workspace/log")
        .count()
}

#[test]
fn new_panels_do_not_reset_another_views_history() {
    let mut fake = panel_view_fixture();
    render_panel_view(&mut fake, "a");
    select_panel_tab(&mut fake, "a", json!(1));
    assert!(find(panel_history(&render_panel_view(&mut fake, "a")), "list").is_some());
    for view in ["b", "c"] {
        let root = render_panel_view(&mut fake, view);
        assert_eq!(
            panel_history(&root)["children"][0]["text"],
            "Загрузка истории…"
        );
        assert!(find(panel_history(&render_panel_view(&mut fake, "a")), "list").is_some());
    }
    assert_eq!(log_reads(&fake), 1);
}

#[test]
fn addressed_tab_actions_keep_shared_history_lazy() {
    let mut fake = panel_view_fixture();
    for view in ["a", "b"] {
        render_panel_view(&mut fake, view);
    }
    assert!(fake.git.log.loaded.is_none());
    assert_eq!(log_reads(&fake), 0);
    select_panel_tab(&mut fake, "a", json!(1));
    assert!(find(panel_history(&render_panel_view(&mut fake, "a")), "list").is_some());
    select_panel_tab(&mut fake, "b", json!(1));
    assert!(find(panel_history(&render_panel_view(&mut fake, "b")), "list").is_some());
    assert_eq!(
        log_reads(&fake),
        1,
        "two History panels share the one loaded log"
    );
    select_panel_tab(&mut fake, "b", json!(0));
    let b = render_panel_view(&mut fake, "b");
    assert_eq!(
        panel_history(&b)["children"][0]["text"],
        "Загрузка истории…"
    );
    assert!(find(panel_history(&render_panel_view(&mut fake, "a")), "list").is_some());
    assert_eq!(log_reads(&fake), 1);
}

#[test]
fn selected_history_reuses_the_new_head_row_for_undo() {
    let mut fake = Fake::new();
    let root = fake.git.panel(&fake.host, "panel");
    assert!(find(panel_history(&root), "list").is_none());
    assert!(fake.git.log.loaded.is_none());
    assert_eq!(
        log_reads(&fake),
        1,
        "hidden History needs only the parent probe"
    );

    select_panel_tab(&mut fake, "panel", json!(1));
    assert!(find(panel_history(&fake.git.panel(&fake.host, "panel")), "list").is_some());
    let reads = log_reads(&fake);

    let mut next = changes();
    next["head"]["short"] = json!("def5678");
    next["refs_revision"] = json!("refs-2");
    fake.git.update(next.clone());
    fake.responses.lock().unwrap().insert(
        "/workspace/log".into(),
        json!({"entries":[{"hash":"def5678","short":"def5678","parents":["abc1234"]}]}),
    );
    let root = fake.git.panel(&fake.host, "panel");
    assert!(find(panel_history(&root), "list").is_some());
    let mut controls = Vec::new();
    buttons(&root, &mut controls);
    assert_eq!(button(&controls, "uncommit")["hint"], "Undo Commit");
    assert_eq!(log_reads(&fake), reads + 1);

    // A change between the two server reads must still take the old fallback.
    next["head"]["short"] = json!("9999999");
    next["refs_revision"] = json!("refs-3");
    fake.git.update(next);
    fake.git.panel(&fake.host, "panel");
    assert_eq!(
        log_reads(&fake),
        reads + 3,
        "mismatched HEAD also needs the parent probe"
    );
}

#[test]
fn closing_a_panel_discards_only_its_selection_not_shared_data() {
    let mut fake = panel_view_fixture();
    for view in ["a", "b"] {
        render_panel_view(&mut fake, view);
        select_panel_tab(&mut fake, view, json!(1));
        render_panel_view(&mut fake, view);
    }
    // Invoke the production callback. SDK route removal itself is not run here.
    fake.git.closed(&mut fake.host, "a");
    assert!(!fake.git.panels.contains_key("a"));
    assert!(fake.git.panels["b"].history);
    assert!(fake.git.log.loaded.is_some());
    let reopened = fake.git.panel(&fake.host, "a");
    assert_eq!(
        panel_history(&reopened)["children"][0]["text"],
        "Загрузка истории…"
    );
    assert!(find(panel_history(&render_panel_view(&mut fake, "b")), "list").is_some());
    assert_eq!(log_reads(&fake), 1);
}

#[test]
fn unshown_view_reset_is_local_even_with_a_stale_selection_entry() {
    let mut fake = panel_view_fixture();
    render_panel_view(&mut fake, "a");
    select_panel_tab(&mut fake, "a", json!(1));
    render_panel_view(&mut fake, "a");
    // Synthetic stale-entry control for the existing !is_shown reset rule.
    select_panel_tab(&mut fake, "unshown", json!(1));
    assert!(!fake.host.is_shown("unshown"));
    let root = render_panel_view(&mut fake, "unshown");
    assert!(!fake.git.panels.contains_key("unshown"));
    assert_eq!(
        panel_history(&root)["children"][0]["text"],
        "Загрузка истории…"
    );
    assert!(fake.git.panels["a"].history);
}

#[test]
fn tab_reset_keeps_the_selected_row_until_the_panel_is_released() {
    let mut fake = panel_view_fixture();
    fake.git
        .edit_panel("a", |panel| panel.row = Some("file:src/lib.rs".into()));
    select_panel_tab(&mut fake, "a", json!(1));
    assert!(fake.git.panels["a"].history);
    assert!(!fake.host.is_shown("a"));
    render_panel_view(&mut fake, "a");
    assert!(!fake.git.panels["a"].history);
    assert_eq!(fake.git.panels["a"].row.as_deref(), Some("file:src/lib.rs"));
    select_panel_tab(&mut fake, "a", json!(1));
    select_panel_tab(&mut fake, "a", json!(0));
    assert_eq!(fake.git.panels["a"].row.as_deref(), Some("file:src/lib.rs"));
    fake.git.closed(&mut fake.host, "a");
    assert!(fake.git.panels.is_empty());
}

#[test]
fn only_views_requesting_history_are_retained() {
    let mut fake = panel_view_fixture();
    for n in 0..64 {
        let view = format!("panel-{n}");
        for index in [json!(0), json!(2), json!(4_294_967_298_u64), Value::Null] {
            select_panel_tab(&mut fake, &view, index);
        }
    }
    assert!(fake.git.panels.is_empty());
    for _ in 0..8 {
        select_panel_tab(&mut fake, "keep", json!(1));
    }
    assert_eq!(fake.git.panels.len(), 1);
    select_panel_tab(&mut fake, "keep", json!(0));
    assert!(fake.git.panels.is_empty());
}

#[test]
fn rebound_panel_releases_only_its_history_tab() {
    let mut fake = panel_view_fixture();
    for view in ["a", "b"] {
        render_panel_view(&mut fake, view);
        select_panel_tab(&mut fake, view, json!(1));
        assert!(find(panel_history(&render_panel_view(&mut fake, view)), "list").is_some());
    }
    fake.git
        .render(
            &mut fake.host,
            "a",
            proteus_extension::Surface::Preview,
            None,
        )
        .unwrap();
    let a = render_panel_view(&mut fake, "a");
    assert!(find(panel_history(&a), "list").is_none());
    assert!(find(panel_history(&render_panel_view(&mut fake, "b")), "list").is_some());
    assert_eq!(log_reads(&fake), 1);
}

#[test]
fn non_history_action_values_remain_inactive_for_only_the_addressed_view() {
    let mut fake = panel_view_fixture();
    for view in ["a", "b"] {
        render_panel_view(&mut fake, view);
    }
    select_panel_tab(&mut fake, "a", json!(1));
    for value in [json!(99), Value::Null, json!(-1), json!("1")] {
        select_panel_tab(&mut fake, "b", value);
        let root = render_panel_view(&mut fake, "b");
        assert_eq!(
            panel_history(&root)["children"][0]["text"],
            "Загрузка истории…"
        );
        assert!(find(panel_history(&render_panel_view(&mut fake, "a")), "list").is_some());
    }
    assert_eq!(log_reads(&fake), 1);
}

#[test]
fn compact_log_preserves_head_parent_presence_and_short_lookup_order() {
    let mut fake = Fake::new();
    fake.git.log.loaded = Some(Log::from_page(json!({
        "entries": [
            json!({"hash":"duplicate","short":"head","parents":[null]}),
            json!({"hash":"duplicate","short":"later"}),
        ],
        "has_more": true
    })));
    fake.git.graph.loaded = Some(Log::from_page(json!({
        "entries": [json!({"hash":"duplicate","short":"graph"})],
        "has_more": false
    })));
    let reads = fake.calls.lock().unwrap().len();
    assert!(fake.git.head_has_parent(&fake.host, "head"));
    assert_eq!(fake.calls.lock().unwrap().len(), reads);
    assert_eq!(fake.git.short_of("duplicate"), "head");
    assert_eq!(fake.git.short_of("七二三四五六七八九"), "七二三四五六七");

    fake.responses.lock().unwrap().insert(
        "/workspace/log".into(),
        json!({"entries":[{"short":"fallback","parents":[null,false]}]}),
    );
    assert!(fake.git.head_has_parent(&fake.host, "fallback"));
    assert_eq!(fake.calls.lock().unwrap().len(), reads + 1);
    fake.responses.lock().unwrap().insert(
        "/workspace/log".into(),
        json!({"entries":[{"short":"root","parents":[]}]}),
    );
    assert!(fake.git.head_has_parent(&fake.host, "fallback"));
    assert!(!fake.git.head_has_parent(&fake.host, "root"));
    assert_eq!(fake.calls.lock().unwrap().len(), reads + 2);
    fake.fail.store(true, Ordering::SeqCst);
    assert!(!fake.git.head_has_parent(&fake.host, "retry"));
    fake.fail.store(false, Ordering::SeqCst);
    fake.responses.lock().unwrap().insert(
        "/workspace/log".into(),
        json!({"entries":[{"short":"retry","parents":[null]}]}),
    );
    assert!(fake.git.head_has_parent(&fake.host, "retry"));
}

#[test]
fn head_parent_from_a_different_commit_is_not_shown_or_cached() {
    let mut fake = Fake::new();
    for first in [
        json!({"short":"bbbbbbb", "parents":["parent"]}),
        json!({"parents":["parent"]}),
        json!({"short":"bbbbbbb", "parents":[]}),
    ] {
        fake.responses
            .lock()
            .unwrap()
            .insert("/workspace/log".into(), json!({"entries":[first]}));
        assert!(!fake.git.head_has_parent(&fake.host, "aaaaaaa"));
        assert!(fake.git.head_parent.is_none());
    }
    fake.responses.lock().unwrap().insert(
        "/workspace/log".into(),
        json!({"entries":[{"short":"aaaaaaa", "parents":["parent"]}]}),
    );
    assert!(fake.git.head_has_parent(&fake.host, "aaaaaaa"));
}

#[test]
fn badge_summary_is_shared_until_panel_requests_full_changes() {
    let mut fake = Fake::new();
    fake.git.deadline = None;
    fake.responses.lock().unwrap().insert(
        "/workspace/changes".into(),
        json!({"repository":true,"branch":null,"detached_head":"abcd123","count":2}),
    );
    fake.git
        .render(
            &mut fake.host,
            "badge",
            proteus_extension::Surface::Badge,
            None,
        )
        .unwrap();
    assert_eq!(fake.git.badge_summary.as_ref().unwrap().label, "abcd123");
    let calls = fake.calls.lock().unwrap().len();
    fake.git
        .render(
            &mut fake.host,
            "badge",
            proteus_extension::Surface::Badge,
            None,
        )
        .unwrap();
    assert_eq!(fake.calls.lock().unwrap().len(), calls);
    fake.responses
        .lock()
        .unwrap()
        .insert("/workspace/changes".into(), changes());
    fake.git.refresh(&fake.host).unwrap();
    assert_eq!(fake.calls.lock().unwrap().len(), calls + 1);
    assert!(fake.git.badge_summary.is_none());
    assert_eq!(fake.git.changes.list("entries").len(), 4);
}

#[test]
fn git_badge_uses_the_published_checkout_identity_instead_of_inventing_a_branch() {
    let changes_summary = json!({"repository":true,"branch":null,
        "detached_head":"abcd123","upstream":null,"count":0});
    let full_status = json!({"repository":true,"branch":null,
        "head":{"short":"abcd123"},"upstream":null,"entries":[]});
    for payload in [changes_summary, full_status] {
        let badge = super::BadgeSummary::from_changes(&payload);
        assert_eq!(super::branch_name(&payload), "abcd123");
        assert_eq!(badge.title(), "Commit abcd123");
        assert_eq!(badge.symbolic_branch(), None);
        assert_eq!(badge.lines()[1], "HEAD не привязан к ветке");
    }

    let partial = json!({"repository":true,"head":{"short":"abcd123"}});
    let badge = super::BadgeSummary::from_changes(&partial);
    assert_eq!(badge.label, "abcd123");
    assert_eq!(badge.title(), "Git");
    assert_eq!(badge.lines()[1], "Нет данных о ветке");

    let named = json!({"repository":true,"branch":"main","head":{"short":"abcd123"}});
    let badge = super::BadgeSummary::from_changes(&named);
    assert_eq!(badge.title(), "Branch main");
    assert_eq!(badge.symbolic_branch(), Some("main"));
    assert_eq!(badge.lines()[1], "Ветка не опубликована");
}

#[test]
fn badge_projection_keeps_legacy_count_and_distinguishes_detached_from_symbolic() {
    let cases = [
        (
            json!({"repository":true,"branch":"main","count":0,"entries":[{}],
                "upstream":"origin/main","ahead":2,"behind":1}),
            "main",
            Some("main"),
            0,
            "origin/main: ↑2 ↓1",
        ),
        (
            json!({"repository":true,"branch":null,"head":{"short":"baf010"},
                "count":"old","entries":[{}, {}, {}]}),
            "baf010",
            None,
            3,
            "HEAD не привязан к ветке",
        ),
        (
            json!({"branch":"","detached_head":"abcd123","head":{"short":"ignored"},
                "count":-1,"entries":null,"upstream":"origin/branch","ahead":null,"behind":false}),
            "abcd123",
            None,
            0,
            "origin/branch: ↑null ↓false",
        ),
    ];
    for (changes, label, branch, count, sync) in cases {
        let badge = crate::BadgeSummary::from_changes(&changes);
        drop(changes);
        assert_eq!(badge.label, label);
        assert_eq!(badge.symbolic_branch(), branch);
        assert_eq!(badge.count, count);
        assert_eq!(badge.sync, sync);
    }
}

#[test]
fn branch_failure_keeps_the_loaded_worktree_and_editor() {
    let mut fake = Fake::new();
    fake.fail.store(true, Ordering::SeqCst);
    let panel = fake.git.panel(&fake.host, "panel");
    let encoded = panel.to_string();
    assert!(find(&panel, "tabs").is_some());
    assert!(find(&panel, "tree").is_some());
    assert!(encoded.contains("nothing is staged to commit"));
    assert!(encoded.contains("\"action\":\"message\""));
    assert!(encoded.contains("\"action\":\"refresh\""));
    assert!(!encoded.contains("\"action\":\"checkout\""));
    assert!(!encoded.contains("\"action\":\"create_branch\""));
}

#[test]
fn graph_page_failure_stays_in_graph_and_retry_keeps_the_worktree_notice() {
    let mut fake = panel_view_fixture();
    fake.git.branches = None;
    fake.git.branch_snapshot(&fake.host).unwrap();
    fake.git.graph.loaded = Some(Log::from_page(reply("/workspace/log")));
    fake.git.error = Some("existing worktree notice".into());
    fake.fail.store(true, Ordering::SeqCst);

    fake.act("graph_more", Value::Null);
    let graph = fake.git.graph_document(&fake.host).unwrap();
    let panel = fake.git.panel(&fake.host, "changes");
    let contains = |body: &str| body.contains("nothing is staged to commit");
    let (graph_error, worktree_error) = (
        contains(&serde_json::to_string(&graph).unwrap()),
        contains(&panel.to_string()),
    );
    eprintln!("paging failure: graph={graph_error}, worktree={worktree_error}");
    assert!(graph_error);
    assert!(!worktree_error);
    assert!(panel.to_string().contains("existing worktree notice"));
    assert_eq!(fake.git.graph.loaded.as_ref().unwrap().entries.len(), 1);

    fake.fail.store(false, Ordering::SeqCst);
    fake.act("graph_more", Value::Null);
    assert_eq!(fake.git.graph.loaded.as_ref().unwrap().entries.len(), 2);
    let graph = fake.git.graph_document(&fake.host).unwrap();
    assert!(!contains(&serde_json::to_string(&graph).unwrap()));
    assert_eq!(fake.git.error.as_deref(), Some("existing worktree notice"));
}

#[test]
fn modern_amend_is_bound_to_full_head_not_other_refs() {
    use super::AmendDraft;
    let mut fake = Fake::new();
    let oid = "abc1234000000000000000000000000000000000";
    let mut status = changes();
    status["head"]["hash"] = json!(oid);
    fake.git.update(status.clone());
    let mut meta = reply("/workspace/commit");
    meta["patch"] = json!("");
    fake.responses
        .lock()
        .unwrap()
        .insert("/workspace/commit".into(), meta);
    fake.act("amend", Value::Null);
    assert!(fake.git.draft == AmendDraft::Ready);
    assert_eq!(&*fake.git.message, "Last\n\nBody");
    status["refs_revision"] = json!("unrelated");
    fake.git.update(status.clone());
    assert!(fake.git.draft == AmendDraft::Ready);
    status["head"]["hash"] = json!("abc1234fffffffffffffffffffffffffffffffff");
    fake.git.update(status);
    assert!(fake.git.draft == AmendDraft::Unavailable);
    assert!(fake.git.amend() && fake.git.message.is_empty());
    fake.act("commit", Value::Null);
    assert!(fake.git.mutation.is_none());
    fake.act("message", json!("my own"));
    assert!(fake.git.draft == AmendDraft::Authored);
    assert!(fake.git.amend());
    fake.act("amend", Value::Null);
    assert!(!fake.git.amend());
    assert_eq!(&*fake.git.message, "my own");
}

#[test]
fn history_keeps_the_changes_count_without_building_its_hidden_file_tree() {
    let mut fake = panel_view_fixture();
    let mut status = changes();
    status["entries"] = Value::Array(
        (0..512)
            .map(|i| {
                json!({"path":format!("src/file-{i:03}.rs"),
            "status":"modified","staged":null,"unstaged":"modified","added":3,"deleted":1})
            })
            .collect(),
    );
    fake.git.update(status.clone());

    let changes_tab = |root: &Value| find(root, "tabs").unwrap()["tabs"][0].clone();
    let row_count = |root: &Value| find(root, "tree").map_or(0, |tree| tree.list("rows").len());
    let before = changes_tab(&fake.git.panel(&fake.host, "right"));
    assert_eq!(before["count"], 512);
    assert_eq!(row_count(&before), 513); // 512 files plus the section header.

    select_panel_tab(&mut fake, "left", json!(1));
    let history_panel = fake.git.panel(&fake.host, "left");
    let hidden = changes_tab(&history_panel);
    assert_eq!(hidden["count"], 512);
    let rows = row_count(&hidden);
    eprintln!(
        "hidden Changes tab: {rows} rows, {} JSON bytes",
        hidden.to_string().len()
    );
    assert_eq!(rows, 0);
    assert!(find(panel_history(&history_panel), "list").is_some());
    assert_eq!(changes_tab(&fake.git.panel(&fake.host, "right")), before);

    status["entries"].as_array_mut().unwrap().push(json!({
        "path":"src/new.rs","status":"modified","staged":null,"unstaged":"modified"
    }));
    fake.git.update(status);
    let hidden = changes_tab(&fake.git.panel(&fake.host, "left"));
    assert_eq!(hidden["count"], 513);
    assert_eq!(row_count(&hidden), 0);

    select_panel_tab(&mut fake, "left", json!(0));
    let restored = changes_tab(&fake.git.panel(&fake.host, "left"));
    assert_eq!(row_count(&restored), 514);
    assert_eq!(restored, changes_tab(&fake.git.panel(&fake.host, "right")));
    assert!(restored.to_string().contains("file:src/new.rs"));
}
