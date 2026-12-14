use axum::{
    body::{Body, Bytes},
    http::{header, HeaderMap, Request, StatusCode, Uri},
    response::{IntoResponse, Response},
    Json, Router,
};
use http_body_util::BodyExt;
use repodex::{build_router, config::GitHeaders, AppState, Config};
use serde_json::{json, Value};
use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
    sync::{Arc, Mutex},
};
use tempfile::TempDir;
use tower::ServiceExt;

fn keys() -> Option<GitHeaders> {
    GitHeaders::parse(["X-Pat", "X-Name", "X-Email"].map(|s| Some(s.into()))).unwrap()
}

fn config(dir: &Path) -> Config {
    Config {
        git_headers: keys(),
        git_auth_token: Some("must-not-fallback".into()),
        data_dir: dir.to_owned(),
        enable_code_contribution: true,
        enable_write_tools: true,
        ..Config::default()
    }
}

async fn call(
    app: &Router,
    path: &str,
    mut args: Value,
    headers: &[(&str, &str)],
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(if args.is_null() { "GET" } else { "POST" })
        .uri(path)
        .header(header::HOST, "localhost")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT, "application/json, text/event-stream");
    if path == "/mcp" {
        if args["params"]["_meta"].is_object() {
            args["params"]["_meta"] = json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientInfo":{"name":"test","version":"1.0.0"},"io.modelcontextprotocol/clientCapabilities":{}});
            builder = builder
                .header("mcp-protocol-version", "2026-07-28")
                .header("mcp-method", "tools/call")
                .header("mcp-name", args["params"]["name"].as_str().unwrap());
        } else {
            builder = builder.header("mcp-protocol-version", "2025-06-18");
        }
    }
    for (key, value) in headers {
        builder = builder.header(*key, *value);
    }
    let response = app
        .clone()
        .oneshot(builder.body(Body::from(args.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).expect("expected JSON response"),
    )
}

fn mcp(name: &str, args: Value) -> Value {
    json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}})
}

const ALICE: [(&str, &str); 3] = [
    ("X-PAT", "alice-key"),
    ("X-Name", "Alice"),
    ("X-Email", "alice@example.org"),
];
const BOB: [(&str, &str); 3] = [
    ("X-PAT", "bob-key"),
    ("X-Name", "Bob"),
    ("X-Email", "bob@example.org"),
];

#[tokio::test]
async fn strict_credentials_and_independent_discovery() {
    assert!(GitHeaders::parse([None, None, None]).unwrap().is_none());
    assert!(GitHeaders::parse([Some("x-pat".into()), None, None]).is_err());
    for key in [
        "authorization",
        "X-NaMe",
        "Mcp-Method",
        "Content-Type",
        "bad key",
        "Cookie",
        "host",
    ] {
        assert!(GitHeaders::parse([key, "x-name", "x-email"].map(|k| Some(k.into()))).is_err());
    }
    let dir = TempDir::new().unwrap();
    let mut cfg = config(dir.path());
    cfg.api_auth_token = Some("repodex".into());
    let app = build_router(AppState::new(cfg).unwrap());
    let api = ("authorization", "Bearer repodex");
    assert_eq!(call(&app, "/healthz", Value::Null, &[]).await.0, 200);
    let (status, spec) = call(&app, "/openapi.json", Value::Null, &[api]).await;
    assert_eq!(status, 200);
    for (path, op) in spec["paths"].as_object().unwrap() {
        if op.get("post").is_some() {
            let (status, _) = call(&app, path, json!({}), &[api]).await;
            assert_eq!(status, 401, "{path}");
        }
    }
    assert_eq!(call(&app, "/v1/status", Value::Null, &[api]).await.0, 401);
    assert_eq!(call(&app, "/v1/status", Value::Null, &ALICE).await.0, 401);
    let (_, list) = call(
        &app,
        "/mcp",
        json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}),
        &[api],
    )
    .await;
    assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 17);
    for tool in list["result"]["tools"].as_array().unwrap() {
        let (_, v) = call(
            &app,
            "/mcp",
            mcp(tool["name"].as_str().unwrap(), json!({})),
            &[api],
        )
        .await;
        assert_eq!(
            v["result"]["structuredContent"]["error_code"], "UNAUTHORIZED",
            "{v}"
        );
    }
    for i in 0..3 {
        for mode in ["absent", "duplicate", "blank"] {
            let mut headers = ALICE.to_vec();
            match mode {
                "absent" => {
                    headers.remove(i);
                }
                "duplicate" => headers.push(ALICE[i]),
                _ => headers[i].1 = "   ",
            }
            headers.push(api);
            let (status, v) = call(&app, "/v1/code/tree", json!({}), &headers).await;
            assert_eq!(status, 401, "{v}");
            assert!(!v.to_string().contains("alice-key"));
        }
    }
    for (i, bad) in [
        (0, "duplicate,merged"),
        (0, "Bearer abc"),
        (1, "<fake>"),
        (2, "invalid"),
    ] {
        let mut headers = ALICE.to_vec();
        headers[i].1 = bad;
        headers.push(api);
        assert_eq!(call(&app, "/v1/status", Value::Null, &headers).await.0, 401);
    }
    let mut headers = ALICE.to_vec();
    headers.push(api);
    assert_eq!(call(&app, "/v1/status", Value::Null, &headers).await.0, 200);
}

fn git(dir: &Path, args: &[&str]) -> String {
    let res = Command::new("git")
        .current_dir(dir)
        .args(["-c", "user.name=test", "-c", "user.email=test@example.org"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        res.status.success(),
        "{}",
        String::from_utf8_lossy(&res.stderr)
    );
    String::from_utf8(res.stdout).unwrap().trim().into()
}

// Real smart HTTP, including receive-pack, behind a loopback-only test endpoint.
fn git_backend(root: &Path, uri: Uri, body: Bytes, headers: HeaderMap) -> Response {
    let mut child = Command::new("git")
        .arg("http-backend")
        .env("GIT_PROJECT_ROOT", root)
        .env("GIT_HTTP_EXPORT_ALL", "1")
        .env("PATH_INFO", uri.path())
        .env("QUERY_STRING", uri.query().unwrap_or_default())
        .env("REMOTE_USER", "alice")
        .env("REMOTE_ADDR", "127.0.0.1")
        .env(
            "REQUEST_METHOD",
            if body.is_empty() { "GET" } else { "POST" },
        )
        .env(
            "CONTENT_TYPE",
            headers
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or(""),
        )
        .env("CONTENT_LENGTH", body.len().to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&body).unwrap();
    let out = child.wait_with_output().unwrap();
    let split = out
        .stdout
        .windows(4)
        .position(|p| p == b"\r\n\r\n")
        .unwrap();
    let mut response = Response::builder();
    for line in std::str::from_utf8(&out.stdout[..split]).unwrap().lines() {
        let (key, value) = line.split_once(':').unwrap();
        if key == "Status" {
            response = response.status(value.trim()[..3].parse::<u16>().unwrap());
        } else {
            response = response.header(key, value.trim());
        }
    }
    response
        .body(Body::from(out.stdout[split + 4..].to_vec()))
        .unwrap()
}

#[tokio::test]
async fn shared_repo_checks_pat_before_sha_and_pushes_with_caller_identity() {
    let root = TempDir::new().unwrap();
    let work = root.path();
    git(work, &["init", "-b", "main"]);
    std::fs::write(work.join("file.txt"), "example").unwrap();
    git(work, &["add", "."]);
    git(work, &["commit", "-m", "initial"]);
    git(work, &["clone", "--bare", ".", "scm/P/demo.git"]);
    let sha = git(work, &["rev-parse", "HEAD"]);
    let log = Arc::new(Mutex::new(Vec::new()));
    let seen = log.clone();
    let path = work.to_path_buf();
    let upstream = Router::new().fallback(move |uri: Uri, headers: HeaderMap, body: Bytes| {
        let seen = seen.clone();
        let root = path.clone();
        async move {
            let auth = headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            let alice = auth == "Bearer alice-key";
            let bob = auth == "Bearer bob-key";
            seen.lock()
                .unwrap()
                .push((uri.path().to_owned(), auth.to_owned()));
            if !alice && !bob {
                return StatusCode::UNAUTHORIZED.into_response();
            }
            if uri.path().ends_with("/comments") {
                return Json(json!({"id":if alice{1}else{2},"text":"ok"})).into_response();
            }
            if !alice {
                return (
                    StatusCode::FORBIDDEN,
                    Json(json!({"errors":[{"message":"bob-key must not be exposed"}]})),
                )
                    .into_response();
            }
            if uri.path().starts_with("/scm/P/demo.git/") {
                return tokio::task::spawn_blocking(move || git_backend(&root, uri, body, headers))
                    .await
                    .unwrap();
            }
            if uri.path().ends_with("/pull-requests") {
                return Json(json!({"id":42,"state":"OPEN"})).into_response();
            }
            if uri.path() == "/rest/api/1.0/projects/P/repos/demo" {
                return Json(json!({"slug":"demo","project":{"key":"P"}})).into_response();
            }
            StatusCode::NOT_FOUND.into_response()
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut cfg = config(&work.join("cache"));
    cfg.git_base_url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let app = build_router(AppState::new(cfg).unwrap());
    let args = json!({"project_key":"P","repo_slug":"demo","git_ref":"main"});
    let (status, ok) = call(&app, "/v1/code/tree", args.clone(), &ALICE).await;
    assert_eq!(status, 200, "{ok}");
    let mut pinned = args.clone();
    pinned["git_ref"] = json!(sha);
    let (a, b) = tokio::join!(
        call(
            &app,
            "/mcp",
            mcp("get_directory_tree", pinned.clone()),
            &ALICE
        ),
        call(&app, "/v1/code/tree", pinned.clone(), &BOB)
    );
    assert_eq!(
        a.1["result"]["structuredContent"]["resolved_commit"], sha,
        "{a:?}"
    );
    assert_eq!(b.0, 403, "{b:?}");
    assert!(!b.1.to_string().contains("bob-key"));
    let (_, denied) = call(&app, "/mcp", mcp("get_directory_tree", args), &BOB).await;
    assert_eq!(
        denied["result"]["structuredContent"]["error_code"], "BITBUCKET_FORBIDDEN",
        "{denied}"
    );
    assert_eq!(
        call(&app, "/v1/status", Value::Null, &ALICE).await.1["cached_repos_count"],
        1
    );
    let (_, hidden) = call(&app, "/v1/status", Value::Null, &BOB).await;
    assert_eq!(hidden["used_bytes"], 0);
    assert_eq!(hidden["repos"], json!([]));
    let mut modern = mcp("get_directory_tree", pinned.clone());
    modern["params"]["_meta"] = json!({});
    let (_, v) = call(&app, "/mcp", modern, &ALICE).await;
    assert_eq!(
        v["result"]["structuredContent"]["resolved_commit"], sha,
        "{v}"
    );
    let mut wrong = BOB;
    wrong[0].1 = "invalid-key";
    assert_eq!(call(&app, "/v1/code/tree", pinned, &wrong).await.0, 401);
    let comment = json!({"project_key":"P","repo_slug":"demo","pr_id":42,"text":"ok"});
    let (a, b) = tokio::join!(
        call(&app, "/v1/pr/comment", comment.clone(), &ALICE),
        call(&app, "/mcp", mcp("add_pull_request_comment", comment), &BOB)
    );
    assert_eq!(a.1["id"], 1, "{a:?}");
    assert_eq!(b.1["result"]["structuredContent"]["id"], 2, "{b:?}");
    let commit = json!({"project_key":"P","repo_slug":"demo","mode":"create_branch","base_branch":"main","base_commit":sha,"branch_name":"repodex/test","commit_message":"add file","changes":[{"operation":"create_file","path":"test.txt","content":"ok"}]});
    let (_, push) = call(&app, "/mcp", mcp("commit_code_changes", commit), &ALICE).await;
    assert_eq!(
        push["result"]["structuredContent"]["pushed"], true,
        "{push}"
    );
    assert_eq!(
        git(
            &work.join("scm/P/demo.git"),
            &["log", "-1", "--format=%an|%ae|%cn|%ce", "repodex/test"]
        ),
        "Alice|alice@example.org|Alice|alice@example.org"
    );
    let pr = json!({"project_key":"P","repo_slug":"demo","source_branch":"repodex/test","target_branch":"main","title":"test","source_commit":push["result"]["structuredContent"]["commit_sha"]});
    let (status, v) = call(&app, "/v1/pr/create", pr, &ALICE).await;
    assert_eq!(status, 200, "{v}");
    assert_eq!(v["pr_id"], 42);
    let events = log.lock().unwrap();
    let checks = |token: &str| {
        events
            .iter()
            .filter(|(path, auth)| path.ends_with("/repos/demo") && auth == token)
            .count()
    };
    assert_eq!(checks("Bearer alice-key"), 1);
    assert_eq!(checks("Bearer bob-key"), 2);
    assert!(events
        .iter()
        .all(|(_, auth)| !auth.contains("must-not-fallback")));
    assert!(
        !std::fs::read_to_string(work.join("cache/P/demo.git/config"))
            .unwrap()
            .contains("alice-key")
    );
    server.abort();
}

#[tokio::test]
async fn basic_credentials_are_request_scoped_and_cannot_redirect() {
    let upstream = Router::new().fallback(|headers: HeaderMap| async move {
        match headers.get("authorization").and_then(|h| h.to_str().ok()) {
            Some("Basic dXNlcjpwYXNz") => {
                Json(json!({"values":[],"isLastPage":true})).into_response()
            }
            _ => axum::response::Redirect::temporary("/other").into_response(),
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dir = TempDir::new().unwrap();
    let mut cfg = config(dir.path());
    cfg.git_base_url = format!("http://{}", listener.local_addr().unwrap());
    cfg.git_auth_scheme = repodex::config::GitAuthScheme::Basic;
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let app = build_router(AppState::new(cfg).unwrap());
    let mut user = ALICE;
    user[0].1 = "user:pass";
    assert_eq!(
        call(&app, "/v1/scm/projects", json!({}), &user).await.0,
        200
    );
    let (status, body) = call(&app, "/v1/scm/projects", json!({}), &BOB).await;
    assert_eq!(status, 502);
    assert!(body["message"].as_str().unwrap().contains("307"), "{body}");
    server.abort();
}
