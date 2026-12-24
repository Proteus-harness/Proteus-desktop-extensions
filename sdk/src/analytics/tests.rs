use super::*;
use crate::json;

// Exercise the same TTL and LRU lookup as real reports.
fn cached(analytics: &mut Analytics, turn: usize) -> Option<Arc<Value>> {
    analytics.cache.lookup(
        "/analysis",
        Some("/saved"),
        &[("turn_id", &turn.to_string())],
        analytics.ttl,
    )
}

fn key(turn: usize) -> Key {
    (
        "/analysis".into(),
        Some("/saved".into()),
        Box::new([("turn_id".into(), turn.to_string().into_boxed_str())]),
    )
}

#[test]
fn many_saved_turns_share_entry_and_exact_encoded_byte_budgets() {
    let mut analytics = Analytics::new(None);
    analytics.cache.entry_limit = 4;
    analytics.cache.byte_limit = 1500;
    for turn in 0..500 {
        let value = json!({"turn": turn, "text": "синтетика\\\"\n".repeat(12)});
        assert_eq!(
            analytics.cache.remember(key(turn), value.clone()).as_ref(),
            &value
        );
        let entries = &analytics.cache.entries;
        assert!(entries.len() <= 4);
        let expected = "/analysis".len()
            + "/saved".len()
            + format!(r#"[("turn_id", "{turn}")]"#).len()
            + serde_json::to_vec(&value).unwrap().len();
        assert_eq!(entries.back().unwrap().bytes, expected);
        assert!(entries.iter().map(|entry| entry.bytes).sum::<usize>() <= 1500);
    }
    assert!(cached(&mut analytics, 0).is_none());
    assert!(cached(&mut analytics, 499).is_some());
    analytics.forget("/analysis");
    assert!(analytics.cache.entries.is_empty());
}

#[test]
fn recent_hits_survive_eviction_and_oversized_answers_are_not_copied_into_cache() {
    let mut analytics = Analytics::new(None);
    analytics.cache.entry_limit = 2;
    analytics.cache.byte_limit = 512;
    analytics.cache.remember(key(1), json!({"text":"one"}));
    analytics.cache.remember(key(2), json!({"text":"two"}));
    cached(&mut analytics, 1);
    analytics.cache.remember(key(3), json!({"text":"three"}));
    assert!(cached(&mut analytics, 2).is_none());
    assert!(cached(&mut analytics, 1).is_some());
    let huge = json!({"text":"large synthetic payload".repeat(1000)});
    let pointer = huge["text"].as_str().unwrap().as_ptr();
    let returned = analytics.cache.remember(key(4), huge);
    assert_eq!(returned["text"].as_str().unwrap().as_ptr(), pointer);
    assert!(cached(&mut analytics, 4).is_none());
    assert_eq!(Arc::strong_count(&returned), 1);
    assert!(cached(&mut analytics, 1).is_some());
    assert_eq!(analytics.cache.entries.len(), 2);
}

#[test]
fn ttl_expiration_and_clear_release_retention_and_encoded_size_counts_utf8() {
    let mut analytics = Analytics::new(Some(Duration::from_secs(5)));
    let value = json!({"text":"☕\\\"\n"});
    let target = key(1);
    let expected = target.0.len()
        + target.1.as_ref().unwrap().len()
        + format!("{:?}", target.2).len()
        + serde_json::to_vec(&value).unwrap().len();
    assert_eq!(encoded_size(&target, &value, expected), Some(expected));
    assert_eq!(encoded_size(&target, &value, expected - 1), None);
    let expired = Arc::downgrade(&analytics.cache.remember(target.clone(), value));
    analytics.cache.entries.front_mut().unwrap().fetched = Instant::now() - Duration::from_secs(6);
    assert!(cached(&mut analytics, 1).is_none());
    assert!(expired.upgrade().is_none());
    assert!(analytics.cache.entries.is_empty());
    analytics.cache.remember(key(2), json!({"text":"another"}));
    analytics.clear();
    assert!(analytics.cache.entries.is_empty());
}

#[test]
fn shared_reads_preserve_identity_and_outlive_only_their_cache_entry() {
    fn send_sync<T: Send + Sync>() {}
    send_sync::<Analytics>();
    let mut analytics = Analytics::new(None);
    analytics.cache.entry_limit = 1;
    let value = json!({"text": "large synthetic response".repeat(1000)});
    let text = value["text"].as_str().unwrap().as_ptr();
    let fresh = analytics.cache.remember(key(1), value);
    let hit = cached(&mut analytics, 1).unwrap();
    assert!(Arc::ptr_eq(&fresh, &hit));
    assert_eq!(hit["text"].as_str().unwrap().as_ptr(), text);

    let weak = Arc::downgrade(&fresh);
    let second = analytics.cache.remember(key(2), json!({"text": "next"}));
    assert_eq!(analytics.cache.entries.len(), 1);
    assert!(cached(&mut analytics, 1).is_none());
    assert_eq!(hit["text"].as_str().unwrap().as_ptr(), text);
    // Legacy owned callers can mutate their copy without mutating the cache.
    let mut owned = Arc::unwrap_or_clone(Arc::clone(&second));
    owned["text"] = json!("changed");
    assert_eq!(cached(&mut analytics, 2).unwrap()["text"], "next");

    drop(fresh);
    drop(hit);
    assert!(weak.upgrade().is_none());
    let weak = Arc::downgrade(&second);
    drop(second);
    analytics.clear();
    assert!(weak.upgrade().is_none());
}

#[test]
fn ordered_query_hits_use_exact_pairs_and_keep_the_legacy_budget() {
    let mut analytics = Analytics::new(None);
    let mut host = Host::default();
    host.session = Some("/session".into());
    let query = [
        (
            "name",
            "café ☕\
",
        ),
        ("name", "second"),
        ("", ""),
    ];
    let key = (
        "/analysis".into(),
        host.session.clone(),
        query
            .iter()
            .map(|&(name, value)| (name.into(), value.into()))
            .collect(),
    );
    let value = json!({"ok":true});
    let budget = "/analysis".len()
        + "/session".len()
        + format!("{query:?}").len()
        + serde_json::to_vec(&value).unwrap().len();
    assert_eq!(encoded_size(&key, &value, budget), Some(budget));
    assert_eq!(encoded_size(&key, &value, budget - 1), None);
    let first = analytics.cache.remember(key, value);
    let hit = analytics
        .fetch_shared(&host, "/analysis", &query, false)
        .unwrap();
    assert!(Arc::ptr_eq(&first, &hit));
    let mut reordered = query;
    reordered.swap(0, 1);
    for (session, query) in [
        (host.session.as_deref(), reordered.as_slice()),
        (host.session.as_deref(), &query[..2]),
        (Some("/other"), query.as_slice()),
    ] {
        assert!(
            analytics
                .cache
                .lookup("/analysis", session, query, analytics.ttl)
                .is_none()
        );
    }
}

#[test]
fn picking_a_report_reuses_the_global_roster_until_explicit_refresh() {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let mut host = Host::default();
    host.server = Some(crate::Server {
        origin,
        token: "fixture".into(),
    });
    host.session = Some("/first".into());
    let first = json!({"session_dir":"/first","preview":"First","message_count":1});
    let second = json!({"session_dir":"/second","preview":"Second","message_count":2});
    let roster = json!([first, second]);
    let refreshed = json!([first, second, {"session_dir":"/third","preview":"Third"}]);
    let exchanges = [
        ("/sessions", roster.clone()),
        ("/usage?session_dir=%2Ffirst", json!({"requests":[1]})),
        ("/usage?session_dir=%2Fsecond", json!({"requests":[2]})),
        ("/sessions", refreshed.clone()),
        ("/usage?session_dir=%2Fsecond", json!({"requests":[3]})),
    ];
    let server = std::thread::spawn(move || {
        for (expected, body) in exchanges {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut request = BufReader::new(&mut stream);
            let mut line = String::new();
            assert_ne!(request.read_line(&mut line).unwrap(), 0);
            assert_eq!(line.split_ascii_whitespace().nth(1), Some(expected));
            loop {
                line.clear();
                assert_ne!(request.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
            }
            let body = body.to_string();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });

    let mut analytics = Analytics::new(Some(Duration::from_secs(5)));
    assert_eq!(
        analytics.session_picker(&host).unwrap(),
        session_select(roster.as_array().unwrap(), &json!("/first"))
    );
    assert_eq!(
        analytics.fetch(&host, "/usage", &[], false).unwrap()["requests"],
        json!([1])
    );
    assert!(analytics.action("session", &json!("/second")));
    assert_eq!(
        analytics.session_picker(&host).unwrap(),
        session_select(roster.as_array().unwrap(), &json!("/second"))
    );
    assert_eq!(
        analytics.fetch(&host, "/usage", &[], false).unwrap()["requests"],
        json!([2])
    );
    let before = analytics.fetch_shared(&host, "/usage", &[], false).unwrap();
    for _ in 0..8 {
        assert!(!analytics.action("session", &json!("/second")));
        let after = analytics.fetch_shared(&host, "/usage", &[], false).unwrap();
        assert!(Arc::ptr_eq(&before, &after), "reselecting must keep the loaded report");
    }
    assert!(!analytics.action("refresh", &Value::Null));
    assert_eq!(
        analytics.session_picker(&host).unwrap(),
        session_select(refreshed.as_array().unwrap(), &json!("/second"))
    );
    assert_eq!(
        analytics.fetch(&host, "/usage", &[], false).unwrap()["requests"],
        json!([3])
    );
    server.join().unwrap();
}

#[test]
fn analytics_admission_retires_expired_payloads_before_evicting_live_reports() {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut host = Host::default();
    host.server = Some(crate::Server {
        origin: format!("http://{}", listener.local_addr().unwrap()),
        token: "fixture".into(),
    });
    host.session = Some("/saved".into());
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut request = BufReader::new(&mut stream);
        let mut line = String::new();
        assert_ne!(request.read_line(&mut line).unwrap(), 0);
        assert!(line.starts_with("GET /analysis?"), "{line:?}");
        loop {
            line.clear();
            assert_ne!(request.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" { break; }
        }
        let body = r#"{"turn":3}"#;
        write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
    });

    let ttl = Duration::from_secs(10);
    let mut analytics = Analytics::new(Some(ttl));
    analytics.cache.entry_limit = 2;
    let old = analytics.cache.remember(key(1), json!({"text":"x".repeat(64*1024)}));
    let retired = Arc::downgrade(&old);
    drop(old);
    let fresh = analytics.cache.remember(key(2), json!({"turn":2}));
    assert!(cached(&mut analytics, 1).is_some(), "promote the first entry in LRU order");
    analytics.cache.entries.back_mut().unwrap().fetched = Instant::now() - ttl;
    let next = analytics.fetch_shared(&host, "/analysis", &[("turn_id", "3")], false).unwrap();
    server.join().unwrap();
    assert_eq!(*next, json!({"turn":3}));
    assert!(retired.upgrade().is_none(), "expired payload unnecessarily retained");
    assert!(Arc::ptr_eq(&fresh, &cached(&mut analytics, 2).expect("fresh report evicted")));
    assert!(Arc::ptr_eq(&next, &cached(&mut analytics, 3).unwrap()));
}
