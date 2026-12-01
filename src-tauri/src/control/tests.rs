use std::sync::Arc;

use axum::routing::post;
use axum::Router;
use serde_json::{json, Value};

use super::methods::{
    check_destructive, check_local_path, filter_lines, gate_confirm, merge_settings, parse_fields,
    prune_tree, redact, scrub, valid_log_date,
};
use super::{guarded, Auth, Ops, MAX_BODY};

const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// The real guard in front of a route that just says yes, on a real socket.
async fn serve() -> (u16, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let app = guarded(
        Arc::new(Auth::new(port, TOKEN)),
        // Takes the body, like the real route, so the size limit applies.
        Router::new().route(
            "/rpc",
            post(|body: String| async move { body.len().to_string() }),
        ),
    );
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (port, task)
}

async fn post_rpc(
    port: u16,
    configure: impl FnOnce(reqwest::RequestBuilder) -> reqwest::RequestBuilder,
) -> reqwest::StatusCode {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let req = client
        .post(format!("http://127.0.0.1:{port}/rpc"))
        .header("content-type", "application/json")
        .body("{}");
    configure(req).send().await.unwrap().status()
}

#[tokio::test]
async fn the_right_token_on_the_loopback_host_is_served() {
    let (port, task) = serve().await;
    let status = post_rpc(port, |r| r.bearer_auth(TOKEN)).await;
    assert_eq!(status, 200);
    task.abort();
}

#[tokio::test]
async fn no_token_or_a_wrong_token_is_refused() {
    let (port, task) = serve().await;
    assert_eq!(post_rpc(port, |r| r).await, 401);
    assert_eq!(post_rpc(port, |r| r.bearer_auth("nope")).await, 401);
    // Same length, one character off.
    let near = format!("{}0", &TOKEN[..TOKEN.len() - 1]);
    assert_eq!(post_rpc(port, |r| r.bearer_auth(near)).await, 401);
    // Only the Bearer scheme counts.
    assert_eq!(
        post_rpc(port, |r| r.header("authorization", TOKEN)).await,
        401
    );
    task.abort();
}

#[tokio::test]
async fn a_browser_request_is_refused_even_with_the_token() {
    let (port, task) = serve().await;
    let status = post_rpc(port, |r| {
        r.bearer_auth(TOKEN)
            .header("origin", "https://evil.example")
    })
    .await;
    assert_eq!(status, 403);
    task.abort();
}

#[tokio::test]
async fn a_rebound_host_name_is_refused_even_with_the_token() {
    let (port, task) = serve().await;
    let status = post_rpc(port, |r| {
        r.bearer_auth(TOKEN).header("host", "evil.example")
    })
    .await;
    assert_eq!(status, 403);
    // The right name on the wrong port is somebody else's server.
    let status = post_rpc(port, |r| {
        r.bearer_auth(TOKEN)
            .header("host", format!("127.0.0.1:{}", port.wrapping_add(1)))
    })
    .await;
    assert_eq!(status, 403);
    // localhost is fine: it is the same machine.
    let status = post_rpc(port, |r| {
        r.bearer_auth(TOKEN)
            .header("host", format!("LocalHost:{port}"))
    })
    .await;
    assert_eq!(status, 200);
    task.abort();
}

#[tokio::test]
async fn an_oversized_body_is_refused() {
    let (port, task) = serve().await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let status = client
        .post(format!("http://127.0.0.1:{port}/rpc"))
        .bearer_auth(TOKEN)
        .header("content-type", "application/json")
        .body(vec![b'x'; MAX_BODY + 1024])
        .send()
        .await
        .map(|r| r.status().as_u16());
    // The server may close the connection instead of answering; both are a refusal.
    assert!(matches!(status, Ok(413) | Err(_)), "{status:?}");
    task.abort();
}

#[test]
fn destructive_steps_need_both_the_switch_and_a_confirm() {
    let yes = json!({ "confirm": true });
    let no = json!({});
    assert!(
        check_destructive(false, &yes, "delete").is_err(),
        "switch off"
    );
    assert!(
        check_destructive(true, &no, "delete").is_err(),
        "no confirm"
    );
    assert!(check_destructive(true, &json!({ "confirm": "true" }), "delete").is_err());
    assert!(check_destructive(true, &yes, "delete").is_ok());
    // The refusal tells the model to go to the user, not to try again.
    let err = check_destructive(false, &yes, "delete").unwrap_err();
    assert!(err.contains("Allow destructive actions"));
    assert!(gate_confirm(&no, "x").is_err());
    assert!(gate_confirm(&yes, "x").is_ok());
}

#[test]
fn settings_merge_changes_only_what_was_named() {
    let current = json!({ "file_concurrency": 4, "temp_dir": "", "proxy_host": "" });
    let changes = json!({ "file_concurrency": 8 });
    let merged = merge_settings(&current, changes.as_object().unwrap()).unwrap();
    assert_eq!(merged["file_concurrency"], 8);
    assert_eq!(merged["temp_dir"], "");
}

#[test]
fn settings_merge_refuses_unknown_names_and_the_proxy_password() {
    let current = json!({ "file_concurrency": 4 });
    let typo = json!({ "file_concurency": 8 });
    let err = merge_settings(&current, typo.as_object().unwrap()).unwrap_err();
    assert!(err.contains("unknown setting") && err.contains("file_concurrency"));
    for key in ["proxy_password", "proxy_has_password"] {
        let c = json!({ key: "x" });
        assert!(merge_settings(&current, c.as_object().unwrap())
            .unwrap_err()
            .contains("cannot be set"));
    }
}

#[test]
fn credentials_in_log_lines_are_masked() {
    let cases = [
        (
            "GET https://www.googleapis.com/drive/v3/files?alt=media&key=AIzaSyABC123&x=1 failed",
            "AIzaSyABC123",
        ),
        (
            "header Authorization: Bearer ya29.a0AfH6SMB",
            "ya29.a0AfH6SMB",
        ),
        (
            r#"body {"refresh_token":"1//0gSECRET","scope":"x"}"#,
            "1//0gSECRET",
        ),
        ("client_secret=GOCSPX-abcdef rest", "GOCSPX-abcdef"),
        ("access_token=ya29.zzz&token_type=Bearer", "ya29.zzz"),
    ];
    for (line, secret) in cases {
        let out = redact(line);
        assert!(!out.contains(secret), "{line} -> {out}");
        assert!(out.contains("[redacted]"), "{out}");
    }
}

#[test]
fn ordinary_log_lines_pass_through_untouched_including_non_ascii() {
    let line =
        "2026-11-02T10:00:00Z  INFO spillway: plan built job_id=6 download=12 name=Güte 日本";
    assert_eq!(redact(line), line);
}

#[test]
fn a_log_file_can_only_be_chosen_by_date() {
    assert!(valid_log_date("2026-11-02"));
    for bad in [
        "",
        "2026-11-2",
        "..\\..\\spillway.db",
        "2026-11-02\\x",
        "2026/11/02",
        "abcd-ef-gh",
    ] {
        assert!(!valid_log_date(bad), "{bad}");
    }
}

#[test]
fn log_filtering_takes_the_last_matching_lines_and_honours_level() {
    let text = "t INFO a one\nt WARN a two\nt INFO b three\nt ERROR a four\nt INFO a five";
    assert_eq!(
        filter_lines(text, None, None, 2),
        vec!["t ERROR a four", "t INFO a five"]
    );
    assert_eq!(
        filter_lines(text, Some("b three"), None, 10),
        vec!["t INFO b three"]
    );
    assert_eq!(
        filter_lines(text, None, Some("WARN"), 10),
        vec!["t WARN a two"]
    );
    assert!(filter_lines(text, Some("nothing"), None, 10).is_empty());
}

#[test]
fn plan_lines_parse_into_numbers() {
    let f = parse_fields(
        "2026-10-18T10:00:00Z  INFO spillway::engine::scheduler: plan built job_id=6 items=120 download=0 dedup=118 local_bytes=33600000000",
    );
    assert_eq!(f["job_id"], 6);
    assert_eq!(f["dedup"], 118);
    assert_eq!(f["local_bytes"], 33_600_000_000_i64);
    assert!(!f.contains_key("plan"));
}

#[test]
fn a_big_tree_is_cut_to_its_top_for_a_reply() {
    let mut tree = json!({
        "name": "root",
        "children": (0..5).map(|i| json!({
            "name": format!("c{i}"),
            "children": [{ "name": "g", "children": [{ "name": "leaf" }] }],
        })).collect::<Vec<Value>>(),
    });
    prune_tree(&mut tree, 1, 3);
    assert_eq!(tree["children_total"], 5);
    assert_eq!(tree["children"].as_array().unwrap().len(), 3);
    let child = &tree["children"][0];
    assert!(child.get("children").is_none());
    assert_eq!(child["children_count"], 1);
}

#[test]
fn operations_report_progress_and_outcome_and_forget_the_oldest() {
    let ops = Ops::new();
    let a = ops.begin("copy", Some(3));
    assert_eq!(ops.get(a).unwrap().state, "running");
    ops.progress(a, json!({ "done_bytes": 5 }));
    assert_eq!(ops.get(a).unwrap().progress.unwrap()["done_bytes"], 5);
    ops.finish(a, Ok(json!("fine")));
    let done = ops.get(a).unwrap();
    assert_eq!((done.state, done.result), ("done", Some(json!("fine"))));

    let b = ops.begin("copy", None);
    ops.finish(b, Err("disk full".into()));
    let failed = ops.get(b).unwrap();
    assert_eq!(
        (failed.state, failed.error.as_deref()),
        ("failed", Some("disk full"))
    );

    for _ in 0..200 {
        let id = ops.begin("x", None);
        ops.finish(id, Ok(Value::Null));
    }
    assert!(ops.list().len() <= 51, "{}", ops.list().len());
    assert!(
        ops.get(a).is_none(),
        "the oldest finished one is forgotten first"
    );
}

#[test]
fn a_running_operation_is_never_forgotten_to_make_room() {
    let ops = Ops::new();
    let running = ops.begin("copy", None);
    for _ in 0..200 {
        let id = ops.begin("x", None);
        ops.finish(id, Ok(Value::Null));
    }
    assert_eq!(ops.get(running).unwrap().state, "running");
}

#[test]
fn more_credential_shapes_are_masked() {
    let cases = [
        (r#"{"api_key":"AIzaSySECRET1"}"#, "AIzaSySECRET1"),
        (r#"{"client_secret": "GOCSPX-xyz9"}"#, "GOCSPX-xyz9"),
        ("x-goog-api-key: AIzaSyHEADER2", "AIzaSyHEADER2"),
        ("token: 'ya29.single'", "ya29.single"),
        ("Authorization: Basic dXNlcjpwYXNz", "dXNlcjpwYXNz"),
        ("proxy http://alice:hunter2@proxy.local:8080 failed", "hunter2"),
        ("password=ab&cd rest", "cd"),
        (
            "error sending request for url (https://www.googleapis.com/drive/v3/files/abc?alt=media&key=AIzaSyURL3)",
            "AIzaSyURL3",
        ),
        ("Güte client_secret=GOCSPX-ünï7 end", "GOCSPX-ünï7"),
    ];
    for (line, secret) in cases {
        let out = redact(line);
        assert!(!out.contains(secret), "{line} -> {out}");
    }
}

#[test]
fn every_string_in_a_reply_is_masked() {
    let mut reply = json!({
        "ok": false,
        "error": "request failed: https://x/y?key=AIzaSyLEAK",
        "result": { "failures": [{ "path": "a.mp4", "error": "bad ?key=AIzaSyLEAK2&z=1" }] },
    });
    scrub(&mut reply);
    let text = reply.to_string();
    assert!(!text.contains("AIzaSyLEAK"), "{text}");
    assert!(text.contains("a.mp4"));
}

#[test]
fn only_plain_local_drive_paths_are_accepted_as_destinations() {
    for ok in [
        r"H:\Downloads\Project",
        "h:/Downloads/Project",
        r"D:\Spillway temp",
    ] {
        assert!(check_local_path(ok).is_ok(), "{ok}");
    }
    for bad in [
        r"\\evil\share\x",
        r"\\?\C:\x",
        "//evil/share",
        r"\\.\PhysicalDrive0",
        r"relative\dir",
        "",
        r"C:\x\..\..\Windows",
        r"C:\x:stream",
        "C:",
        r"C:\",
        r"C:\Windows\System32",
        r"c:\program files\x",
        r"C:\Users\me\AppData\Roaming\x",
        r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\StartUp",
    ] {
        assert!(check_local_path(bad).is_err(), "{bad}");
    }
}

#[cfg(unix)]
#[test]
fn the_token_file_is_readable_by_its_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("control.json");
    // A file left by an older build, readable by everyone.
    std::fs::write(&path, b"old").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();

    super::write_private(&path, b"{\"token\":\"t\"}").unwrap();

    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    assert_eq!(std::fs::read(&path).unwrap(), b"{\"token\":\"t\"}");
}
