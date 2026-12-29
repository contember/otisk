//! GH #174 — `POST /render` with `format: "layout"`: the layout report over
//! HTTP. The engine side (what the report measures, and that it matches the
//! PDF) is pinned in `crates/otisk/tests/gh174_layout_report.rs`; this file
//! pins the HTTP surface: the format, its option, the pairing digest, the
//! `/healthz` advertisement, the limits and the async route.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tower::ServiceExt;

use otisk_server::config::Config;
use otisk_server::{build_app, AppState};

fn app_with_page_ceiling(max_pages: u32) -> axum::Router {
    let mut config = Config::from_env();
    config.store_max_bytes = 256 * 1024 * 1024;
    config.max_pages = max_pages;
    build_app(AppState::new(config).expect("memory store always builds"))
}

fn app() -> axum::Router {
    app_with_page_ceiling(Config::from_env().max_pages)
}

struct Observed {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    body: Vec<u8>,
}

impl Observed {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }

    fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).expect("a JSON body")
    }
}

async fn send(app: &axum::Router, method: &str, uri: &str, body: String) -> Observed {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(body))
        .unwrap();
    let resp = app.clone().oneshot(request).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let body = resp
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .to_vec();
    Observed {
        status,
        headers,
        body,
    }
}

const HTML: &str = "<html><body><div id=\"frame\" style=\"height: 30pt\">\
                    <p id=\"text\">A short paragraph of text.</p></div></body></html>";

fn body(options: &serde_json::Value) -> String {
    serde_json::json!({ "html": HTML, "css": "p { margin: 0 }", "options": options }).to_string()
}

/// A layout report over HTTP, and its pairing with a PDF of the same input:
/// the same digest in the report body and on both responses, whatever the
/// output-only options say.
#[tokio::test]
async fn layout_report_pairs_with_the_pdf_of_the_same_input() {
    let app = app();
    let report = send(
        &app,
        "POST",
        "/render",
        body(&serde_json::json!({
            "format": "layout",
            "layout": { "ids": ["frame", "text", "missing"] },
            "page_size": "A5",
        })),
    )
    .await;
    assert_eq!(report.status, StatusCode::OK);
    assert_eq!(report.header("content-type"), Some("application/json"));
    let v = report.json();
    assert_eq!(v["schema"], "otisk.layout/1");
    assert_eq!(v["engine"]["build"], otisk::ENGINE_BUILD);
    assert_eq!(v["elements"][0]["id"], "frame");
    assert_eq!(v["elements"][0]["status"], "complete");
    assert_eq!(v["elements"][1]["parent"], "frame");
    assert_eq!(v["elements"][1]["lines"].as_array().unwrap().len(), 1);
    assert_eq!(v["elements"][2]["status"], "not-found");
    let digest = v["inputSha256"]
        .as_str()
        .expect("the report carries the digest");
    assert_eq!(digest.len(), 64);
    assert_eq!(report.header("x-otisk-input-sha256"), Some(digest));
    assert_eq!(
        report.header("x-otisk-engine-build"),
        Some(otisk::ENGINE_BUILD)
    );

    // The PDF of the same input carries the same digest.
    let pdf = send(
        &app,
        "POST",
        "/render",
        body(&serde_json::json!({ "page_size": "A5" })),
    )
    .await;
    assert_eq!(pdf.status, StatusCode::OK);
    assert!(pdf.body.starts_with(b"%PDF-"));
    assert_eq!(pdf.header("x-otisk-input-sha256"), Some(digest));
    assert_eq!(
        pdf.header("x-otisk-engine-build"),
        Some(otisk::ENGINE_BUILD)
    );

    // A different input does not.
    let other = send(
        &app,
        "POST",
        "/render",
        body(&serde_json::json!({ "page_size": "A4" })),
    )
    .await;
    assert_ne!(other.header("x-otisk-input-sha256"), Some(digest));
}

/// `format: "layout"` needs to know what to measure, and is bounded.
#[tokio::test]
async fn layout_report_needs_ids_and_is_bounded() {
    let app = app();
    let missing = send(
        &app,
        "POST",
        "/render",
        body(&serde_json::json!({ "format": "layout" })),
    )
    .await;
    assert_eq!(missing.status, StatusCode::BAD_REQUEST);
    assert_eq!(missing.json()["error"], "bad_request");

    let ids: Vec<String> = (0..=otisk::LayoutQuery::MAX_IDS)
        .map(|i| format!("e{i}"))
        .collect();
    let too_many = send(
        &app,
        "POST",
        "/render",
        body(&serde_json::json!({ "format": "layout", "layout": { "ids": ids } })),
    )
    .await;
    assert_eq!(too_many.status, StatusCode::BAD_REQUEST);
}

/// An option the output cannot use is told, not refused: `layout` on a PDF,
/// the raster knobs on a report.
#[tokio::test]
async fn options_the_output_cannot_use_are_reported() {
    let app = app();
    let pdf = send(
        &app,
        "POST",
        "/render",
        body(&serde_json::json!({ "layout": { "ids": ["text"] } })),
    )
    .await;
    assert_eq!(pdf.status, StatusCode::OK);
    let diagnostics = pdf.header("x-render-diagnostics").expect("a diagnostic");
    assert!(
        diagnostics.contains("\"field\":\"layout\"") && diagnostics.contains("layout_only"),
        "{diagnostics}"
    );

    let report = send(
        &app,
        "POST",
        "/render",
        body(&serde_json::json!({
            "format": "layout",
            "layout": { "ids": ["text"] },
            "dpi": 300,
        })),
    )
    .await;
    assert_eq!(report.status, StatusCode::OK);
    let diagnostics = report.header("x-render-diagnostics").expect("a diagnostic");
    assert!(
        diagnostics.contains("\"field\":\"dpi\"") && diagnostics.contains("raster_only"),
        "{diagnostics}"
    );
}

/// The service page ceiling refuses a report exactly as it refuses a PDF or
/// a raster: `403`, not a report of a truncated document.
#[tokio::test]
async fn layout_report_over_the_page_ceiling_is_refused() {
    let app = app_with_page_ceiling(1);
    let html = format!(
        "<html><body>{}</body></html>",
        "<div id=\"p\" style=\"height: 900pt\"></div>".repeat(3)
    );
    let refused = send(
        &app,
        "POST",
        "/render",
        serde_json::json!({
            "html": html,
            "options": { "format": "layout", "layout": { "ids": ["p"] } },
        })
        .to_string(),
    )
    .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
}

/// `/healthz` lists the layout report schema majors the server answers.
#[tokio::test]
async fn healthz_advertises_the_layout_report_schema() {
    let app = app();
    let health = send(&app, "GET", "/healthz", String::new()).await;
    assert_eq!(health.status, StatusCode::OK);
    assert_eq!(health.json()["layout_report"], serde_json::json!([1]));
}

/// The async route produces the same report as the sync one.
#[tokio::test]
async fn layout_report_over_the_async_route() {
    let app = app();
    let options = serde_json::json!({ "format": "layout", "layout": { "ids": ["frame", "text"] } });
    let sync = send(&app, "POST", "/render", body(&options)).await;
    assert_eq!(sync.status, StatusCode::OK);

    let submitted = send(&app, "POST", "/render/jobs", body(&options)).await;
    assert_eq!(submitted.status, StatusCode::ACCEPTED);
    let id = submitted.json()["job_id"].as_str().unwrap().to_owned();
    for _ in 0..200 {
        let polled = send(&app, "GET", &format!("/render/jobs/{id}"), String::new()).await;
        let status = polled.json()["status"].as_str().unwrap().to_owned();
        if status == "done" || status == "failed" {
            assert_eq!(status, "done");
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    let result = send(
        &app,
        "GET",
        &format!("/render/jobs/{id}/result"),
        String::new(),
    )
    .await;
    assert_eq!(result.status, StatusCode::OK);
    assert_eq!(result.header("content-type"), Some("application/json"));
    assert_eq!(
        result.body, sync.body,
        "the two routes answer the same report"
    );
}

/// A report too large to list is the caller's request, not a server
/// fault: `413 layout_report_too_large`, never a `500`.
#[tokio::test]
async fn a_report_over_the_line_budget_is_413() {
    let app = app();
    let lines: String = (0..2000).map(|_| "x<br>").collect();
    let ids: Vec<String> = (0..101).map(|i| format!("d{i}")).collect();
    let mut html = format!("<p>{lines}</p>");
    for id in ids.iter().rev() {
        html = format!("<div id=\"{id}\">{html}</div>");
    }
    let refused = send(
        &app,
        "POST",
        "/render",
        serde_json::json!({
            "html": format!("<html><body>{html}</body></html>"),
            "css": "body { margin: 0 } div, p { margin: 0 }",
            "options": { "format": "layout", "layout": { "ids": ids } },
        })
        .to_string(),
    )
    .await;
    assert_eq!(refused.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(refused.json()["error"], "layout_report_too_large");
}
