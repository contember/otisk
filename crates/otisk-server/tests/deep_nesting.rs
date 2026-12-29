//! GH #193 — a document nested as deep as the engine admits renders, on
//! every route and in every format, instead of overflowing the render
//! thread's stack and aborting the process.
//!
//! Before the fix a render ran on a tokio blocking-pool thread with a 2 MiB
//! stack, and about 140 nested `<div>`s aborted the whole server. These
//! tests render just under the engine's 1024-level limit; were the render
//! thread's stack too small again, the test binary would abort rather than
//! fail, which is still a red run.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tower::ServiceExt;

use otisk_server::config::Config;
use otisk_server::{build_app, AppState};

fn app() -> axum::Router {
    let mut config = Config::from_env();
    config.store_max_bytes = 256 * 1024 * 1024;
    build_app(AppState::new(config).expect("memory store always builds"))
}

async fn post(app: &axum::Router, uri: &str, body: String) -> (StatusCode, Vec<u8>) {
    let request = Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(body))
        .unwrap();
    let resp = app.clone().oneshot(request).await.unwrap();
    let status = resp.status();
    let bytes = resp
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .to_vec();
    (status, bytes)
}

async fn get(app: &axum::Router, uri: &str) -> (StatusCode, Vec<u8>) {
    let request = Request::builder().uri(uri).body(Body::empty()).unwrap();
    let resp = app.clone().oneshot(request).await.unwrap();
    let status = resp.status();
    let bytes = resp
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .to_vec();
    (status, bytes)
}

/// `depth` nested `<div>`s inside `<html><body>`, the innermost with an id.
fn nested(depth: usize) -> String {
    format!(
        "<html><body>{}<span id=\"deepest\">x</span>{}</body></html>",
        "<div>".repeat(depth),
        "</div>".repeat(depth)
    )
}

/// The deepest nesting the engine admits, less a little: `<html>`, `<body>`
/// and the inner `<span>` count toward its 1024 levels too.
const AT_THE_LIMIT: usize = 1020;

fn body(depth: usize, options: &serde_json::Value) -> String {
    serde_json::json!({ "html": nested(depth), "options": options }).to_string()
}

#[tokio::test]
async fn a_document_at_the_depth_limit_renders_as_pdf() {
    let (status, bytes) = post(
        &app(),
        "/render",
        body(AT_THE_LIMIT, &serde_json::json!({})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    assert!(bytes.starts_with(b"%PDF-"));
}

#[tokio::test]
async fn a_document_at_the_depth_limit_renders_as_png_and_as_a_layout_report() {
    let app = app();
    let (status, bytes) = post(
        &app,
        "/render",
        body(
            AT_THE_LIMIT,
            &serde_json::json!({ "format": "png", "dpi": 24 }),
        ),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    assert!(bytes.starts_with(b"\x89PNG"));

    let (status, bytes) = post(
        &app,
        "/render",
        body(
            AT_THE_LIMIT,
            &serde_json::json!({ "format": "layout", "layout": { "ids": ["deepest"] } }),
        ),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
}

#[tokio::test]
async fn a_document_at_the_depth_limit_renders_on_the_async_route() {
    let app = app();
    let (status, bytes) = post(
        &app,
        "/render/jobs",
        body(AT_THE_LIMIT, &serde_json::json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let submitted: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let id = submitted["job_id"].as_str().unwrap().to_owned();
    let mut done = false;
    for _ in 0..600 {
        let (_, bytes) = get(&app, &format!("/render/jobs/{id}")).await;
        let polled: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        match polled["status"].as_str().unwrap() {
            "done" => {
                done = true;
                break;
            }
            "failed" => panic!("the job failed: {polled}"),
            _ => tokio::time::sleep(std::time::Duration::from_millis(50)).await,
        }
    }
    assert!(done, "the job never finished");
    let (status, bytes) = get(&app, &format!("/render/jobs/{id}/result")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(bytes.starts_with(b"%PDF-"));
}

/// Requests with an SVG that nests too deep or in a loop, and with an
/// overlong selector: each is answered, in every format, and the same
/// process renders the next document.
#[tokio::test]
async fn deep_svgs_and_selectors_are_answered_and_the_server_goes_on() {
    let svg = |body: &str| {
        format!("<p>x</p><svg xmlns=\"http://www.w3.org/2000/svg\" width=\"9\" height=\"9\">{body}</svg>")
    };
    let mask = |id: &str, to: &str| {
        format!("<mask id=\"{id}\"><rect width=\"9\" height=\"9\" mask=\"url(#{to})\"/></mask>")
    };
    let user = "<rect width=\"9\" height=\"9\" mask=\"url(#a)\"/>";
    let in_a_loop = [mask("a", "b"), mask("b", "c"), mask("c", "a")].concat() + user;
    let as_an_image = {
        let encoded: String = svg(&in_a_loop)
            .trim_start_matches("<p>x</p>")
            .bytes()
            .map(|b| format!("%{b:02x}"))
            .collect();
        format!("<p>x</p><img src=\"data:image/svg+xml,{encoded}\">")
    };
    let deep = format!("{}{user}{}", "<g>".repeat(100), "</g>".repeat(100));
    let chain: String = (0..500)
        .map(|i| mask(&format!("m{i}"), &format!("m{}", i + 1)))
        .collect();
    let siblings = format!(
        "<style>{}i {{ color: red }}</style>{}<i>x</i>",
        "b + ".repeat(30_000),
        "<b></b>".repeat(30_000)
    );
    let app = app();
    for (name, html, renders) in [
        ("masks in a loop", svg(&in_a_loop), true),
        ("the same as an image", as_an_image, true),
        ("nested groups", svg(&deep), true),
        ("a chain of masks", svg(&chain), true),
        ("a long selector", siblings, false),
    ] {
        for format in ["pdf", "png"] {
            let request = |html: &str| {
                let options = serde_json::json!({ "format": format, "dpi": 24 });
                serde_json::json!({ "html": html, "options": options }).to_string()
            };
            let (status, bytes) = post(&app, "/render", request(&html)).await;
            let answer = String::from_utf8_lossy(&bytes[..bytes.len().min(300)]).into_owned();
            assert_eq!(status == StatusCode::OK, renders, "{name}: {answer}");
            if !renders {
                assert!(answer.contains("256 combinators"), "{name}: {answer}");
            }
            let (status, _) = post(&app, "/render", request("<p>x</p>")).await;
            assert_eq!(status, StatusCode::OK, "after {name}");
        }
    }
}

/// Past the limit the engine refuses the document before any recursive
/// pass runs: an error response, never an abort.
#[tokio::test]
async fn a_document_past_the_depth_limit_is_refused() {
    let (status, bytes) = post(&app(), "/render", body(1100, &serde_json::json!({}))).await;
    assert!(
        status.is_server_error() || status.is_client_error(),
        "{status}"
    );
    let error: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert!(
        error["message"]
            .as_str()
            .unwrap_or_default()
            .contains("nesting depth"),
        "{error}"
    );
}
