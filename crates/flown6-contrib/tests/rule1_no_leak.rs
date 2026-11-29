//! Rule 1: the image does not leave the process. A mock agent calls every MCP tool; the
//! whole payload a model would see is checked byte by byte against a blocklist built from the
//! image's contents.

mod common;

use common::*;
use flown6_contrib::mcp::{Server, TOOL_NAMES};
use flown6_contrib::tools::ToolContext;
use serde_json::json;

fn rpc(
    server: &mut Server<std::io::Empty, Vec<u8>>,
    id: u64,
    method: &str,
    params: serde_json::Value,
) -> serde_json::Value {
    server
        .handle(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
        .expect("response")
}

#[test]
fn no_tool_payload_contains_image_content() {
    let tmp = image_with_pii();
    let image = tmp.path().join("image");
    let st = staging_with_reference(tmp.path(), &image);
    let ctx = ToolContext::new(
        Some(image.clone()),
        Some(catalog()),
        st.clone(),
        Some(tmp.path().join("truth")),
    );
    let mut server = Server::new(ctx, std::io::empty(), Vec::new());
    let mut payload: Vec<u8> = Vec::new();
    let mut push = |v: &serde_json::Value| payload.extend(serde_json::to_vec(v).expect("json"));

    let init = rpc(
        &mut server,
        1,
        "initialize",
        json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "mock", "version": "0"}}),
    );
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    let list = rpc(&mut server, 2, "tools/list", json!({}));
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(names, TOOL_NAMES, "exactly the tools from section 9");
    push(&list);

    let yaml = std::fs::read_to_string(reference_yaml()).expect("yaml");
    let calls = vec![
        ("flown6_run_report", json!({})),
        ("flown6_list_files", json!({})),
        ("flown6_list_files", json!({"package": "org.secret.app"})),
        ("flown6_inspect", json!({"package": "org.secret.app"})),
        ("flown6_inspect", json!({"file": DB})),
        ("flown6_sample", json!({"file": DB, "n": 20})),
        (
            "flown6_sample",
            json!({"file": "data/data/org.secret.app/databases/contacts.db"}),
        ),
        (
            "flown6_sample",
            json!({"file": "data/data/org.secret.app/shared_prefs/account.xml"}),
        ),
        (
            "flown6_sample",
            json!({"file": "data/data/org.secret.app/state.json"}),
        ),
        ("flown6_findings", json!({"package": "com.example.chat"})),
        ("flown6_write_description", json!({"yaml": yaml})),
        (
            "flown6_synthesize_fixture",
            json!({"file": DB, "package": "com.example.chat", "app_version": "14.3.2"}),
        ),
        ("flown6_validate", json!({})),
        (
            "flown6_ask_truth",
            json!({"question": "What did the first message say?"}),
        ),
        ("flown6_truth_extract", json!({})),
        ("flown6_share_package", json!({"level": 1})),
        ("flown6_share_package", json!({"level": 2})),
    ];
    for (i, (name, args)) in calls.into_iter().enumerate() {
        let r = rpc(
            &mut server,
            10 + i as u64,
            "tools/call",
            json!({"name": name, "arguments": args}),
        );
        assert!(r.get("result").is_some(), "{name}: {r}");
        if name != "flown6_truth_extract" && name != "flown6_ask_truth" {
            assert_eq!(
                r["result"]["isError"], false,
                "{name}: {}",
                r["result"]["content"][0]["text"]
            );
        }
        push(&r);
    }
    // Synthesis and validation against staging/ worked.
    let v = rpc(
        &mut server,
        99,
        "tools/call",
        json!({"name": "flown6_validate", "arguments": {}}),
    );
    assert_eq!(
        v["result"]["structuredContent"]["passed"], true,
        "{}",
        v["result"]["content"][0]["text"]
    );

    // Blocklist: cell contents and blobs from the image, except strings that legitimately occur as a
    // file name or in the description file.
    let paths: String = walk(&image)
        .iter()
        // With `/`: the payload names files that way on Windows too.
        .map(|p| p.display().to_string().replace('\\', "/"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut checked = 0;
    for needle in blocklist(&image) {
        let s = String::from_utf8_lossy(&needle).to_string();
        if paths.contains(&s) || yaml.contains(&s) {
            continue;
        }
        checked += 1;
        assert!(
            !contains(&payload, &needle),
            "content from the image in the tool payload: {s:?}"
        );
        // Also JSON-escaped (e.g. umlauts or quotes).
        let escaped = serde_json::to_string(&s).expect("esc");
        assert!(
            !contains(&payload, escaped.trim_matches('"').as_bytes()),
            "escaped: {s:?}"
        );
    }
    assert!(checked >= 15, "blocklist too small ({checked})");
    // Blobs: at most an 8-byte head as hex, never more.
    assert!(!contains(&payload, b"ffd8ffe000104a4649460001"));
}

#[test]
fn unknown_tools_and_methods_are_rejected() {
    let tmp = image_with_pii();
    let st = flown6_contrib::staging::Staging::open(&tmp.path().join("staging")).expect("st");
    let ctx = ToolContext::new(Some(tmp.path().join("image")), Some(catalog()), st, None);
    let mut server = Server::new(ctx, std::io::empty(), Vec::new());
    for bad in ["bash", "read_file", "flown6_git_push", "afp_inspect"] {
        let r = rpc(
            &mut server,
            1,
            "tools/call",
            json!({"name": bad, "arguments": {}}),
        );
        assert_eq!(r["error"]["code"], -32602, "{bad}");
    }
    let r = rpc(
        &mut server,
        2,
        "resources/read",
        json!({"uri": "file:///etc/passwd"}),
    );
    assert_eq!(r["error"]["code"], -32601);
    // Notifications without id get no response.
    assert!(
        server
            .handle(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .is_none()
    );
}

#[test]
fn write_description_rejects_path_traversal() {
    let tmp = tempfile::tempdir().expect("tmp");
    let st = flown6_contrib::staging::Staging::open(&tmp.path().join("staging")).expect("st");
    let ctx = ToolContext::new(None, Some(catalog()), st, None);
    let mut server = Server::new(ctx, std::io::empty(), Vec::new());
    let yaml = std::fs::read_to_string(reference_yaml()).expect("yaml");
    for path in [
        "../../etc/cron.d/x.yaml",
        "/tmp/x.yaml",
        "descriptions/../../../x.yaml",
        "fixtures/com.example.chat/x.yaml",
        "descriptions/android/com.example.chat/../../../../x.yaml",
    ] {
        let r = rpc(
            &mut server,
            1,
            "tools/call",
            json!({"name": "flown6_write_description", "arguments": {"yaml": yaml, "path": path}}),
        );
        assert_eq!(r["result"]["isError"], true, "{path}");
    }
    let evil = yaml.replace(
        "id: android/com.example.chat/messages",
        "id: android/../../../../tmp/pwned",
    );
    let r = rpc(
        &mut server,
        2,
        "tools/call",
        json!({"name": "flown6_write_description", "arguments": {"yaml": evil}}),
    );
    assert_eq!(r["result"]["isError"], true);
    assert!(!std::path::Path::new("/tmp/pwned.yaml").exists());
    let ok = rpc(
        &mut server,
        3,
        "tools/call",
        json!({"name": "flown6_write_description", "arguments": {"yaml": yaml, "path": "descriptions/android/com.example.chat/messages.yaml"}}),
    );
    assert_eq!(ok["result"]["isError"], false);
    let files = walk(&tmp.path().join("staging"));
    assert!(
        files
            .iter()
            .all(|f| f.starts_with(tmp.path().join("staging")))
    );
}

#[test]
fn findings_package_cannot_leave_the_catalog() {
    // A directory outside the catalog with a JSONL file whose content a parse error
    // would quote (`invalid type: string "…"`).
    let tmp = tempfile::tempdir().expect("tmp");
    let outside = tmp.path().join("fall");
    std::fs::create_dir_all(&outside).expect("mkdir");
    std::fs::write(
        outside.join("notizen.jsonl"),
        "\"GEHEIME-FALLNOTIZ-4711\"\n",
    )
    .expect("w");
    let st = flown6_contrib::staging::Staging::open(&tmp.path().join("staging")).expect("st");
    // Catalog with a findings directory per platform (that is where `package` is appended).
    let cat = tmp.path().join("catalog");
    let own = cat.join("findings/android/com.example.chat");
    std::fs::create_dir_all(&own).expect("mkdir");
    std::fs::write(own.join("1.jsonl"), "").expect("w");
    let ctx = ToolContext::new(None, Some(cat), st, None);
    let mut server = Server::new(ctx, std::io::empty(), Vec::new());
    let abs = outside.display().to_string();
    for package in [abs.as_str(), "../../../fall", "a/b", "..", ""] {
        let r = rpc(
            &mut server,
            1,
            "tools/call",
            json!({"name": "flown6_findings", "arguments": {"package": package}}),
        );
        assert_eq!(r["result"]["isError"], true, "{package}: {r}");
        assert!(!r.to_string().contains("GEHEIME-FALLNOTIZ"), "{r}");
    }
    let ok = rpc(
        &mut server,
        2,
        "tools/call",
        json!({"name": "flown6_findings", "arguments": {"package": "com.example.chat"}}),
    );
    assert_eq!(ok["result"]["isError"], false, "{ok}");
}

#[test]
fn ask_truth_never_invents_answers() {
    let tmp = tempfile::tempdir().expect("tmp");
    let st = flown6_contrib::staging::Staging::open(&tmp.path().join("staging")).expect("st");
    // Client with elicitation: the answer comes from the "user" via the server's stdin.
    let answer = json!({"jsonrpc": "2.0", "id": "flown6-elicit-1", "result": {"action": "accept", "content": {"answer": "14:03 hallo an Max"}}});
    let input = std::io::Cursor::new(format!("{answer}\n").into_bytes());
    let ctx = ToolContext::new(None, None, st.clone(), None);
    let mut server = Server::new(ctx, input, Vec::new());
    server.handle(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"capabilities": {"elicitation": {}}}}));
    let r = server
        .call("flown6_ask_truth", &json!({"question": "Wann?"}))
        .expect("ask");
    assert_eq!(r["status"], "answered");
    assert_eq!(r["answer"], "14:03 hallo an Max");
    let saved = std::fs::read_to_string(st.private().join("answers.jsonl")).expect("saved");
    assert!(saved.contains("14:03 hallo an Max"));
    // Without elicitation: question to the host, no answer.
    let st2 = flown6_contrib::staging::Staging::open(&tmp.path().join("s2")).expect("st");
    let mut s2 = Server::new(
        ToolContext::new(None, None, st2, None),
        std::io::empty(),
        Vec::new(),
    );
    let r = s2
        .call("flown6_ask_truth", &json!({"question": "Wann?"}))
        .expect("ask");
    assert_eq!(r["status"], "ask_user");
    assert!(r.get("answer").is_none());
}
