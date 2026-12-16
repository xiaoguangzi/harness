//! The whole CLI flow, including opening a fresh process to refresh a token.
//! No browser, live account or user settings required.
use std::{collections::HashMap, process::Stdio, sync::{Arc, Mutex}, time::Duration};
use axum::{Form, Json, Router, http::{HeaderMap, StatusCode}, response::IntoResponse, routing::{get, post}};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::Url;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::{io::{AsyncBufReadExt, BufReader}, process::Command};

#[tokio::test]
async fn login_refresh_use_logout() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let metadata = json!({
        "issuer": origin, "authorization_endpoint": format!("{origin}/authorize"),
        "token_endpoint": format!("{origin}/token"), "registration_endpoint": format!("{origin}/register"),
        "response_types_supported":["code"], "code_challenge_methods_supported":["S256"]
    });
    let protected = json!({"resource": format!("{origin}/mcp"), "authorization_servers":[origin]});
    let challenge = format!("Bearer resource_metadata=\"{origin}/resource\"");
    let requests = Arc::new(Mutex::new(Vec::<HashMap<String, String>>::new()));
    let log = requests.clone();
    let server = Router::new()
        .route("/resource", get(|| async { Json(protected) }))
        .route("/.well-known/oauth-authorization-server", get(|| async { Json(metadata) }))
        .route("/register", post(|Json(client): Json<Value>| async move {
            assert!(client["redirect_uris"][0].as_str().unwrap().starts_with("http://127.0.0.1:"));
            Json(json!({"client_id":"test_client","redirect_uris":client["redirect_uris"]}))
        }))
        .route("/token", post(move |Form(form): Form<HashMap<String,String>>| async move {
            let initial = form["grant_type"] == "authorization_code";
            log.lock().unwrap().push(form);
            Json(json!({"token_type":"Bearer", "access_token":if initial { "initial" } else { "refreshed" },
                "refresh_token":"rotation-test", "expires_in":if initial { 0 } else { 3600 }}))
        }))
        .route("/mcp", get(|| async { (StatusCode::UNAUTHORIZED, [("www-authenticate", challenge)]) })
            .post(|headers: HeaderMap, Json(req): Json<Value>| async move {
                if !headers.get("authorization").is_some_and(|v| v == "Bearer refreshed") {
                    return (StatusCode::UNAUTHORIZED, [("www-authenticate", "Bearer")]).into_response();
                }
                let result = match req["method"].as_str().unwrap() {
                    "initialize" => json!({"protocolVersion":req["params"]["protocolVersion"],"capabilities":{"tools":{}},
                        "serverInfo":{"name":"fixture","version":"1"}}),
                    "tools/list" => json!({"tools":[{"name":"visible","inputSchema":{"type":"object"}},
                        {"name":"hidden","inputSchema":{"type":"object"}}]}),
                    _ => return StatusCode::ACCEPTED.into_response(),
                };
                Json(json!({"jsonrpc":"2.0","result":result,"id":req["id"]})).into_response()
            }));
    let running = tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    std::fs::create_dir(dir.join(".claude-plugin")).unwrap();
    std::fs::write(dir.join(".claude-plugin/plugin.json"), r#"{"name":"sample"}"#).unwrap();
    let resource = format!("{origin}/api");
    std::fs::write(dir.join(".mcp.json"), json!({"remote":{"url":format!("{origin}/mcp"),
        "oauth":true, "oauth_resource":resource, "scopes":["files.read"], "disabled_tools":["hidden"]}}).to_string()).unwrap();
    let cli = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_harness"));
        cmd.env("HOME", dir).env_remove("HARNESS_SETTINGS").current_dir(dir)
            .arg("--plugin-dir").arg(dir).kill_on_drop(true);
        cmd
    };
    let mut child = cli().args(["mcp","login","plugin:sample:remote"]).stderr(Stdio::piped()).spawn().unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let auth = tokio::time::timeout(Duration::from_secs(20), async {
        let mut errors = String::new();
        while let Some(line) = lines.next_line().await.unwrap() {
            if line.starts_with("http://") { return Url::parse(&line).unwrap(); }
            errors.push_str(&line);
        }
        panic!("{errors}")
    }).await.unwrap();
    let query: HashMap<_,_> = auth.query_pairs().into_owned().collect();
    assert_eq!(query["scope"], "files.read");
    assert_eq!(query["resource"], resource);
    assert_eq!(query["code_challenge_method"], "S256");
    let mut redirect = Url::parse(&query["redirect_uri"]).unwrap();
    redirect.query_pairs_mut().append_pair("code","demo").append_pair("state","wrong");
    assert_eq!(reqwest::get(redirect.clone()).await.unwrap().status(), StatusCode::BAD_REQUEST);
    redirect.query_pairs_mut().clear().append_pair("code","demo").append_pair("state",&query["state"]);
    assert_eq!(reqwest::get(redirect).await.unwrap().status(), StatusCode::OK);
    let status = tokio::time::timeout(Duration::from_secs(10), child.wait()).await.unwrap().unwrap();
    assert!(status.success(), "{:?}", lines.next_line().await);
    let output = cli().arg("--check-plugins").output().await.unwrap();
    let result = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{result} {}", String::from_utf8_lossy(&output.stderr));
    assert!(result.contains("visible") && !result.contains("hidden"), "{result}");
    {
        let calls = requests.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(URL_SAFE_NO_PAD.encode(Sha256::digest(calls[0]["code_verifier"].as_bytes())), query["code_challenge"]);
        assert_eq!(calls[0]["resource"], resource);
        assert_eq!(calls[1]["refresh_token"], "rotation-test");
    }
    let logout = cli().args(["mcp","logout","plugin:sample:remote"]).output().await.unwrap();
    assert!(logout.status.success());
    let output = cli().arg("--check-plugins").output().await.unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("harness mcp login plugin:sample:remote"));
    running.abort();
}
