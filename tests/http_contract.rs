#![cfg(feature = "web")]

mod support;

use serde_json::Value;
use support::{TestServer, abort_query, fixture, fixture_bytes, query, request, upload};

fn messages(json: &Value) -> Vec<&str> {
    json["r"]
        .as_array()
        .expect("r is an array")
        .iter()
        .map(|r| r["v"]["message"].as_str().unwrap_or(""))
        .collect()
}

fn assert_active(json: &Value) {
    assert_eq!(json["active"], true, "expected active dataset: {json}");
}

fn generated_core_dataset(count: usize) -> Vec<u8> {
    let mut data = String::new();
    for i in 0..count {
        let hh = (i / 3600) % 24;
        let mm = (i / 60) % 60;
        let ss = i % 60;
        data.push_str(&format!(
            "~INFO~genSvc~p1~t1~2024/01/01 {hh:02}:{mm:02}:{ss:02},000~user{i}~SELECT row {i}~src~x~{i}~s~{i}~@_~\n"
        ));
    }
    data.into_bytes()
}

#[test]
fn upload_and_query_three_formats_with_opaque_ids() {
    let server = TestServer::start(None);
    let port = server.port();

    // Upload header is mandatory.
    let missing_header = request(
        port,
        "POST",
        "/api/upload?name=core_synthetic.out",
        &[],
        Some(&fixture_bytes("core_synthetic.out")),
    );
    assert_eq!(missing_header.status, 403);

    let core_id = upload(
        port,
        "core_synthetic.out",
        &fixture_bytes("core_synthetic.out"),
    );
    let reu_id = upload(
        port,
        "reu_synthetic.out",
        &fixture_bytes("reu_synthetic.out"),
    );
    let plain_id = upload(
        port,
        "plain_synthetic.txt",
        &fixture_bytes("plain_synthetic.txt"),
    );
    assert_ne!(core_id, reu_id);
    assert_ne!(reu_id, plain_id);

    let core = query(port, &[("file", &core_id), ("showTriggers", "true")]).json();
    assert_active(&core);
    assert_eq!(core["t"], 10);
    assert_eq!(core["r"].as_array().unwrap().len(), 10);
    assert!(
        messages(&core)
            .iter()
            .any(|m| m.contains("café ñ 日本語 🚀"))
    );
    assert!(
        messages(&core)
            .iter()
            .any(|m| m.starts_with("BIG:") && m.ends_with('Ω'))
    );
    assert_eq!(
        core["r"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["tr"] == true)
            .count(),
        1,
        "trigger record is flagged"
    );

    let reu = query(port, &[("file", &reu_id), ("showTriggers", "true")]).json();
    assert_active(&reu);
    assert_eq!(reu["t"], 4);
    assert_eq!(reu["r"].as_array().unwrap().len(), 4);
    assert!(
        messages(&reu)
            .iter()
            .any(|m| m.contains("SELECT * FROM users"))
    );
    let select_row = reu["r"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| {
            r["v"]["message"]
                .as_str()
                .unwrap_or("")
                .contains("SELECT * FROM users")
        })
        .expect("select row");
    assert_eq!(select_row["op"], "select");

    let plain = query(port, &[("file", &plain_id)]).json();
    assert_active(&plain);
    assert_eq!(plain["t"], 6);
    assert_eq!(plain["r"].as_array().unwrap().len(), 6);
    assert!(
        plain["r"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["v"].as_object().unwrap().is_empty())
    );

    // A benign ID-looking string that appears as text in the core fixture does not grant access.
    let benign_id = "upload-id-0000000000000000";
    let inactive = query(port, &[("file", benign_id)]).json();
    assert_eq!(inactive["active"], false);
    assert_eq!(inactive["t"], 0);
    assert!(inactive["r"].as_array().unwrap().is_empty());
}

#[test]
fn users_contract_includes_users_from_non_visible_pages() {
    let server = TestServer::start(None);
    let port = server.port();
    let id = upload(
        port,
        "core_synthetic.out",
        &fixture_bytes("core_synthetic.out"),
    );

    let users = query(port, &[("file", &id), ("users", "true")]).json();
    assert_active(&users);
    assert!(users["r"].as_array().unwrap().is_empty());
    assert_eq!(users["t"], 0);
    assert_eq!(users["ut"], 4);
    let names: Vec<&str> = users["u"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["alice", "bob", "carol", "dave"]);

    // Users endpoint is independent of row filters and pagination.
    let filtered_users = query(
        port,
        &[
            ("file", &id),
            ("users", "true"),
            ("level", "NO_SUCH_LEVEL"),
            ("skip", "1"),
            ("limit", "2"),
        ],
    )
    .json();
    assert_active(&filtered_users);
    assert!(filtered_users["r"].as_array().unwrap().is_empty());
    assert_eq!(filtered_users["t"], 0);
    assert_eq!(filtered_users["ut"], 4);
    assert_eq!(filtered_users["u"].as_array().unwrap().len(), 2);

    let big = upload(port, "generated.out", &generated_core_dataset(250));
    let first_page_users = query(
        port,
        &[
            ("file", &big),
            ("users", "true"),
            ("limit", "200"),
            ("skip", "0"),
        ],
    )
    .json();
    let last_page_users = query(
        port,
        &[
            ("file", &big),
            ("users", "true"),
            ("limit", "200"),
            ("skip", "200"),
        ],
    )
    .json();
    assert_eq!(first_page_users["ut"], 250);
    assert_eq!(last_page_users["ut"], 250);
    assert_eq!(first_page_users["u"].as_array().unwrap().len(), 200);
    assert_eq!(last_page_users["u"].as_array().unwrap().len(), 50);
    let all_user_names: Vec<&str> = first_page_users["u"]
        .as_array()
        .unwrap()
        .iter()
        .chain(last_page_users["u"].as_array().unwrap().iter())
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(all_user_names.len(), 250);
    assert!(
        all_user_names.contains(&"user240"),
        "users from non-visible pages are reported by users=true"
    );

    let inactive_users = query(port, &[("file", "unknown-id-12345"), ("users", "true")]).json();
    assert_eq!(inactive_users["active"], false);
    assert_eq!(inactive_users["r"].as_array().unwrap().len(), 0);
    assert_eq!(inactive_users["t"], 0);
    assert_eq!(inactive_users["u"].as_array().unwrap().len(), 0);
    assert_eq!(inactive_users["ut"], 0);
}

#[test]
fn filters_individual_combined_and_user_json_or() {
    let server = TestServer::start(None);
    let port = server.port();
    let id = upload(
        port,
        "core_synthetic.out",
        &fixture_bytes("core_synthetic.out"),
    );

    let cases: &[(&str, &str, usize)] = &[
        ("level", "INFO", 5),
        ("level", "ERROR", 1),
        ("comp", "orderSvc", 4),
        ("proc", "p2", 1),
        ("thread", "t1", 4),
        ("msg", "unicode", 1),
        ("source", "src_big", 1),
        ("line", "50", 1),
        ("sourceC", "srcC_big", 1),
        ("lineC", "51", 1),
    ];
    for (key, value, expected) in cases {
        let json = query(port, &[("file", &id), (key, value)]).json();
        assert_active(&json);
        assert_eq!(json["t"], *expected, "filter {key}={value}");
        assert_eq!(json["r"].as_array().unwrap().len(), *expected);
    }

    let combined = query(
        port,
        &[
            ("file", &id),
            ("comp", "orderSvc"),
            ("user", "bob"),
            ("msg", "out of order"),
        ],
    )
    .json();
    assert_eq!(combined["t"], 1);
    assert_eq!(messages(&combined), vec!["out of order earlier timestamp"]);

    // userJson: exact-match JSON array with OR semantics, takes precedence over user CSV.
    let or_users = query(port, &[("file", &id), ("userJson", "[\"alice\",\"bob\"]")]).json();
    assert_eq!(or_users["t"], 5);

    let exact_case = query(port, &[("file", &id), ("userJson", "[\"Alice\",\"bob\"]")]).json();
    assert_eq!(exact_case["t"], 2);

    let priority = query(
        port,
        &[
            ("file", &id),
            ("user", "carol"),
            ("userJson", "[\"alice\"]"),
        ],
    )
    .json();
    assert_eq!(priority["t"], 3);
    assert!(
        messages(&priority)
            .iter()
            .all(|m| !m.contains("trigger entry") && !m.contains("no timestamp record"))
    );

    let bad_json = query(port, &[("file", &id), ("userJson", "[1,2]")]);
    assert_eq!(bad_json.status, 400);
}

#[test]
fn dates_inclusive_out_of_order_and_undated_records() {
    let server = TestServer::start(None);
    let port = server.port();
    let id = upload(
        port,
        "core_synthetic.out",
        &fixture_bytes("core_synthetic.out"),
    );

    let all = query(port, &[("file", &id), ("showTriggers", "true")]).json();
    assert_eq!(all["t"], 10);
    let all_msgs = messages(&all);
    assert_eq!(all_msgs.len(), 10);
    // Records are newest-first by reverse read order (not re-sorted by timestamp),
    // with undated records placed at the end.
    assert!(
        all_msgs
            .iter()
            .position(|m| *m == "out of order earlier timestamp")
            .unwrap()
            < all_msgs
                .iter()
                .position(|m| *m == "SELECT * FROM orders WHERE id=1")
                .unwrap()
    );
    assert_eq!(all_msgs.last(), Some(&"no timestamp record"));

    let undated = query(port, &[("file", &id), ("msg", "no timestamp")]).json();
    assert_eq!(undated["t"], 1);
    assert_eq!(messages(&undated), vec!["no timestamp record"]);

    let range = query(
        port,
        &[
            ("file", &id),
            ("showTriggers", "true"),
            ("dateFrom", "2024-01-01T08:30:00"),
            ("dateTo", "2024-01-01T09:00:10"),
        ],
    )
    .json();
    assert_eq!(range["t"], 4, "both date bounds are inclusive");
    let range_msgs = messages(&range);
    assert!(range_msgs.contains(&"out of order earlier timestamp"));
    assert!(range_msgs.contains(&"SELECT * FROM orders WHERE id=1"));
    assert!(range_msgs.contains(&"Unicode message café ñ 日本語 🚀"));
    assert!(range_msgs.contains(&"ERROR: <note lang=\"es\">multiline\nxml text</note>"));

    let exact = query(
        port,
        &[
            ("file", &id),
            ("showTriggers", "true"),
            ("dateFrom", "2024-01-01T09:00:00"),
            ("dateTo", "2024-01-01T09:00:00"),
        ],
    )
    .json();
    assert_eq!(exact["t"], 1);
    assert_eq!(messages(&exact), vec!["SELECT * FROM orders WHERE id=1"]);

    let dated_only = query(
        port,
        &[
            ("file", &id),
            ("showTriggers", "true"),
            ("dateFrom", "2024-01-01T00:00:00"),
        ],
    )
    .json();
    assert!(
        !messages(&dated_only).contains(&"no timestamp record"),
        "date filter excludes undated records"
    );
}

#[test]
fn pagination_stable_with_default_and_max_limit() {
    let server = TestServer::start(None);
    let port = server.port();
    let id = upload(port, "generated.out", &generated_core_dataset(250));

    let default_page = query(port, &[("file", &id)]).json();
    assert_active(&default_page);
    assert_eq!(default_page["t"], 250);
    assert_eq!(
        default_page["r"].as_array().unwrap().len(),
        100,
        "default limit 100"
    );

    let clamped = query(port, &[("file", &id), ("limit", "9999")]).json();
    assert_eq!(clamped["t"], 250);
    assert_eq!(clamped["r"].as_array().unwrap().len(), 200, "max limit 200");

    let p1 = query(port, &[("file", &id), ("limit", "200"), ("skip", "0")]).json();
    let p2 = query(port, &[("file", &id), ("limit", "200"), ("skip", "200")]).json();
    let p1_again = query(port, &[("file", &id), ("limit", "200"), ("skip", "0")]).json();
    assert_eq!(
        p1["r"], p1_again["r"],
        "pagination is stable across repeated calls"
    );
    assert_eq!(p1["r"].as_array().unwrap().len(), 200);
    assert_eq!(p2["r"].as_array().unwrap().len(), 50);

    let mut seen = std::collections::HashSet::new();
    for page in [&p1, &p2] {
        for msg in messages(page) {
            assert!(
                seen.insert(msg.to_owned()),
                "no duplicate rows across pages: {msg}"
            );
        }
    }
    assert_eq!(seen.len(), 250);
    assert_eq!(p1["t"], 250);
    assert_eq!(p2["t"], 250);
}

#[test]
fn explicit_default_file_and_cross_instance_unauthorized_ids() {
    let default_path = fixture("core_synthetic.out").display().to_string();
    let first = TestServer::start(Some(default_path.clone()));
    let second = TestServer::start(None);

    let from_default = query(first.port(), &[]).json();
    assert_active(&from_default);
    assert_eq!(from_default["t"], 9, "default file hides trigger record");
    assert!(
        messages(&from_default)
            .iter()
            .any(|m| m.contains("café ñ 日本語 🚀"))
    );

    let default_users = query(first.port(), &[("users", "true")]).json();
    assert_active(&default_users);
    assert_eq!(default_users["ut"], 4);

    // An ID issued by another server instance is opaque and unauthorized here.
    let foreign_id = upload(
        second.port(),
        "reu_synthetic.out",
        &fixture_bytes("reu_synthetic.out"),
    );
    let foreign = query(first.port(), &[("file", &foreign_id)]).json();
    assert_eq!(foreign["active"], false);
    assert_eq!(foreign["t"], 0);
    assert!(foreign["r"].as_array().unwrap().is_empty());

    let unknown = query(first.port(), &[("file", "benign-unknown-id")]).json();
    assert_eq!(unknown["active"], false);
    assert_eq!(unknown["t"], 0);
}

#[test]
fn concurrent_requests_and_controlled_cancellation() {
    let server = TestServer::start(None);
    let port = server.port();
    let id = upload(port, "generated.out", &generated_core_dataset(250));

    let handles: Vec<_> = (0..6)
        .map(|i| {
            let id = id.clone();
            std::thread::spawn(move || {
                let skip = (i * 20).to_string();
                let json = query(port, &[("file", &id), ("limit", "20"), ("skip", &skip)]).json();
                assert_active(&json);
                assert_eq!(json["t"], 250);
                assert_eq!(json["r"].as_array().unwrap().len(), 20);
                for row in json["r"].as_array().unwrap() {
                    assert_eq!(row["v"]["component"], "genSvc");
                }
            })
        })
        .collect();
    for h in handles {
        h.join().expect("concurrent query thread did not panic");
    }

    // Controlled cancellation: send query requests and drop the connection before reading.
    for _ in 0..3 {
        abort_query(port, &format!("/api/query?file={id}&limit=200"));
    }

    let after = query(port, &[("file", &id), ("limit", "5")]).json();
    assert_active(&after);
    assert_eq!(after["t"], 250);
    assert_eq!(after["r"].as_array().unwrap().len(), 5);

    let root = request(port, "GET", "/", &[], None);
    assert_eq!(root.status, 200);
    assert!(root.header("content-security-policy").is_some());
}

#[test]
fn csp_forbids_inline_js_and_log_text_is_returned_unchanged() {
    let server = TestServer::start(None);
    let port = server.port();

    let root = request(port, "GET", "/", &[], None);
    assert_eq!(root.status, 200);
    let csp = root.header("content-security-policy").expect("CSP header");
    assert!(csp.contains("script-src 'self'"), "CSP: {csp}");
    assert!(
        !csp.contains("script-src 'self' 'unsafe-inline'"),
        "CSP must not allow inline JS: {csp}"
    );
    assert_eq!(root.header("x-content-type-options"), Some("nosniff"));

    let root_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let html = std::fs::read_to_string(root_dir.join("static/index.html"))
        .expect("read static/index.html");
    assert!(
        !html.contains("<script>") && !html.contains("<script type=\"text/javascript\">"),
        "no inline script blocks in HTML"
    );
    assert!(!html.contains("javascript:"), "no javascript: URLs");
    assert!(
        std::fs::read_to_string(root_dir.join("static/api.js"))
            .expect("read static/api.js")
            .contains("X-Potatolog-Upload"),
        "api.js sends the upload header"
    );
    let tauri_conf = std::fs::read_to_string(root_dir.join("src-tauri/tauri.conf.json"))
        .expect("read tauri.conf.json");
    assert!(
        !tauri_conf.contains("script-src 'self' 'unsafe-inline'"),
        "desktop CSP must not allow inline JS"
    );

    // Log text with benign markup/quotes is JSON data, not HTML.
    let plain = b"<b>benign</b> &amp; \"quoted\" 'single' <note>text</note>\n";
    let id = upload(port, "data_synthetic.txt", plain);
    let json = query(port, &[("file", &id)]).json();
    assert_active(&json);
    assert_eq!(json["t"], 1);
    assert_eq!(
        json["r"][0]["v"].as_object().unwrap().len(),
        0,
        "plain text has no view variables"
    );
    assert_eq!(
        json["r"][0]["text"].as_str().unwrap().trim_end().as_bytes(),
        plain.strip_suffix(b"\n").unwrap()
    );

    let core_id = upload(
        port,
        "core_synthetic.out",
        &fixture_bytes("core_synthetic.out"),
    );
    let core = query(port, &[("file", &core_id), ("msg", "ERROR")]).json();
    assert_eq!(
        core["r"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|row| row["v"]["message"].as_str())
            .collect::<Vec<_>>(),
        vec!["ERROR: <note lang=\"es\">multiline\nxml text</note>"],
        "message text with benign markup preserved verbatim"
    );
    assert!(core["r"].as_array().unwrap().iter().any(|row| {
        row["text"]
            .as_str()
            .is_some_and(|text| text.contains("incomplete record"))
    }));
}
