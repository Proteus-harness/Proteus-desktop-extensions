//! The real process preserves scoped source revisions and releases closed views.
use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn real_process_routes_fences_updates_source_and_reopens_a_closed_view() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_markdown-render"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    writeln!(input, "{}", json!({"type":"hello","protocol":1,"workspace":"/fixture","features":["surfaces.content.v1","widgets.rich_text.v1","widgets.rich_text.inlines.v1","widgets.content.v1","widgets.code_embedded.v1"]})).unwrap();
    for (revision, source) in [
        (1, "# Первый\n\n```mermaid\nА-->Б\n```\n"),
        (2, "# Второй\n\n```mermaid\nА-->В\n```\n"),
        (
            3,
            "### Формула\n\n$$\n\\frac{\\text{кофе}}{1 + \\text{количество багов}}\n$$\n",
        ),
        (4, "### Формула\n\n$$\n\\frac{\\text{кофе}}{"),
        (
            5,
            "Пишешь:\n\n```md\n| Игрок | Монеты |\n|---|---|\n| Аня | 100 |\n```\n\nПолучаешь:\n\n| Игрок | Монеты |\n|---|---|\n| Аня | 100 |\n",
        ),
        (
            6,
            "````markdown\n```mermaid\nA-->B\n```\n````\n\n````text/markdown\n```mermaid\nB-->C\n```\n````\n",
        ),
        (7, "Энергия **$E=mc^2$** и `$literal$`."),
        (8, "Price $100 then **$x$** and $y$."),
    ] {
        writeln!(input, "{}", json!({"type":"render","context":"scope-one","surface":"content","view":"opaque","session_dir":"/session-one",
            "content":{"language":"text/markdown","source":source,"source_revision":revision,"context":{"languages":["mermaid","latex","md","markdown","text/markdown"]}}})).unwrap();
    }
    writeln!(
        input,
        "{}",
        json!({"type":"close","context":"scope-one","session_dir":"/session-one","view":"opaque"})
    )
    .unwrap();
    writeln!(input, "{}", json!({"type":"render","context":"scope-two","surface":"content","view":"opaque","session_dir":"/session-two",
        "content":{"language":"text/markdown","source":"Заново","source_revision":1,"context":{"languages":[]}}})).unwrap();
    drop(input);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let messages = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(messages.len(), 9, "{messages:?}");
    assert_eq!(messages[0]["source_revision"], 1);
    assert_eq!(messages[1]["source_revision"], 2);
    assert_eq!(messages[0]["root"]["children"][1]["source"], "А-->Б\n");
    assert_eq!(messages[1]["root"]["children"][1]["source"], "А-->В\n");
    assert_eq!(
        messages[0]["root"]["children"][1]["id"],
        messages[1]["root"]["children"][1]["id"]
    );
    assert_eq!(messages[2]["source_revision"], 3);
    assert_eq!(messages[2]["root"]["children"][1]["language"], "latex");
    assert_eq!(
        messages[2]["root"]["children"][1]["source"],
        "\\frac{\\text{кофе}}{1 + \\text{количество багов}}\n"
    );
    assert_eq!(messages[3]["source_revision"], 4);
    assert!(
        messages[3]["root"]["children"]
            .as_array()
            .unwrap()
            .iter()
            .all(|node| node["type"] != "content")
    );
    assert!(
        messages[3]["root"]["children"][0]["html"]
            .as_str()
            .unwrap()
            .contains("$$")
    );
    let tutorial = messages[4]["root"]["children"].as_array().unwrap();
    assert_eq!(tutorial[1]["type"], "code");
    assert_eq!(tutorial[1]["language"], "md");
    assert_eq!(
        tutorial[1]["text"],
        "| Игрок | Монеты |\n|---|---|\n| Аня | 100 |\n"
    );
    assert_eq!(
        tutorial
            .iter()
            .filter_map(|node| node["html"].as_str())
            .map(|html| html.matches("<table>").count())
            .sum::<usize>(),
        1
    );
    assert!(tutorial.iter().all(|node| node["type"] != "content"));
    let nested = messages[5]["root"]["children"].as_array().unwrap();
    assert_eq!(nested[0]["type"], "code");
    assert_eq!(nested[0]["text"], "```mermaid\nA-->B\n```\n");
    assert_eq!(nested[1]["type"], "code");
    assert_eq!(nested[1]["language"], "text/markdown");
    assert_eq!(nested[1]["text"], "```mermaid\nB-->C\n```\n");
    assert!(nested.iter().all(|node| node["type"] != "content"));
    assert_eq!(messages[6]["source_revision"], 7);
    let inline = &messages[6]["root"]["children"][0];
    assert_eq!(inline["inlines"][0]["source"], "E=mc^2");
    assert_eq!(inline["inlines"][0]["language"], "latex");
    assert_eq!(inline["inlines"].as_array().unwrap().len(), 1);
    assert!(
        inline["html"]
            .as_str()
            .unwrap()
            .contains("<strong><span data-content=\"inline-0\">$E=mc^2$</span></strong>")
    );
    assert_eq!(messages[7]["source_revision"], 8);
    let currency = &messages[7]["root"]["children"][0];
    assert_eq!(currency["inlines"][0]["source"], "x");
    assert_eq!(currency["inlines"][1]["source"], "y");
    assert_eq!(currency["inlines"].as_array().unwrap().len(), 2);
    assert!(
        currency["html"]
            .as_str()
            .unwrap()
            .contains("Price $100 then <strong><span")
    );
    assert_eq!(messages[8]["session_dir"], "/session-two");
    assert_eq!(messages[8]["root"]["children"][0]["html"], "<p>Заново</p>");
}

#[test]
fn repeated_fenced_document_still_acknowledges_sdk_refreshes_and_current_revisions() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_markdown-render"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let source = "# Привет 🦀\r\n\r\n[docs][api]\r\n\r\n[api]: https://example.com\r\n\r\n```rust\r\nx\r\n```\r\n\r\nTail";
    writeln!(input, "{}", json!({"type":"hello","protocol":1,"workspace":"/fixture","features":["surfaces.content.v1","widgets.rich_text.v1","widgets.rich_text.inlines.v1","widgets.content.v1","widgets.code_embedded.v1"]})).unwrap();
    for revision in [1, 2] {
        writeln!(input, "{}", json!({"type":"render","context":"scope-one","surface":"content","view":"prose","session_dir":"/session-one",
            "content":{"language":"text/markdown","source":source,"source_revision":revision,"context":{"languages":["mermaid"]}}})).unwrap();
        if revision == 1 {
            // The SDK refreshes retained views even without another content
            // request; this path is independent of the client's no-op gate.
            writeln!(
                input,
                "{}",
                json!({"type":"session_update","context":"scope-one","session_dir":"/session-one",
                "update":{"type":"state","state":{}}})
            )
            .unwrap();
        }
    }
    writeln!(
        input,
        "{}",
        json!({"type":"close","context":"scope-one","session_dir":"/session-one","view":"prose"})
    )
    .unwrap();
    writeln!(input, "{}", json!({"type":"render","context":"scope-two","surface":"content","view":"prose","session_dir":"/session-two",
        "content":{"language":"text/markdown","source":source,"source_revision":1,"context":{"languages":[]}}})).unwrap();
    drop(input);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let messages = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(messages.len(), 4, "{messages:?}");
    for (message, revision) in messages.iter().zip([1, 1, 2, 1]) {
        assert_eq!(message["type"], "view");
        assert_eq!(message["source_revision"], revision);
        assert_eq!(message["root"], messages[0]["root"]);
        assert_eq!(message["root"]["children"][0]["id"], "prose-0");
        assert_eq!(message["root"]["children"][1]["type"], "code");
        assert_eq!(message["root"]["children"][1]["text"], "x\r\n");
    }
    for message in &messages[..3] {
        assert_eq!(message["session_dir"], "/session-one");
    }
    assert_eq!(messages[3]["session_dir"], "/session-two");
}

#[test]
fn real_process_plain_messages_keep_literal_source_and_only_add_url_links() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_markdown-render"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    writeln!(input, "{}", json!({"type":"hello","protocol":1,"workspace":"/fixture","features":["surfaces.content.v1","widgets.rich_text.v1","widgets.rich_text.inlines.v1","widgets.content.v1","widgets.code_embedded.v1"]})).unwrap();
    let log = "compiler: ordinary line 🦀\n".repeat(512);
    let source = format!(
        "  **literal** `code` <img src=x>\n{log}[site](https://example.com/a?q=1&b=2)\r\n{log}http://example.net/α.  "
    );
    writeln!(input, "{}", json!({"type":"render","context":"plain-scope","surface":"content","view":"user-1","session_dir":"/fixture-session","content":{"language":"text/plain","source":source,"source_revision":17,"context":{"languages":["latex"]}}})).unwrap();
    drop(input);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let messages = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert_eq!(messages[0]["source_revision"], 17);
    let root = &messages[0]["root"];
    assert_eq!(root["type"], "rich_text");
    let html = root["html"].as_str().unwrap();
    assert!(html.starts_with(
        "<div style=\"white-space: pre-wrap\">  **literal** `code` &lt;img src=x&gt;\n"
    ));
    assert!(html.contains(&format!("{log}[site](")));
    assert!(html.contains(
        "<a href=\"https://example.com/a?q=1&amp;b=2\">https://example.com/a?q=1&amp;b=2</a>"
    ));
    assert!(html.contains(&format!("</a>)\r\n{log}")));
    assert!(html.ends_with(
        "<a href=\"http://example.net/α\">http://example.net/α</a>.  </div>"
    ));
    assert!(!html.contains("<strong>"));
    assert!(!html.contains("<code>"));
    assert!(!html.contains("<img "));
}

#[test]
fn real_process_updates_a_multiline_reference_without_replacing_the_code_widget() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_markdown-render"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut input = child.stdin.take().unwrap();
        writeln!(input, "{}", json!({"type":"hello","protocol":1})).unwrap();
        let draft = "Guide [page][Documentation for\n this feature].\n\n~~~rust\nx\n~~~\n";
        let finished =
            format!("{draft}\n[Documentation for\n this feature]: https://example.com/docs\n");
        for (view, revision, source) in [
            ("stream", 1, draft),
            ("stream", 2, finished.as_str()),
            ("cold", 1, finished.as_str()),
        ] {
            writeln!(input, "{}", json!({"type":"render","context":"window","surface":"content","view":view,
                "session_dir":"/chat","content":{"language":"text/markdown","source":source,"source_revision":revision}})).unwrap();
        }
    }
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let messages = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(messages.len(), 3, "{messages:?}");
    assert_eq!(messages[1]["source_revision"], 2);
    let root = &messages[1]["root"];
    let html = root["children"][0]["html"].as_str().unwrap();
    assert!(
        html.contains("<a href=\"https://example.com/docs\">page</a>"),
        "{html}"
    );
    assert_eq!(root["children"][1], messages[0]["root"]["children"][1]);
    assert_eq!(*root, messages[2]["root"]);
}

#[test]
fn closing_a_large_content_wave_preserves_a_live_fence_and_allows_reopen() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_markdown-render"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let writer = std::thread::spawn(move || {
        let mut send = |frame: Value| writeln!(input, "{frame}").unwrap();
        send(json!({"type":"hello","protocol":1,"features":["surfaces.content.v1"]}));
        let render = |view: &str, revision, source: &str| {
            json!({"type":"render","context":"window","view":view,"surface":"content",
                "session_dir":"/chat","content":{"language":"text/markdown",
                    "source":source,"source_revision":revision,"context":{"languages":["mermaid"]}}})
        };
        let source = "Live\n\n```mermaid\nA-->B\n```\n";
        send(render("resident", 1, source));
        for n in 0..512 {
            send(render(&format!("row-{n}"), 1, "Temporary"));
        }
        for n in 0..512 {
            send(json!({"type":"close","view":format!("row-{n}")}));
        }
        send(render("resident", 2, source));
        send(render("row-0", 2, "Reopened"));
    });
    let output = child.wait_with_output().unwrap();
    writer.join().unwrap();
    assert!(output.status.success());
    let frames = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(frames.len(), 515);
    assert_eq!(frames[0]["root"], frames[513]["root"]);
    assert_eq!(frames[513]["source_revision"], 2);
    assert_eq!(frames[514]["view"], "row-0");
    assert!(frames[514].to_string().contains("Reopened"));
}
