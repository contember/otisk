//! Router-level integration tests for `otisk-server`, driven through
//! `tower::ServiceExt::oneshot` (no real socket). Covers the full v1 API
//! contract: asset PUT/HEAD lifecycle, the render happy path (a valid PDF that
//! embeds an uploaded font / image), the missing-asset `422`, the oversized-
//! body `413`s, and the layout-parity guarantee against a direct
//! `otisk::Engine` render of the same inputs.

use std::collections::HashMap;
use std::path::PathBuf;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use sha2::{Digest, Sha256};
use tower::ServiceExt;

use otisk_server::config::Config;
use otisk_server::{build_app, AppState};

// ---------------------------------------------------------------------------
// Harness helpers
// ---------------------------------------------------------------------------

/// Build a fresh app with explicit caps so the `413` tests have known bounds.
/// `asset_cap` / `render_cap` are the per-asset and per-render body limits.
fn app_with_caps(asset_cap: usize, render_cap: usize) -> axum::Router {
    let mut config = Config::from_env();
    config.max_asset_bytes = asset_cap;
    config.max_render_body_bytes = render_cap;
    // Generous store budget so eviction never interferes with these tests.
    config.store_max_bytes = 256 * 1024 * 1024;
    // The default `memory` backend never fails to construct.
    build_app(AppState::new(config).expect("memory store always builds"))
}

/// A default app with roomy caps for the happy-path tests.
fn app() -> axum::Router {
    app_with_caps(128 * 1024 * 1024, 4 * 1024 * 1024)
}

/// A deliberately heavy document: `paragraphs` blocks of text, enough that one
/// render takes long enough for a burst to still be in flight when the second
/// tenant arrives. Generated rather than a fixture so the weight is tunable
/// here and no engine input changes.
fn heavy_render_body(paragraphs: usize) -> String {
    let mut html = String::from("<html><body>");
    for i in 0..paragraphs {
        html.push_str(&format!(
            "<p class=\"t\">Paragraph {i}: sazba, řádkování a dělení slov — \
             a long-enough line of prose to force real layout work in the \
             engine rather than a trivial one-box page.</p>"
        ));
    }
    html.push_str("</body></html>");
    let css = ".t { font-size: 11pt; line-height: 1.45; margin: 0 0 6pt 0; }";
    render_body(&html, css, &HashMap::new())
}

/// An app tuned to a small service page ceiling.
fn app_with_page_ceiling(max_pages: u32) -> axum::Router {
    let mut config = Config::from_env();
    config.store_max_bytes = 256 * 1024 * 1024;
    config.max_pages = max_pages;
    build_app(AppState::new(config).expect("memory store always builds"))
}

/// Everything a test needs to observe about one response: its status, **every**
/// response header, and the body.
#[derive(Debug)]
struct Observed {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    #[allow(dead_code)]
    body: Vec<u8>,
}

/// Send one request and capture the whole response.
async fn send(app: &axum::Router, method: &str, uri: &str, body: Body) -> Observed {
    let mut builder = Request::builder().method(method).uri(uri);
    if method == "POST" {
        builder = builder.header("content-type", "application/json");
    }
    let resp = app
        .clone()
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap();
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

/// One response header as a string, or `None` when absent.
fn header_of(obs: &Observed, name: &str) -> Option<String> {
    obs.headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
}

/// Build an app whose asset store is the durable **disk** backend rooted at
/// `root` (with the in-memory hot cache in front). Used to prove assets
/// survive a process-restart simulation through the full HTTP router.
fn disk_app(root: &std::path::Path) -> axum::Router {
    let mut config = Config::from_env();
    config.store_backend = "disk".to_owned();
    config.store_disk_root = root.to_path_buf();
    config.store_max_bytes = 256 * 1024 * 1024;
    build_app(AppState::new(config).expect("disk store builds over a fresh root"))
}

/// Build an app whose **async-job results** are stored durably (Issue 444):
/// `OTISK_JOB_RESULT_STORE=shared` over the disk asset backend at `root`. Used
/// to prove `…/result` is byte-identical when the bytes live in the durable
/// store rather than inline in the job record.
fn disk_results_app(root: &std::path::Path) -> axum::Router {
    let mut config = Config::from_env();
    config.store_backend = "disk".to_owned();
    config.store_disk_root = root.to_path_buf();
    config.store_max_bytes = 256 * 1024 * 1024;
    config.job_result_store = "shared".to_owned();
    build_app(AppState::new(config).expect("disk + shared result store builds"))
}

/// Build an app with an explicit in-flight render asset-copy byte budget
/// (`OTISK_MAX_RENDER_ASSET_BYTES`), roomy store + per-asset caps otherwise, so
/// the byte-aware admission tests have a known bound.
fn app_with_asset_budget(budget_bytes: u64) -> axum::Router {
    let mut config = Config::from_env();
    config.store_max_bytes = 256 * 1024 * 1024;
    config.max_render_asset_bytes = budget_bytes;
    build_app(AppState::new(config).expect("memory store always builds"))
}

/// A unique scratch dir under the OS temp root, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let p =
            std::env::temp_dir().join(format!("otisk-api-disk-{}-{nanos}-{n}", std::process::id()));
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Lowercase-hex SHA-256 of `bytes` — the content address a client computes.
fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    let digest = h.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Absolute path to a fixture under `crates/otisk` (a sibling crate). Walks up
/// from this crate's manifest dir to the workspace root, then down into otisk.
fn otisk_fixture(rel: &str) -> PathBuf {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR")); // crates/otisk-server
    let workspace = manifest
        .parent()
        .and_then(std::path::Path::parent)
        .expect("crates/otisk-server has a workspace-root grandparent");
    workspace.join("crates/otisk").join(rel)
}

fn read_fixture(rel: &str) -> String {
    let p = otisk_fixture(rel);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("read fixture {}: {e}", p.display()))
}

/// `PUT /assets/{sha}` with `bytes`; returns the status.
async fn put_asset(app: &axum::Router, bytes: &[u8], key: &str) -> StatusCode {
    let req = Request::builder()
        .method("PUT")
        .uri(format!("/assets/{key}"))
        .body(Body::from(bytes.to_vec()))
        .unwrap();
    app.clone().oneshot(req).await.unwrap().status()
}

/// `HEAD /assets/{key}`; returns the status.
async fn head_asset(app: &axum::Router, key: &str) -> StatusCode {
    let req = Request::builder()
        .method("HEAD")
        .uri(format!("/assets/{key}"))
        .body(Body::empty())
        .unwrap();
    app.clone().oneshot(req).await.unwrap().status()
}

/// `POST /render` with a JSON body; returns `(status, content_type, body_bytes)`.
async fn post_render(app: &axum::Router, json: &str) -> (StatusCode, Option<String>, Vec<u8>) {
    let req = Request::builder()
        .method("POST")
        .uri("/render")
        .header("content-type", "application/json")
        .body(Body::from(json.to_owned()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let content_type = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let body = resp
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .to_vec();
    (status, content_type, body)
}

/// Build a `POST /render` JSON body from html/css and a `{url: sha}` map.
fn render_body(html: &str, css: &str, assets: &HashMap<String, String>) -> String {
    let req = serde_json::json!({
        "html": html,
        "css": css,
        "assets": assets,
    });
    serde_json::to_string(&req).unwrap()
}

/// Assert `pdf` is a structurally valid PDF document (parses + has pages).
fn assert_valid_pdf(pdf: &[u8]) {
    assert!(pdf.starts_with(b"%PDF-"), "PDF must start with %PDF- magic");
    let doc = lopdf::Document::load_mem(pdf).expect("server PDF must parse as a valid document");
    assert!(
        doc.get_pages().keys().count() >= 1,
        "PDF must contain at least one page"
    );
}

// ---------------------------------------------------------------------------
// Asset lifecycle: PUT / HEAD
// ---------------------------------------------------------------------------

#[tokio::test]
async fn put_asset_stores_201_then_re_put_200() {
    let app = app();
    let bytes = b"a small asset body";
    let key = sha256_hex(bytes);

    // First PUT: created.
    assert_eq!(put_asset(&app, bytes, &key).await, StatusCode::CREATED);
    // Re-PUT identical content: idempotent no-op.
    assert_eq!(put_asset(&app, bytes, &key).await, StatusCode::OK);
}

#[tokio::test]
async fn put_asset_wrong_hash_is_400() {
    let app = app();
    let bytes = b"the real body";
    // Deliberately use the hash of *different* content as the path key.
    let wrong_key = sha256_hex(b"some other content");
    assert_eq!(
        put_asset(&app, bytes, &wrong_key).await,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn put_asset_over_cap_is_413() {
    // Cap the per-asset body at 16 bytes; upload 64.
    let app = app_with_caps(16, 4096);
    let bytes = vec![0u8; 64];
    let key = sha256_hex(&bytes);
    assert_eq!(
        put_asset(&app, &bytes, &key).await,
        StatusCode::PAYLOAD_TOO_LARGE
    );
}

#[tokio::test]
async fn head_asset_200_when_present_404_when_absent() {
    let app = app();
    let bytes = b"head test body";
    let key = sha256_hex(bytes);

    // Absent before upload.
    assert_eq!(head_asset(&app, &key).await, StatusCode::NOT_FOUND);
    // Present after upload.
    assert_eq!(put_asset(&app, bytes, &key).await, StatusCode::CREATED);
    assert_eq!(head_asset(&app, &key).await, StatusCode::OK);
    // A malformed key is reported absent (404), not 400.
    assert_eq!(
        head_asset(&app, "not-a-valid-hash").await,
        StatusCode::NOT_FOUND
    );
}

// ---------------------------------------------------------------------------
// Persistent (disk) backend: survives a process-restart simulation
// ---------------------------------------------------------------------------

#[tokio::test]
async fn disk_backend_asset_survives_process_restart() {
    // ACCEPTANCE (435): with OTISK_STORE_BACKEND=disk, an asset PUT through the
    // HTTP API survives a "process restart" — dropping the whole app + state
    // and rebuilding a fresh app over the SAME disk root. HEAD still reports it
    // present, exactly as a horizontally-scaled / rolling deploy needs.
    let dir = TempDir::new();
    let bytes = b"durable asset bytes that must outlive a restart";
    let key = sha256_hex(bytes);

    // First "process": upload the asset, confirm it's present.
    {
        let app = disk_app(dir.path());
        assert_eq!(put_asset(&app, bytes, &key).await, StatusCode::CREATED);
        assert_eq!(head_asset(&app, &key).await, StatusCode::OK);
    } // app + AppState (and the in-memory hot cache) dropped — process exits.

    // Second "process": a brand-new app over the same root. The in-memory
    // cache tier starts cold, so a present HEAD can only come from the durable
    // disk tier.
    let restarted = disk_app(dir.path());
    assert_eq!(
        head_asset(&restarted, &key).await,
        StatusCode::OK,
        "asset must survive the restart via the durable disk backend"
    );
    // A re-PUT of identical content is the idempotent 200 (already present on
    // disk), proving the durable tier — not just a warm cache — held it.
    assert_eq!(put_asset(&restarted, bytes, &key).await, StatusCode::OK);
}

#[tokio::test]
async fn unknown_store_backend_fails_fast() {
    // ACCEPTANCE (435): a misconfigured backend is a hard startup error, never
    // a silent fallback. `AppState::new` returns the error; `serve` aborts.
    let mut config = Config::from_env();
    config.store_backend = "bogus-backend".to_owned();
    // `AppState` isn't `Debug`, so match rather than `expect_err`.
    let err = match AppState::new(config) {
        Err(e) => e,
        Ok(_) => panic!("unknown backend must fail fast, not build a store"),
    };
    assert!(
        err.to_string().contains("bogus-backend"),
        "the startup error must name the bad backend; got: {err}"
    );
}

// ---------------------------------------------------------------------------
// Render happy path + parity
// ---------------------------------------------------------------------------

#[tokio::test]
async fn render_no_assets_returns_valid_pdf() {
    let app = app();
    let html = read_fixture("tests/fixtures/hello.html");
    let css = read_fixture("tests/fixtures/hello.css");
    let body = render_body(&html, &css, &HashMap::new());

    let (status, content_type, pdf) = post_render(&app, &body).await;
    assert_eq!(status, StatusCode::OK, "render body: {body}");
    assert_eq!(content_type.as_deref(), Some("application/pdf"));
    assert_valid_pdf(&pdf);
}

#[tokio::test]
async fn render_matches_direct_engine_byte_for_byte() {
    // PARITY ASSERTION: the server adds zero layout difference. For an
    // existing wasm_parity fixture rendered with the SAME inputs, the
    // server's RGB-mode PDF must equal a direct otisk::Engine render. The
    // server is the same Engine call — the only differences are transport.
    let app = app();
    let html = read_fixture("tests/fixtures/hello.html");
    let css = read_fixture("tests/fixtures/hello.css");

    // Server render (no assets, default options — exactly what the CLI/Engine
    // produce with the default builder).
    let body = render_body(&html, &css, &HashMap::new());
    let (status, _ct, server_pdf) = post_render(&app, &body).await;
    assert_eq!(status, StatusCode::OK);

    // Direct engine render with the default builder (the CLI/Engine baseline).
    let engine = otisk::Engine::builder()
        .build()
        .expect("default engine builds");
    let direct = engine.render(&html, &css).expect("direct render succeeds");

    assert_eq!(
        server_pdf, direct.bytes,
        "server PDF must be byte-identical to a direct Engine render of the same inputs"
    );
}

#[tokio::test]
async fn render_embeds_uploaded_font() {
    // A render that resolves `seed-font.ttf` through the asset path must embed
    // that face. The font_face_load fixture registers the bundled Noto Sans
    // bytes under `seed-font.ttf`; we upload those exact bytes and assert the
    // emitted PDF carries an embedded FontFile (a font subset stream).
    let app = app();
    let html = read_fixture("tests/fixtures/visual/font_face_load.html");
    let css = read_fixture("tests/fixtures/visual/font_face_load.css");
    let font_bytes = otisk::text::DEFAULT_FONT_BYTES.to_vec();
    let font_key = sha256_hex(&font_bytes);

    // Upload the font asset.
    assert_eq!(
        put_asset(&app, &font_bytes, &font_key).await,
        StatusCode::CREATED
    );

    // Render referencing it by the document URL → content hash.
    let mut assets = HashMap::new();
    assets.insert("seed-font.ttf".to_owned(), font_key);
    let body = render_body(&html, &css, &assets);

    let (status, content_type, pdf) = post_render(&app, &body).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(content_type.as_deref(), Some("application/pdf"));
    assert_valid_pdf(&pdf);

    // An embedded TrueType font subset writes a /FontFile2 stream (PDF 1.7
    // §9.9). The engine subsets the uploaded face, so the marker is present
    // only because the asset resolved through the store.
    assert!(
        contains(&pdf, b"/FontFile2"),
        "render must embed the uploaded font as a /FontFile2 stream"
    );
}

#[tokio::test]
async fn render_embeds_uploaded_image() {
    // A render that references uploaded images must embed them as image
    // XObjects. The image_embed fixture references a PNG and a JPEG.
    let app = app();
    let html = read_fixture("tests/fixtures/visual/image_embed.html");
    let css = read_fixture("tests/fixtures/visual/image_embed.css");
    let png = std::fs::read(otisk_fixture("tests/fixtures/visual/assets/logo.png")).unwrap();
    let jpg = std::fs::read(otisk_fixture("tests/fixtures/visual/assets/photo.jpg")).unwrap();
    let png_key = sha256_hex(&png);
    let jpg_key = sha256_hex(&jpg);

    assert_eq!(put_asset(&app, &png, &png_key).await, StatusCode::CREATED);
    assert_eq!(put_asset(&app, &jpg, &jpg_key).await, StatusCode::CREATED);

    let mut assets = HashMap::new();
    assets.insert("assets/logo.png".to_owned(), png_key);
    assets.insert("assets/photo.jpg".to_owned(), jpg_key);
    let body = render_body(&html, &css, &assets);

    let (status, _ct, pdf) = post_render(&app, &body).await;
    assert_eq!(status, StatusCode::OK);
    assert_valid_pdf(&pdf);

    // Embedded raster images write `/Subtype /Image` XObjects; the JPEG passes
    // through as `/DCTDecode`. Both prove the uploaded bytes resolved through
    // the store and were embedded.
    assert!(
        contains(&pdf, b"/Subtype /Image"),
        "render must embed uploaded images as /Subtype /Image XObjects"
    );
    assert!(
        contains(&pdf, b"/DCTDecode"),
        "the uploaded JPEG must embed via /DCTDecode (passthrough)"
    );
}

// ---------------------------------------------------------------------------
// Render error paths
// ---------------------------------------------------------------------------

#[tokio::test]
async fn render_missing_asset_is_422_naming_the_hash() {
    let app = app();
    let html = read_fixture("tests/fixtures/visual/font_face_load.html");
    let css = read_fixture("tests/fixtures/visual/font_face_load.css");

    // Reference a hash that was never uploaded.
    let absent = sha256_hex(b"this asset was never PUT");
    let mut assets = HashMap::new();
    assets.insert("seed-font.ttf".to_owned(), absent.clone());
    let body = render_body(&html, &css, &assets);

    let (status, _ct, resp) = post_render(&app, &body).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    // The body lists the missing hash so the client can PUT it and retry.
    let text = String::from_utf8_lossy(&resp);
    assert!(
        text.contains(&absent),
        "422 body must name the missing hash {absent}; got: {text}"
    );
    assert!(
        text.contains("seed-font.ttf"),
        "422 body should name the referencing URL; got: {text}"
    );
}

#[tokio::test]
async fn render_oversized_body_is_413() {
    // Cap the render body at 256 bytes; send a much larger HTML blob.
    let app = app_with_caps(4096, 256);
    let big_html = format!("<p>{}</p>", "x".repeat(4096));
    let body = render_body(&big_html, "", &HashMap::new());
    assert!(body.len() > 256, "test body must exceed the cap");

    let (status, _ct, _resp) = post_render(&app, &body).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn healthz_is_200_ok() {
    let app = app();
    let req = Request::builder()
        .uri("/healthz")
        .body(Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    // Issue 467 — the body became JSON so a consumer can assert engine
    // parity at boot. Deliberate change: it was the bare string `ok`.
    // The container HEALTHCHECK (`curl -fsS`) keys off the status code
    // only, so it is unaffected.
    let v: serde_json::Value = serde_json::from_slice(&body).expect("healthz body is JSON");
    assert_eq!(v["status"], "ok");
}

/// Issue 467 — `/healthz` reports the engine version and build identity.
///
/// The consumer pins `@otisk/preview` and this service independently and
/// nothing enforced that they match; a skew silently voids the
/// native↔WASM byte-parity guarantee their preview rests on. These are
/// the values they assert against.
#[tokio::test]
async fn issue467_healthz_reports_engine_version_and_build() {
    let app = app();
    let req = Request::builder()
        .uri("/healthz")
        .body(Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let v: serde_json::Value = serde_json::from_slice(&body).expect("healthz body is JSON");

    let version = v["engine_version"]
        .as_str()
        .expect("engine_version is a string");
    assert!(!version.is_empty());
    assert_eq!(
        version,
        otisk::ENGINE_VERSION,
        "the route must report the shared constant, not a second copy that can drift",
    );
    // An untagged build must say so rather than claim a release number.
    if option_env!("OTISK_RELEASE_VERSION").is_none() {
        assert!(
            version.ends_with("+dev"),
            "an untagged build must not report a plausible release version (got {version})",
        );
    }
    assert!(v["build"].as_str().is_some(), "build identity is reported");
}

/// Issue 472 — `/healthz` reports the **HTTP-surface revision**.
///
/// `engine_version` certifies render parity; it says nothing about whether a
/// request that worked yesterday still works, because the HTTP surface rides
/// along on the release tag with no contract of its own. This is the number
/// that answers that second question, and it must be an integer (a semver
/// triple would invite a compatibility-range argument this service is far too
/// young to have).
#[tokio::test]
async fn issue472_healthz_reports_http_surface_revision() {
    let app = app();
    let req = Request::builder()
        .uri("/healthz")
        .body(Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.into_body().collect().await.unwrap().to_bytes();

    // ACCEPTANCE (472): `status` is still the FIRST field. Serde serialises in
    // declaration order, so this is checked on the raw bytes rather than on
    // the parsed map (which is unordered) — probes that grep the body prefix
    // predate the JSON body and must keep working.
    let text = std::str::from_utf8(&body).expect("healthz body is UTF-8");
    assert!(
        text.starts_with(r#"{"status":"#),
        "status must stay the first field; got: {text}"
    );

    let v: serde_json::Value = serde_json::from_slice(&body).expect("healthz body is JSON");
    let revision = v["http_surface_revision"]
        .as_u64()
        .expect("http_surface_revision is an integer, not a string or a semver triple");
    assert!(
        revision >= 1,
        "the revision is monotonically increasing from 1; got {revision}"
    );
    assert_eq!(
        revision,
        u64::from(otisk_server::HTTP_SURFACE_REVISION),
        "the route must report the one crate constant, not a second copy that can drift",
    );
}

/// Issue 472 — the boot-time assertion a consumer performs, executable.
///
/// This is the recipe documented in `docs/http-api.md`: read `/healthz` once
/// at startup and check **both** numbers, because they answer different
/// questions. Asserting only `engine_version` is the exact failure this issue
/// exists to prevent — 1.7.0 kept every render byte-identical and still turned
/// `{"format":"pdf","dpi":300}` from a silent no-op into a `400`.
#[tokio::test]
async fn issue472_boot_assertion_recipe_catches_a_surface_skew() {
    /// What a consumer compiles in: the engine build they ship a WASM half
    /// for, and the HTTP surface their client code was written against.
    struct Expected {
        engine_version: &'static str,
        http_surface_revision: u32,
    }

    /// The consumer's check. `Ok(())` on a match; the `Err` names which half
    /// is skewed, because the remedies differ — an engine skew means the
    /// browser preview is lying, a surface skew means requests may be
    /// rejected.
    fn assert_compatible(health: &serde_json::Value, want: &Expected) -> Result<(), String> {
        let got_version = health["engine_version"].as_str().unwrap_or_default();
        if got_version != want.engine_version {
            return Err(format!(
                "engine skew: server {got_version}, expected {}",
                want.engine_version
            ));
        }
        // A pre-472 build reports no revision at all: unknown surface, not
        // revision 0.
        let Some(got_rev) = health["http_surface_revision"].as_u64() else {
            return Err("pre-472 build: HTTP surface unknown".to_owned());
        };
        if got_rev != u64::from(want.http_surface_revision) {
            return Err(format!(
                "HTTP surface skew: server revision {got_rev}, client built for {}",
                want.http_surface_revision
            ));
        }
        Ok(())
    }

    let app = app();
    let req = Request::builder()
        .uri("/healthz")
        .body(Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let health: serde_json::Value = serde_json::from_slice(&body).expect("healthz body is JSON");

    // A client built against this build passes.
    let matching = Expected {
        engine_version: otisk::ENGINE_VERSION,
        http_surface_revision: otisk_server::HTTP_SURFACE_REVISION,
    };
    assert_eq!(assert_compatible(&health, &matching), Ok(()));

    // The point of the second number: the engine version agrees — render
    // parity holds, the preview is trustworthy — and the check still fails,
    // because the client was written against an older request contract.
    let surface_skew = Expected {
        engine_version: otisk::ENGINE_VERSION,
        http_surface_revision: otisk_server::HTTP_SURFACE_REVISION + 1,
    };
    let err = assert_compatible(&health, &surface_skew)
        .expect_err("a surface skew must fail even when engine_version matches");
    assert!(err.contains("HTTP surface skew"), "got: {err}");

    // And a pre-472 server (no field) is reported as unknown rather than
    // silently treated as a match.
    let mut pre_472 = health.clone();
    pre_472
        .as_object_mut()
        .expect("healthz body is a JSON object")
        .remove("http_surface_revision");
    let err = assert_compatible(&pre_472, &matching)
        .expect_err("a build that reports no revision must not pass as compatible");
    assert!(err.contains("pre-472"), "got: {err}");
}

/// Sub-slice search over the raw PDF bytes — the inspection style the otisk
/// test suite uses to assert embedded fonts / images.
fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

// ---------------------------------------------------------------------------
// Async render-job path (Issue 437): submit / poll / collect
// ---------------------------------------------------------------------------

/// `POST /render/jobs` with a JSON body; returns `(status, location, json_body)`.
async fn post_job(
    app: &axum::Router,
    json: &str,
) -> (StatusCode, Option<String>, serde_json::Value) {
    let req = Request::builder()
        .method("POST")
        .uri("/render/jobs")
        .header("content-type", "application/json")
        .body(Body::from(json.to_owned()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let location = resp
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let body = resp
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .to_vec();
    let json = serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
    (status, location, json)
}

/// `GET /render/jobs/{id}`; returns `(status, json_body)`.
async fn poll_job(app: &axum::Router, id: &str) -> (StatusCode, serde_json::Value) {
    let req = Request::builder()
        .method("GET")
        .uri(format!("/render/jobs/{id}"))
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let body = resp
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .to_vec();
    let json = serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
    (status, json)
}

/// `GET /render/jobs/{id}/result`; returns `(status, content_type, bytes)`.
async fn collect_result(app: &axum::Router, id: &str) -> (StatusCode, Option<String>, Vec<u8>) {
    let req = Request::builder()
        .method("GET")
        .uri(format!("/render/jobs/{id}/result"))
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let ct = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let body = resp
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .to_vec();
    (status, ct, body)
}

/// Poll a job until it leaves `queued`/`running`, returning its terminal status
/// string. Bounded so a hung worker fails the test rather than hanging it.
async fn poll_until_terminal(app: &axum::Router, id: &str) -> String {
    for _ in 0..600 {
        let (status, body) = poll_job(app, id).await;
        assert_eq!(status, StatusCode::OK, "poll body: {body}");
        let s = body["status"].as_str().unwrap().to_owned();
        if s == "done" || s == "failed" {
            return s;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("job {id} never reached a terminal state");
}

#[tokio::test]
async fn submit_job_returns_202_immediately_with_location() {
    // ACCEPTANCE (437): POST /render/jobs returns 202 + a job id IMMEDIATELY —
    // no render on the request thread; an immediate poll shows queued/running.
    let app = app();
    let html = read_fixture("tests/fixtures/hello.html");
    let css = read_fixture("tests/fixtures/hello.css");
    let body = render_body(&html, &css, &HashMap::new());

    let (status, location, json) = post_job(&app, &body).await;
    assert_eq!(
        status,
        StatusCode::ACCEPTED,
        "submit must be 202; got {json}"
    );
    assert_eq!(json["status"], "queued");
    let id = json["job_id"].as_str().expect("202 body carries a job_id");
    assert_eq!(
        location.as_deref(),
        Some(format!("/render/jobs/{id}").as_str()),
        "Location header must point at the job"
    );

    // An immediate poll shows the job still in flight (not yet done) — proof the
    // submit didn't block on the render.
    let (poll_status, poll_body) = poll_job(&app, id).await;
    assert_eq!(poll_status, StatusCode::OK);
    let s = poll_body["status"].as_str().unwrap();
    assert!(
        s == "queued" || s == "running" || s == "done",
        "immediate poll status was {s:?}"
    );
}

#[tokio::test]
async fn async_result_is_byte_identical_to_sync_render() {
    // ACCEPTANCE (437): the load-bearing parity gate. GET …/result for given
    // inputs is byte-for-byte identical to the sync POST /render for the same
    // inputs (and to a direct Engine render — the v1 parity fixture).
    let app = app();
    let html = read_fixture("tests/fixtures/hello.html");
    let css = read_fixture("tests/fixtures/hello.css");
    let body = render_body(&html, &css, &HashMap::new());

    // Sync render (the stable default).
    let (sync_status, _ct, sync_pdf) = post_render(&app, &body).await;
    assert_eq!(sync_status, StatusCode::OK);
    assert_valid_pdf(&sync_pdf);

    // Async render via the job path.
    let (status, _loc, json) = post_job(&app, &body).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let id = json["job_id"].as_str().unwrap().to_owned();
    assert_eq!(poll_until_terminal(&app, &id).await, "done");

    let (rstatus, ct, async_pdf) = collect_result(&app, &id).await;
    assert_eq!(rstatus, StatusCode::OK);
    assert_eq!(ct.as_deref(), Some("application/pdf"));
    assert_eq!(
        async_pdf, sync_pdf,
        "async job result must be byte-identical to the sync POST /render"
    );

    // And to a direct Engine render (transitively the v1 parity baseline).
    let engine = otisk::Engine::builder().build().expect("engine builds");
    let direct = engine.render(&html, &css).expect("direct render");
    assert_eq!(async_pdf, direct.bytes);
}

#[tokio::test]
async fn durable_result_store_returns_byte_identical_pdf() {
    // ACCEPTANCE (444): with OTISK_JOB_RESULT_STORE=shared the result PDF lives
    // in the durable asset store, yet `…/result` still returns the byte-identical
    // PDF — equal to both the inline (memory) async path and a direct Engine
    // render of the same inputs.
    let dir = TempDir::new();
    let app = disk_results_app(dir.path());
    let html = read_fixture("tests/fixtures/hello.html");
    let css = read_fixture("tests/fixtures/hello.css");
    let body = render_body(&html, &css, &HashMap::new());

    let (status, _loc, json) = post_job(&app, &body).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let id = json["job_id"].as_str().unwrap().to_owned();
    assert_eq!(poll_until_terminal(&app, &id).await, "done");

    // The done poll still advertises size + content_hash from the (lightweight)
    // metadata — without materialising the durable bytes.
    let (_ps, done) = poll_job(&app, &id).await;
    assert!(done["size"].as_u64().unwrap() > 0);
    assert_eq!(done["content_hash"].as_str().unwrap().len(), 64);

    let (rstatus, ct, durable_pdf) = collect_result(&app, &id).await;
    assert_eq!(rstatus, StatusCode::OK);
    assert_eq!(ct.as_deref(), Some("application/pdf"));
    assert_valid_pdf(&durable_pdf);

    // Byte-identical to a direct Engine render — the durable round-trip changes
    // nothing about the bytes.
    let engine = otisk::Engine::builder().build().expect("engine builds");
    let direct = engine.render(&html, &css).expect("direct render");
    assert_eq!(
        durable_pdf, direct.bytes,
        "durable-store result must be byte-identical to a direct render"
    );
    // And the advertised hash matches the collected bytes.
    assert_eq!(
        done["content_hash"].as_str().unwrap(),
        sha256_hex(&durable_pdf)
    );
}

#[test]
fn unknown_job_result_store_is_a_hard_startup_error() {
    // ACCEPTANCE (444): like OTISK_STORE_BACKEND, an unknown OTISK_JOB_RESULT_STORE
    // fails fast at construction rather than silently falling back.
    let mut config = Config::from_env();
    config.job_result_store = "bogus".to_owned();
    let err = match AppState::new(config) {
        Err(e) => e,
        Ok(_) => panic!("an unknown result-store selection must fail startup"),
    };
    assert!(
        err.to_string().contains("OTISK_JOB_RESULT_STORE"),
        "the error must name the bad knob: {err}"
    );
}

#[tokio::test]
async fn job_status_transitions_queued_to_done() {
    // ACCEPTANCE (437): a worker renders the job; polling transitions
    // queued/running → done, and the done poll carries size + content_hash +
    // result location.
    let app = app();
    let html = read_fixture("tests/fixtures/hello.html");
    let css = read_fixture("tests/fixtures/hello.css");
    let body = render_body(&html, &css, &HashMap::new());

    let (_s, _loc, json) = post_job(&app, &body).await;
    let id = json["job_id"].as_str().unwrap().to_owned();
    assert_eq!(poll_until_terminal(&app, &id).await, "done");

    let (_status, done) = poll_job(&app, &id).await;
    assert_eq!(done["status"], "done");
    assert!(done["size"].as_u64().unwrap() > 0, "done poll reports size");
    assert_eq!(done["content_hash"].as_str().unwrap().len(), 64);
    assert_eq!(
        done["result_location"].as_str(),
        Some(format!("/render/jobs/{id}/result").as_str())
    );

    // The advertised content_hash matches the actual collected bytes.
    let (_rs, _ct, pdf) = collect_result(&app, &id).await;
    assert_eq!(done["content_hash"].as_str().unwrap(), sha256_hex(&pdf));
}

#[tokio::test]
async fn failed_render_surfaces_status_failed_with_structured_error() {
    // ACCEPTANCE (437): a failed render → status: failed + the same structured
    // error shape (code + message) as the sync 500 body. We drive a failure
    // with a missing asset reference. (Submit validates assets synchronously,
    // exactly like POST /render, so this is a 422 at submit — proving the
    // async path's failure shape matches the sync route's.)
    let app = app();
    let html = read_fixture("tests/fixtures/visual/font_face_load.html");
    let css = read_fixture("tests/fixtures/visual/font_face_load.css");
    let absent = sha256_hex(b"never uploaded for the async path");
    let mut assets = HashMap::new();
    assets.insert("seed-font.ttf".to_owned(), absent.clone());
    let body = render_body(&html, &css, &assets);

    let (status, _loc, json) = post_job(&app, &body).await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "a missing-asset submit fails synchronously with the same 422 the sync route returns"
    );
    assert_eq!(json["error"], "missing_assets");
    assert!(
        json.to_string().contains(&absent),
        "the error body names the missing hash, like the sync route"
    );
}

#[tokio::test]
async fn queued_job_assets_survive_eviction_pressure() {
    // ACCEPTANCE (437): the pin moved INTO the job. A PUT flood that would evict
    // an asset a queued job references must NOT break the job — the job still
    // renders to done and embeds the (pinned) font.
    //
    // Tiny store budget so eviction is aggressive; a single render worker so the
    // submitted job sits queued while we flood the store with unrelated assets.
    let mut config = Config::from_env();
    config.store_max_bytes = 256 * 1024; // small: forces LRU eviction under the flood
    config.job_workers = 1;
    let app = build_app(AppState::new(config).expect("memory store builds"));

    let html = read_fixture("tests/fixtures/visual/font_face_load.html");
    let css = read_fixture("tests/fixtures/visual/font_face_load.css");
    let font_bytes = otisk::text::DEFAULT_FONT_BYTES.to_vec();
    let font_key = sha256_hex(&font_bytes);
    assert_eq!(
        put_asset(&app, &font_bytes, &font_key).await,
        StatusCode::CREATED
    );

    let mut assets = HashMap::new();
    assets.insert("seed-font.ttf".to_owned(), font_key.clone());
    let body = render_body(&html, &css, &assets);

    // Submit the job — its PinGuard moves into the queued job at submit time.
    let (status, _loc, json) = post_job(&app, &body).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let id = json["job_id"].as_str().unwrap().to_owned();

    // Flood the store with unrelated assets that, absent the pin, would evict
    // the queued job's font (each well over the tiny budget in aggregate).
    for i in 0..256u32 {
        let junk = vec![(i & 0xff) as u8; 8 * 1024];
        let key = sha256_hex(&junk);
        let _ = put_asset(&app, &junk, &key).await;
    }

    // The job still completes and the result is a valid PDF embedding the font
    // — proof the pin held the referenced asset through the eviction flood.
    assert_eq!(poll_until_terminal(&app, &id).await, "done");
    let (rstatus, _ct, pdf) = collect_result(&app, &id).await;
    assert_eq!(rstatus, StatusCode::OK);
    assert_valid_pdf(&pdf);
    assert!(
        contains(&pdf, b"/FontFile2"),
        "the pinned font must still embed despite the eviction flood"
    );
}

/// A background sampler over the **global** render semaphore — the atomic
/// oracle for "how many renders are in flight *right now*".
///
/// `max_concurrent_renders - available_permits()` **is** the in-flight count,
/// read in one shot from the very semaphore that enforces the bound. This ticks
/// that read while the jobs drain and reports the peak.
///
/// **Do not replace this with a poll sweep** (Issue 476). The render-cap tests
/// used to reconstruct the count by walking every job with a sequential
/// `poll_job` and counting `running` — but *a sweep is not an instant*: with
/// the cap at 1, job A can finish and job B start **between** the poll of A and
/// the poll of B, so the sweep reports two renders "at once" although the
/// semaphore was never over its bound. That reconstruction failed at ~6% under
/// load, reporting a violation of an invariant that in fact held.
struct RenderCapSampler {
    stop: Arc<std::sync::atomic::AtomicBool>,
    peak: Arc<std::sync::atomic::AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl RenderCapSampler {
    /// Start sampling `admission`'s global permits against `cap`.
    fn start(admission: Arc<tokio::sync::Semaphore>, cap: usize) -> Self {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let stop = Arc::new(AtomicBool::new(false));
        let peak = Arc::new(AtomicUsize::new(0));
        let task = tokio::spawn({
            let (stop, peak) = (Arc::clone(&stop), Arc::clone(&peak));
            async move {
                loop {
                    // One read. No window between two observations to race in.
                    let in_flight = cap.saturating_sub(admission.available_permits());
                    peak.fetch_max(in_flight, Ordering::Relaxed);
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            }
        });
        Self { stop, peak, task }
    }

    /// Stop sampling and return the most renders ever seen in flight at once.
    async fn peak_in_flight(self) -> usize {
        use std::sync::atomic::Ordering;

        self.stop.store(true, Ordering::Relaxed);
        self.task.await.expect("the sampler task never panics");
        self.peak.load(Ordering::Relaxed)
    }
}

#[tokio::test]
async fn async_and_sync_share_one_global_render_cap() {
    // ACCEPTANCE (437), and the reason it is back after Issue 487: that commit
    // swapped `RenderAdmission` for a bare `Semaphore` UNDER this invariant, so
    // the one test that pinned it must outlive the type it was written against.
    // It never involved tenancy — no tokens, no tenants, just the global cap.
    //
    // async workers + the sync route share ONE global
    // concurrency bound (the render_semaphore). With the cap pinned at 1 and a
    // slowed render, a flood of async jobs cannot push total in-flight renders
    // past the bound — at no instant is more than one render in flight while
    // several jobs are queued behind it.
    //
    // "At an instant" is read from the semaphore itself, not reconstructed from
    // a sweep of per-job polls — a sweep is not an instant, and the polling
    // version of this test flaked on exactly that. See `RenderCapSampler`.
    const CAP: usize = 1;
    let mut config = Config::from_env();
    config.store_max_bytes = 256 * 1024 * 1024;
    config.max_concurrent_renders = CAP; // global cap = 1
    config.job_workers = 4; // more workers than the cap — they must still serialize
    let state = AppState::new(config).expect("memory store builds");
    // The bound the sync route takes its permit from is this same semaphore.
    let admission = Arc::clone(&state.render_admission);
    let app = build_app(state);

    let html = read_fixture("tests/fixtures/hello.html");
    let css = read_fixture("tests/fixtures/hello.css");
    let body = render_body(&html, &css, &HashMap::new());

    let sampler = RenderCapSampler::start(admission, CAP);

    // Submit several jobs back-to-back.
    let mut ids = Vec::new();
    for _ in 0..6 {
        let (status, _loc, json) = post_job(&app, &body).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        ids.push(json["job_id"].as_str().unwrap().to_owned());
    }

    // All jobs still finish (the cap serializes, it doesn't drop work).
    for id in &ids {
        assert_eq!(poll_until_terminal(&app, id).await, "done");
    }

    let max_in_flight = sampler.peak_in_flight().await;
    assert!(
        max_in_flight <= CAP,
        "global render cap is {CAP}, but observed {max_in_flight} renders in flight at once"
    );
    // …and the oracle was live: the flood really did take the GLOBAL permit —
    // the one the sync route takes too — so the bound above is not satisfied
    // vacuously by jobs that never touched it.
    assert!(
        max_in_flight >= 1,
        "never observed the global render permit held: the async flood did not go \
         through the shared bound, so the cap above was not exercised"
    );
}

#[tokio::test]
async fn a_document_over_the_service_page_ceiling_is_refused_not_truncated() {
    // ACCEPTANCE (462) — the headline regression, restored after Issue 487
    // deleted it with the tenancy tests. It never involved a tenant: it is the
    // SERVICE ceiling, on the shape the truncation bug actually lived in (no
    // quota configured at all), and 487 rewrote `PageCeiling` into a plain u32
    // underneath it.
    //
    // The engine TRUNCATES at `ResourceLimits::max_pages` rather than erroring.
    // Before 462 the server only counted pages when a tenant quota was set, so
    // with no quota — the default, and every single-trust-domain deploy — an
    // over-long document came back as `200` carrying a silently shortened PDF.
    // A caller had no way to tell a complete document from a cut-off one, which
    // for a print engine means sending a partial job to press.
    let app = app_with_page_ceiling(2);

    // Inside the ceiling: unchanged, still a PDF.
    let (html, css) = hello();
    let ok = send(
        &app,
        "POST",
        "/render",
        Body::from(render_body(&html, &css, &HashMap::new())),
    )
    .await;
    assert_eq!(ok.status, StatusCode::OK);
    assert_valid_pdf(&ok.body);

    // Over it: a hard refusal, and NOT a truncated PDF.
    let refused = send(&app, "POST", "/render", Body::from(heavy_render_body(120))).await;
    assert_eq!(
        refused.status,
        StatusCode::FORBIDDEN,
        "over the service ceiling must be 403, not a 200 with a short PDF: {}",
        String::from_utf8_lossy(&refused.body)
    );
    let body: serde_json::Value =
        serde_json::from_slice(&refused.body).expect("the 403 carries a JSON error body");
    assert_eq!(
        body["error"], "page_limit_exceeded",
        "`OTISK_MAX_PAGES` is the only page ceiling, so it is the binding one"
    );
    assert!(
        body["message"]
            .as_str()
            .unwrap()
            .contains("OTISK_MAX_PAGES"),
        "the message must name the knob an operator can actually raise: {body}"
    );
    assert!(
        header_of(&refused, "retry-after").is_none(),
        "a hard ceiling: the same document always produces the same page count"
    );
    assert!(
        !refused.body.starts_with(b"%PDF-"),
        "the truncated PDF must never be returned"
    );
}

#[tokio::test]
async fn the_service_ceiling_is_enforced_on_the_async_path_too() {
    // A caller must not be able to dodge the ceiling by switching transport —
    // the same parity Issue 437 holds to.
    let app = app_with_page_ceiling(2);
    let (status, _loc, json) = post_job(&app, &heavy_render_body(120)).await;
    assert_eq!(status, StatusCode::ACCEPTED, "submit body: {json}");
    let id = json["job_id"].as_str().unwrap().to_owned();
    assert_eq!(poll_until_terminal(&app, &id).await, "failed");
    let (_status, rec) = poll_job(&app, &id).await;
    assert_eq!(
        rec["error"], "page_limit_exceeded",
        "the async worker must apply the identical ceiling: {rec}"
    );
}

#[tokio::test]
async fn expired_or_unknown_job_is_404() {
    // ACCEPTANCE (437): results expire per OTISK_JOB_RETENTION_MS; an expired /
    // unknown id is 404. Drive it with a SHORT (non-zero) retention: long enough
    // to observe `done`, short enough that a brief sleep takes the result past
    // its retention window so it reaps to 404. (Only finished jobs expire — a
    // queued/running job is never reaped out from under its worker.)
    let mut config = Config::from_env();
    config.store_max_bytes = 256 * 1024 * 1024;
    config.job_retention_ms = 80; // finished jobs expire ~80ms after completion
    let app = build_app(AppState::new(config).expect("memory store builds"));

    let html = read_fixture("tests/fixtures/hello.html");
    let css = read_fixture("tests/fixtures/hello.css");
    let body = render_body(&html, &css, &HashMap::new());

    let (status, _loc, json) = post_job(&app, &body).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let id = json["job_id"].as_str().unwrap().to_owned();
    // Observe the job reach `done` while still inside its retention window.
    assert_eq!(poll_until_terminal(&app, &id).await, "done");

    // Sleep past the retention window, then the finished job reaps to 404 on the
    // next access — both the poll and the result routes.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let (poll_status, pbody) = poll_job(&app, &id).await;
    assert_eq!(poll_status, StatusCode::NOT_FOUND, "expired poll: {pbody}");
    assert_eq!(pbody["error"], "job_not_found");
    let (rstatus, _ct, _bytes) = collect_result(&app, &id).await;
    assert_eq!(rstatus, StatusCode::NOT_FOUND);

    // A never-minted id is the same 404.
    let (unknown_status, _ub) = poll_job(&app, &"0".repeat(32)).await;
    assert_eq!(unknown_status, StatusCode::NOT_FOUND);
}

// ---------------------------------------------------------------------------
// Structured error bodies for extractor-level failures (413 / bad JSON)
// ---------------------------------------------------------------------------

/// `PUT /assets/{sha}` returning the full `(status, json_body)` so tests can
/// assert the structured error shape, not just the status.
async fn put_asset_full(
    app: &axum::Router,
    bytes: &[u8],
    key: &str,
) -> (StatusCode, serde_json::Value) {
    let req = Request::builder()
        .method("PUT")
        .uri(format!("/assets/{key}"))
        .body(Body::from(bytes.to_vec()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let body = resp
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .to_vec();
    let json = serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
    (status, json)
}

#[tokio::test]
async fn oversized_asset_413_carries_the_structured_error_body() {
    // The 413 must be the structured `{ error, message }` JSON (via the
    // ApiBytes extractor), not axum's plain-text default — the error contract
    // holds on EVERY non-2xx.
    let app = app_with_caps(16, 4096);
    let bytes = vec![0u8; 64];
    let key = sha256_hex(&bytes);
    let (status, body) = put_asset_full(&app, &bytes, &key).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(body["error"], "payload_too_large");
    assert!(
        body["message"].as_str().unwrap_or_default().contains("16"),
        "message should name the configured cap: {body}"
    );
}

#[tokio::test]
async fn oversized_render_413_carries_the_structured_error_body() {
    let app = app_with_caps(4096, 256);
    let big_html = format!("<p>{}</p>", "x".repeat(4096));
    let body = render_body(&big_html, "", &HashMap::new());
    let (status, _ct, resp) = post_render(&app, &body).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    let json: serde_json::Value = serde_json::from_slice(&resp).expect("413 body must be JSON");
    assert_eq!(json["error"], "payload_too_large");
}

#[tokio::test]
async fn malformed_render_json_is_a_structured_400() {
    // Bad JSON goes through the ApiJson extractor → the structured
    // `bad_request` body, same shape as an unknown-option 400.
    let app = app();
    let (status, _ct, resp) = post_render(&app, "{ this is not json").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let json: serde_json::Value = serde_json::from_slice(&resp).expect("400 body must be JSON");
    assert_eq!(json["error"], "bad_request");
}

// ---------------------------------------------------------------------------
// Durable-write failure surfaces as 503 (never a lying 201)
// ---------------------------------------------------------------------------

/// An [`otisk_server::store::AssetStore`] whose writes always fail — the
/// "durable backend down" fixture. `contains` answers `false` (nothing was
/// retained), so the 503-vs-201 distinction rests entirely on `try_put`.
struct FailingWriteStore;

#[async_trait::async_trait]
impl otisk_server::store::AssetStore for FailingWriteStore {
    async fn get(&self, _key: &otisk_server::store::StoreKey) -> Option<axum::body::Bytes> {
        None
    }
    async fn contains(&self, _key: &otisk_server::store::StoreKey) -> bool {
        false
    }
    async fn put(
        &self,
        _key: otisk_server::store::StoreKey,
        _bytes: axum::body::Bytes,
    ) -> otisk_server::store::PutOutcome {
        otisk_server::store::PutOutcome::Created
    }
    async fn size(
        &self,
        _key: &otisk_server::store::StoreKey,
    ) -> Result<Option<u64>, otisk_server::store::StoreError> {
        Ok(None)
    }
    async fn try_put(
        &self,
        _key: otisk_server::store::StoreKey,
        _bytes: axum::body::Bytes,
    ) -> Result<otisk_server::store::PutOutcome, otisk_server::store::StoreError> {
        Err(otisk_server::store::StoreError {
            backend: "disk",
            source: "simulated write outage".to_owned(),
        })
    }
}

#[tokio::test]
async fn failed_durable_write_is_503_store_unavailable_not_201() {
    // ACCEPTANCE: when the durable backend cannot persist an upload, the
    // client gets a retryable 503 — never a 201 for bytes that would silently
    // vanish on eviction/restart.
    use std::sync::Arc;

    let mut config = Config::from_env();
    config.store_max_bytes = 256 * 1024 * 1024;
    let mut state = AppState::new(config).expect("memory store always builds");
    state.store = Arc::new(otisk_server::store::SharedStore::new(
        Arc::new(FailingWriteStore) as Arc<dyn otisk_server::store::AssetStore>,
        Arc::new(otisk_server::store::NoPin) as Arc<dyn otisk_server::store::Pinnable>,
    ));
    let app = build_app(state);

    let bytes = b"bytes the backend will drop";
    let key = sha256_hex(bytes);
    let (status, body) = put_asset_full(&app, bytes, &key).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"], "store_unavailable");
}

// ---------------------------------------------------------------------------
// Async job queue is bounded: overflow is a 429, not unbounded RAM
// ---------------------------------------------------------------------------

#[tokio::test]
async fn submit_beyond_queue_bound_is_429_queue_full() {
    // ACCEPTANCE: with the queue full, a submit is rejected with the
    // structured 429 and creates no job. Workers are frozen (0 workers) so
    // the queue cannot drain under the test.
    let mut config = Config::from_env();
    config.store_max_bytes = 256 * 1024 * 1024;
    config.job_workers = 0; // freeze the queue: nothing drains it
    config.job_queue_max = 2;
    let app = build_app(AppState::new(config).expect("memory store always builds"));

    let body = render_body("<p>queued</p>", "", &HashMap::new());
    // The first `job_queue_max` submits are accepted…
    for i in 0..2 {
        let (status, _loc, resp) = post_job(&app, &body).await;
        assert_eq!(status, StatusCode::ACCEPTED, "submit #{i} fits the queue");
        assert_eq!(resp["status"], "queued");
    }
    // …the next one is bounced with the structured 429.
    let (status, location, resp) = post_job(&app, &body).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(resp["error"], "queue_full");
    assert!(location.is_none(), "a rejected submit mints no job id");
}

// ---------------------------------------------------------------------------
// Byte-aware render admission: the in-flight asset-copy budget bounds MEMORY,
// not just render count (finding A). Over-whole-budget is a deterministic 413;
// in-budget concurrent renders all succeed.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn render_assets_over_whole_budget_is_413_render_assets_too_large() {
    // ACCEPTANCE (A): a referenced asset set larger than the ENTIRE
    // OTISK_MAX_RENDER_ASSET_BYTES budget can never be admitted, so it fails
    // deterministically with the structured 413 — never a hang on a byte
    // reservation it could never satisfy. The count semaphore alone would have
    // let this render through and copied the whole set into RAM.
    let font_bytes = otisk::text::DEFAULT_FONT_BYTES.to_vec();
    let font_key = sha256_hex(&font_bytes);
    assert!(
        font_bytes.len() as u64 > 1024,
        "fixture font must exceed the tiny budget for this test to be meaningful"
    );

    // Budget far below the font, but the store + per-asset PUT caps stay roomy
    // so the upload itself still succeeds — only render admission rejects it.
    let app = app_with_asset_budget(1024);
    assert_eq!(
        put_asset(&app, &font_bytes, &font_key).await,
        StatusCode::CREATED
    );

    let html = read_fixture("tests/fixtures/visual/font_face_load.html");
    let css = read_fixture("tests/fixtures/visual/font_face_load.css");
    let mut assets = HashMap::new();
    assets.insert("seed-font.ttf".to_owned(), font_key);
    let body = render_body(&html, &css, &assets);

    let (status, _ct, resp) = post_render(&app, &body).await;
    assert_eq!(
        status,
        StatusCode::PAYLOAD_TOO_LARGE,
        "an asset set over the whole budget must be 413"
    );
    let json: serde_json::Value =
        serde_json::from_slice(&resp).expect("413 body must be structured JSON");
    assert_eq!(json["error"], "render_assets_too_large");
    assert!(
        json["message"]
            .as_str()
            .unwrap_or_default()
            .contains("OTISK_MAX_RENDER_ASSET_BYTES"),
        "message must name the budget knob: {json}"
    );

    // The same over-budget submit fails synchronously on the async path too
    // (prepare_render runs at submit), so no job is ever created.
    let (jstatus, jloc, jjson) = post_job(&app, &body).await;
    assert_eq!(jstatus, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(jjson["error"], "render_assets_too_large");
    assert!(jloc.is_none(), "an over-budget submit mints no job id");
}

#[tokio::test]
async fn concurrent_renders_within_asset_budget_all_succeed() {
    // ACCEPTANCE (A): with a budget sized to hold several concurrent copies of
    // the referenced asset, a burst of async renders all pass admission and
    // finish — the byte budget throttles peak memory without spuriously
    // rejecting in-budget work, and it releases as each render completes.
    let font_bytes = otisk::text::DEFAULT_FONT_BYTES.to_vec();
    let font_key = sha256_hex(&font_bytes);

    // Budget = 8× the font: comfortably admits every job's single-font set, and
    // several at once.
    let budget = (font_bytes.len() as u64) * 8;
    let app = app_with_asset_budget(budget);
    assert_eq!(
        put_asset(&app, &font_bytes, &font_key).await,
        StatusCode::CREATED
    );

    let html = read_fixture("tests/fixtures/visual/font_face_load.html");
    let css = read_fixture("tests/fixtures/visual/font_face_load.css");
    let mut assets = HashMap::new();
    assets.insert("seed-font.ttf".to_owned(), font_key);
    let body = render_body(&html, &css, &assets);

    // Submit more jobs than the budget could hold simultaneously; every one must
    // still reach `done` (in-budget jobs are never rejected — they wait, if
    // needed, then run as the budget frees).
    let mut ids = Vec::new();
    for _ in 0..6 {
        let (status, _loc, json) = post_job(&app, &body).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        ids.push(json["job_id"].as_str().unwrap().to_owned());
    }
    for id in &ids {
        assert_eq!(poll_until_terminal(&app, id).await, "done");
        let (rstatus, _ct, pdf) = collect_result(&app, id).await;
        assert_eq!(rstatus, StatusCode::OK);
        assert_valid_pdf(&pdf);
        assert!(
            contains(&pdf, b"/FontFile2"),
            "each in-budget render must still embed the referenced font"
        );
    }
}

// ---------------------------------------------------------------------------
// Async-job completion webhooks + the egress (SSRF) policy (Issue 443)
//
// Every test here binds a **loopback** receiver on an ephemeral port, so the
// suite never touches the network — and the fact that a loopback target is
// reachable at all is itself part of the contract under test: it requires an
// explicit `127.0.0.1/32` CIDR in the allow-list, which is exactly the
// "a test deployment may legitimately allow 127.0.0.1" escape hatch.
// ---------------------------------------------------------------------------

use std::sync::{Arc, Mutex};
use std::time::Duration;

/// One request the capture receiver saw.
#[derive(Clone, Debug)]
struct Captured {
    method: String,
    path: String,
    content_type: Option<String>,
    body_len: usize,
    json: serde_json::Value,
}

/// How the capture receiver answers.
#[derive(Clone)]
enum Reply {
    /// `200 {"ok":true}` — the happy receiver.
    Ok,
    /// A fixed status (the `500` used for the retry / don't-break-the-job test).
    Status(StatusCode),
    /// `302` pointing at another URL — the redirect that must NOT be followed.
    Redirect(String),
    /// Sleep, then `200` — the wedged receiver.
    Slow(Duration),
    /// `200` with an effectively endless body — the receiver that tries to
    /// stream gigabytes back into the worker.
    Endless,
}

/// An in-process HTTP receiver on an ephemeral loopback port that records every
/// request it is sent. This is the "local capture server / fake" the acceptance
/// criteria call for; nothing here reaches outside the machine.
#[derive(Clone)]
struct Capture {
    addr: std::net::SocketAddr,
    hits: Arc<Mutex<Vec<Captured>>>,
}

impl Capture {
    /// Bind + serve, returning once the port is known.
    async fn spawn(reply: Reply) -> Self {
        let hits: Arc<Mutex<Vec<Captured>>> = Arc::new(Mutex::new(Vec::new()));
        let state: CaptureState = (Arc::clone(&hits), Arc::new(reply));
        let app = axum::Router::new()
            .fallback(capture_handler)
            .with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self { addr, hits }
    }

    /// The `http://` URL of a path on this receiver.
    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }

    /// Same receiver, addressed by the `localhost` NAME rather than the literal
    /// — the shape the resolved-address gate has to police.
    fn localhost_url(&self, path: &str) -> String {
        format!("http://localhost:{}{path}", self.addr.port())
    }

    fn hits(&self) -> Vec<Captured> {
        self.hits.lock().unwrap().clone()
    }

    /// Wait (bounded) until at least `n` requests have arrived, returning them.
    /// Fails the test rather than hanging it.
    async fn wait_for(&self, n: usize, within: Duration) -> Vec<Captured> {
        let deadline = std::time::Instant::now() + within;
        loop {
            let hits = self.hits();
            if hits.len() >= n {
                return hits;
            }
            if std::time::Instant::now() >= deadline {
                panic!("expected {n} callback request(s); saw {}", hits.len());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

/// The capture receiver's axum state: the request log plus the scripted reply.
type CaptureState = (Arc<Mutex<Vec<Captured>>>, Arc<Reply>);

/// The receiver's request handler: record, then answer per the script.
async fn capture_handler(
    axum::extract::State((hits, reply)): axum::extract::State<CaptureState>,
    req: Request<Body>,
) -> axum::response::Response {
    use axum::response::IntoResponse;

    let method = req.method().to_string();
    let path = req.uri().path().to_owned();
    let content_type = req
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let body = req.into_body().collect().await.unwrap().to_bytes();
    hits.lock().unwrap().push(Captured {
        method,
        path,
        content_type,
        body_len: body.len(),
        json: serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null),
    });

    match reply.as_ref() {
        Reply::Ok => (StatusCode::OK, "{\"ok\":true}").into_response(),
        Reply::Status(s) => (*s, "nope").into_response(),
        Reply::Redirect(to) => (
            StatusCode::FOUND,
            [(axum::http::header::LOCATION, to.clone())],
            "redirecting",
        )
            .into_response(),
        Reply::Slow(d) => {
            tokio::time::sleep(*d).await;
            (StatusCode::OK, "{}").into_response()
        }
        Reply::Endless => {
            // 8 KiB chunks, forever (with a yield between so this stays cheap).
            // A client that did not bound its read would never stop.
            let stream = futures::stream::unfold((), |()| async {
                tokio::time::sleep(Duration::from_millis(1)).await;
                Some((
                    Ok::<_, std::io::Error>(bytes::Bytes::from_static(&[b'x'; 8192])),
                    (),
                ))
            });
            (StatusCode::OK, Body::from_stream(stream)).into_response()
        }
    }
}

/// An app with callbacks enabled for `allow`, and fast timings so the retry /
/// timeout tests don't dominate the suite.
fn callback_app(allow: &[&str]) -> axum::Router {
    callback_app_tuned(allow, 1_000, 3, 20)
}

/// As [`callback_app`] with explicit per-attempt timeout / attempt count /
/// base backoff.
fn callback_app_tuned(
    allow: &[&str],
    timeout_ms: u64,
    attempts: u32,
    backoff_ms: u64,
) -> axum::Router {
    build_app(
        callback_state(allow, timeout_ms, attempts, backoff_ms)
            .expect("memory store + a valid allow-list always build"),
    )
}

/// The `AppState` behind [`callback_app_tuned`], exposed so the misconfiguration
/// test can assert on the construction error.
fn callback_state(
    allow: &[&str],
    timeout_ms: u64,
    attempts: u32,
    backoff_ms: u64,
) -> Result<AppState, otisk_server::store::StoreError> {
    let mut config = Config::from_env();
    config.store_max_bytes = 256 * 1024 * 1024;
    config.callback_allow = allow.iter().map(|s| (*s).to_owned()).collect();
    config.callback_timeout_ms = timeout_ms;
    config.callback_max_attempts = attempts;
    config.callback_backoff_ms = backoff_ms;
    AppState::new(config)
}

/// A submit body carrying `callback_url`.
fn render_body_with_callback(html: &str, css: &str, callback_url: &str) -> String {
    serde_json::to_string(&serde_json::json!({
        "html": html,
        "css": css,
        "assets": {},
        "callback_url": callback_url,
    }))
    .unwrap()
}

/// The stock hello fixture pair.
fn hello() -> (String, String) {
    (
        read_fixture("tests/fixtures/hello.html"),
        read_fixture("tests/fixtures/hello.css"),
    )
}

#[tokio::test]
async fn callback_delivers_a_link_not_the_pdf_bytes() {
    // ACCEPTANCE (443): a completed job with a configured, ALLOWED callback_url
    // POSTs the notification to a local capture receiver — and the payload is
    // the five-field link contract, not megabytes of PDF.
    let capture = Capture::spawn(Reply::Ok).await;
    let app = callback_app(&["127.0.0.1/32"]);
    let (html, css) = hello();
    let body = render_body_with_callback(&html, &css, &capture.url("/hook"));

    let (status, _loc, json) = post_job(&app, &body).await;
    assert_eq!(status, StatusCode::ACCEPTED, "submit body: {json}");
    let id = json["job_id"].as_str().unwrap().to_owned();
    assert_eq!(poll_until_terminal(&app, &id).await, "done");

    let hits = capture.wait_for(1, Duration::from_secs(10)).await;
    assert_eq!(hits.len(), 1, "exactly one delivery on the happy path");
    let hit = &hits[0];
    assert_eq!(hit.method, "POST");
    assert_eq!(hit.path, "/hook");
    assert_eq!(hit.content_type.as_deref(), Some("application/json"));

    // The five-field contract.
    assert_eq!(hit.json["job_id"].as_str(), Some(id.as_str()));
    assert_eq!(hit.json["status"], "done");
    assert_eq!(hit.json["content_hash"].as_str().unwrap().len(), 64);
    assert!(hit.json["size"].as_u64().unwrap() > 0);
    assert_eq!(
        hit.json["result_location"].as_str(),
        Some(format!("/render/jobs/{id}/result").as_str())
    );

    // LINK, don't push: the notification is tiny next to the PDF it points at.
    let (rstatus, ct, pdf) = collect_result(&app, &id).await;
    assert_eq!(rstatus, StatusCode::OK);
    assert_eq!(ct.as_deref(), Some("application/pdf"));
    assert_valid_pdf(&pdf);
    assert!(
        hit.body_len < 512 && hit.body_len < pdf.len(),
        "the callback body must be a pointer ({} bytes), not the {}-byte PDF",
        hit.body_len,
        pdf.len()
    );
    // …and the hash it advertised is the hash of what `…/result` serves.
    assert_eq!(hit.json["content_hash"].as_str().unwrap(), sha256_hex(&pdf));
}

#[tokio::test]
async fn empty_allow_list_rejects_callback_url_with_zero_egress() {
    // ACCEPTANCE (443 Task 4) — DENY BY DEFAULT. With OTISK_CALLBACK_ALLOW
    // unset/empty the feature does not exist: the submit is a clear 400 and the
    // receiver never sees a single packet.
    let capture = Capture::spawn(Reply::Ok).await;
    let app = app(); // stock config → empty callback allow-list
    let (html, css) = hello();
    let body = render_body_with_callback(&html, &css, &capture.url("/hook"));

    let (status, _loc, json) = post_job(&app, &body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {json}");
    assert_eq!(json["error"], "callback_url_rejected");
    assert!(
        json["message"]
            .as_str()
            .unwrap()
            .contains("OTISK_CALLBACK_ALLOW"),
        "the 400 must name the knob that turns the feature on: {json}"
    );

    // Give any (non-existent) delivery task ample time to misbehave.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        capture.hits().is_empty(),
        "no egress may occur when the allow-list is empty"
    );

    // …and the polling path is completely unaffected.
    let (ok_status, _l, ok_json) = post_job(&app, &render_body(&html, &css, &HashMap::new())).await;
    assert_eq!(ok_status, StatusCode::ACCEPTED, "body: {ok_json}");
}

#[tokio::test]
async fn internal_callback_targets_are_refused_at_submit() {
    // ACCEPTANCE (443 Task 2): loopback / RFC-1918 / CGNAT / link-local — and
    // specifically the cloud metadata endpoint — are refused, with a name-only
    // allow-list in force (so the refusal is the egress policy, not an empty
    // configuration).
    let app = callback_app(&["hooks.example.com"]);
    let (html, css) = hello();
    for internal in [
        "http://169.254.169.254/latest/meta-data/",
        "http://[fd00::1]/hook",
        "http://127.0.0.1:9/hook",
        "http://10.0.0.1/hook",
        "http://172.16.0.1/hook",
        "http://192.168.1.1/hook",
        "http://100.64.0.1/hook",
        "http://[::1]:9/hook",
        "http://0.0.0.0/hook",
        // Userinfo bypass: an allow-listed name in front of an internal host.
        "http://hooks.example.com@169.254.169.254/",
    ] {
        let body = render_body_with_callback(&html, &css, internal);
        let (status, _loc, json) = post_job(&app, &body).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "{internal} must be refused at submit; got {json}"
        );
        assert_eq!(json["error"], "callback_url_rejected", "for {internal}");
    }
}

#[tokio::test]
async fn allow_listed_name_resolving_to_a_blocked_address_is_refused() {
    // ACCEPTANCE (443 Task 2), the crux: a host-name allow-list is NOT SSRF
    // protection. `localhost` IS on the allow-list here and the URL is still
    // refused, because the name RESOLVES to loopback — the stand-in for
    // `evil.example.com IN A 169.254.169.254`, using the one name guaranteed to
    // resolve inward on every CI host without touching the network.
    let capture = Capture::spawn(Reply::Ok).await;
    let (html, css) = hello();

    let name_only = callback_app(&["localhost"]);
    let body = render_body_with_callback(&html, &css, &capture.localhost_url("/hook"));
    let (status, _loc, json) = post_job(&name_only, &body).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "an allow-listed NAME pointing at a blocked address must be refused; got {json}"
    );
    assert_eq!(json["error"], "callback_url_rejected");
    assert!(
        json["message"].as_str().unwrap().contains("resolves to"),
        "the refusal must name the RESOLVED address, proving the address gate ran: {json}"
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        capture.hits().is_empty(),
        "a refused submit must produce no egress at all"
    );

    // The very same name + URL is accepted once loopback is EXPLICITLY
    // allow-listed — which proves the refusal above came from the resolved-
    // address gate, not from the name gate, and that the policy can express the
    // legitimate test-deployment case.
    let opted_in = callback_app(&["localhost", "127.0.0.0/8", "::1/128"]);
    let (status, _loc, json) = post_job(&opted_in, &body).await;
    assert_eq!(
        status,
        StatusCode::ACCEPTED,
        "an explicit loopback CIDR must let the same name through; got {json}"
    );
}

#[tokio::test]
async fn a_redirect_is_never_followed() {
    // ACCEPTANCE (443): a 302 must not be chased. Both receivers are loopback
    // and BOTH are permitted by the allow-list, so the only thing that can keep
    // the second one silent is the client refusing to follow redirects.
    let secret = Capture::spawn(Reply::Ok).await;
    let receiver = Capture::spawn(Reply::Redirect(secret.url("/pwned"))).await;
    let app = callback_app_tuned(&["127.0.0.1/32"], 1_000, 3, 20);
    let (html, css) = hello();
    let body = render_body_with_callback(&html, &css, &receiver.url("/hook"));

    let (status, _loc, json) = post_job(&app, &body).await;
    assert_eq!(status, StatusCode::ACCEPTED, "body: {json}");
    let id = json["job_id"].as_str().unwrap().to_owned();
    assert_eq!(poll_until_terminal(&app, &id).await, "done");

    receiver.wait_for(1, Duration::from_secs(10)).await;
    // Long enough for three attempts + backoff to have run their course.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        secret.hits().is_empty(),
        "the redirect target must NEVER be contacted; saw {:?}",
        secret.hits()
    );
    assert_eq!(
        receiver.hits().len(),
        1,
        "a 3xx is the receiver's final answer — not retried"
    );

    // The job is untouched by any of it.
    let (rstatus, _ct, pdf) = collect_result(&app, &id).await;
    assert_eq!(rstatus, StatusCode::OK);
    assert_valid_pdf(&pdf);
}

#[tokio::test]
async fn failing_callback_host_retries_then_leaves_the_result_collectable() {
    // ACCEPTANCE (443): a 5xx callback host does not break the job — the result
    // is still collectable via GET …/result — and the retry budget is bounded.
    let capture = Capture::spawn(Reply::Status(StatusCode::INTERNAL_SERVER_ERROR)).await;
    let app = callback_app_tuned(&["127.0.0.1/32"], 1_000, 3, 20);
    let (html, css) = hello();
    let body = render_body_with_callback(&html, &css, &capture.url("/hook"));

    let (status, _loc, json) = post_job(&app, &body).await;
    assert_eq!(status, StatusCode::ACCEPTED, "body: {json}");
    let id = json["job_id"].as_str().unwrap().to_owned();
    assert_eq!(poll_until_terminal(&app, &id).await, "done");

    // The result is collectable regardless of the callback's fate.
    let (rstatus, ct, pdf) = collect_result(&app, &id).await;
    assert_eq!(rstatus, StatusCode::OK);
    assert_eq!(ct.as_deref(), Some("application/pdf"));
    assert_valid_pdf(&pdf);

    // Exactly the configured attempt budget, then it gives up.
    capture.wait_for(3, Duration::from_secs(10)).await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(
        capture.hits().len(),
        3,
        "retries must stop at OTISK_CALLBACK_MAX_ATTEMPTS"
    );

    // …and the poll body is still the normal `done`.
    let (_ps, done) = poll_job(&app, &id).await;
    assert_eq!(done["status"], "done");
}

#[tokio::test]
async fn a_wedged_callback_host_never_blocks_the_worker() {
    // ACCEPTANCE (443 Task 3): delivery is best-effort and detached. With ONE
    // worker and a receiver that never answers, an INLINE delivery would cost
    // ~(4s + 1s + 4s + 2s + 4s) ≈ 15s per job — two jobs would take ~30s. The
    // detached path finishes both renders immediately.
    let capture = Capture::spawn(Reply::Slow(Duration::from_secs(60))).await;
    let mut config = Config::from_env();
    config.store_max_bytes = 256 * 1024 * 1024;
    config.callback_allow = vec!["127.0.0.1/32".to_owned()];
    config.callback_timeout_ms = 4_000;
    config.callback_max_attempts = 3;
    config.callback_backoff_ms = 1_000;
    config.job_workers = 1; // one worker: wedging it would be unmissable
    let app = build_app(AppState::new(config).expect("memory store always builds"));

    let (html, css) = hello();
    let body = render_body_with_callback(&html, &css, &capture.url("/hook"));

    let started = std::time::Instant::now();
    let mut ids = Vec::new();
    for _ in 0..2 {
        let (status, _loc, json) = post_job(&app, &body).await;
        assert_eq!(status, StatusCode::ACCEPTED, "body: {json}");
        ids.push(json["job_id"].as_str().unwrap().to_owned());
    }
    for id in &ids {
        assert_eq!(poll_until_terminal(&app, id).await, "done");
        let (rstatus, _ct, pdf) = collect_result(&app, id).await;
        assert_eq!(rstatus, StatusCode::OK, "result must stay collectable");
        assert_valid_pdf(&pdf);
    }
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(10),
        "a dead callback host wedged the worker: two jobs took {elapsed:?} \
         (inline delivery would be ~30s; detached delivery is ~0s)"
    );
}

#[tokio::test]
async fn the_callback_response_read_is_bounded() {
    // ACCEPTANCE (443 Task 3): a malicious receiver must not be able to stream
    // gigabytes into the worker. The receiver here answers 200 and then streams
    // forever; a client that read the whole body would never finish, would time
    // out, and would retry — landing on 3 requests. A BOUNDED read stops at the
    // cap, treats the 200 as delivered, and makes exactly ONE request.
    let capture = Capture::spawn(Reply::Endless).await;
    let mut config = Config::from_env();
    config.store_max_bytes = 256 * 1024 * 1024;
    config.callback_allow = vec!["127.0.0.1/32".to_owned()];
    config.callback_timeout_ms = 1_000;
    config.callback_max_attempts = 3;
    config.callback_backoff_ms = 20;
    config.callback_max_response_bytes = 1024;
    let app = build_app(AppState::new(config).expect("memory store always builds"));

    let (html, css) = hello();
    let body = render_body_with_callback(&html, &css, &capture.url("/hook"));
    let (status, _loc, json) = post_job(&app, &body).await;
    assert_eq!(status, StatusCode::ACCEPTED, "body: {json}");
    let id = json["job_id"].as_str().unwrap().to_owned();
    assert_eq!(poll_until_terminal(&app, &id).await, "done");

    capture.wait_for(1, Duration::from_secs(10)).await;
    // Well past 3 attempts' worth of timeout + backoff had the read been
    // unbounded.
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(
        capture.hits().len(),
        1,
        "an endless response body must be cut off at the cap and counted as \
         delivered, not read until the attempt times out"
    );
    let (rstatus, _ct, pdf) = collect_result(&app, &id).await;
    assert_eq!(rstatus, StatusCode::OK);
    assert_valid_pdf(&pdf);
}

#[tokio::test]
async fn absent_callback_url_is_unchanged_437_behaviour() {
    // ACCEPTANCE (443 Task 4) — the non-regression gate. With callbacks ENABLED
    // and a receiver listening, a submit that carries no callback_url behaves
    // exactly like Issue 437: 202 → poll → collect, byte-identical output, and
    // not one outbound request.
    let capture = Capture::spawn(Reply::Ok).await;
    let app = callback_app(&["127.0.0.1/32"]);
    let (html, css) = hello();
    let body = render_body(&html, &css, &HashMap::new());

    let (status, loc, json) = post_job(&app, &body).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let id = json["job_id"].as_str().unwrap().to_owned();
    assert_eq!(loc.as_deref(), Some(format!("/render/jobs/{id}").as_str()));
    assert_eq!(poll_until_terminal(&app, &id).await, "done");

    let (rstatus, ct, pdf) = collect_result(&app, &id).await;
    assert_eq!(rstatus, StatusCode::OK);
    assert_eq!(ct.as_deref(), Some("application/pdf"));
    let engine = otisk::Engine::builder().build().expect("engine builds");
    let direct = engine.render(&html, &css).expect("direct render");
    assert_eq!(pdf, direct.bytes, "polling-only output must be unchanged");

    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        capture.hits().is_empty(),
        "a job with no callback_url must produce no egress"
    );
}

#[tokio::test]
async fn sync_render_rejects_callback_url_instead_of_ignoring_it() {
    // The sync route has nothing to notify about — the caller is holding the
    // response. Saying so beats accepting a field that silently does nothing.
    let app = callback_app(&["127.0.0.1/32"]);
    let (html, css) = hello();
    let body = render_body_with_callback(&html, &css, "http://127.0.0.1:9/hook");
    let (status, _ct, raw) = post_render(&app, &body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let json: serde_json::Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(json["error"], "callback_url_rejected");
    assert!(json["message"]
        .as_str()
        .unwrap()
        .contains("POST /render/jobs"));
}

#[test]
fn malformed_callback_allow_entry_is_a_hard_startup_error() {
    // Like OTISK_STORE_BACKEND, a typo in the egress allow-list aborts startup
    // rather than silently widening or narrowing a security control.
    let err = match callback_state(&["10.0.0.0/33"], 1_000, 3, 20) {
        Err(e) => e,
        Ok(_) => panic!("a malformed allow-list entry must fail startup"),
    };
    assert!(
        err.to_string().contains("OTISK_CALLBACK_ALLOW"),
        "the error must name the bad knob: {err}"
    );
}

// ---------------------------------------------------------------------------
// Issue 464 — `OTISK_FONT_DIR` provisioning
// ---------------------------------------------------------------------------

/// Build an app whose engine is provisioned from a font directory.
fn font_dir_app(dir: &std::path::Path) -> axum::Router {
    let mut config = Config::from_env();
    config.store_max_bytes = 256 * 1024 * 1024;
    config.font_dir = Some(dir.to_path_buf());
    build_app(AppState::new(config).expect("memory store always builds"))
}

/// Issue 464 — a render whose only usable face came from `OTISK_FONT_DIR`,
/// with **no `@font-face` rule and no uploaded asset** in the request.
///
/// Provisions the *variable* Noto Sans under the family `Noto Sans`, which
/// is deliberately NOT one of the bundled cache families (the bundle
/// registers its default under `GsEngine Default`). So without the
/// directory the family is unknown and the text falls back to the bundled
/// static face; with it, the variable face is embedded instead — a
/// different font program, hence different bytes.
///
/// Note the trap this test was rewritten to avoid: the obvious choice —
/// provisioning `NotoSansHebrew-Regular.ttf` and rendering Hebrew — cannot
/// discriminate, because that file is **byte-identical** to the face the
/// engine already bundles, so both renders embed the same program whichever
/// one wins.
#[tokio::test]
async fn issue464_font_dir_provisions_faces_without_font_face_rule() {
    let dir = TempDir::new();
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/letterhead/assets/NotoSans-VariableFont_wdth_wght.ttf");
    std::fs::copy(&src, dir.path().join("variable.ttf")).expect("copy face");

    let html = "<!doctype html><html><body>\
        <p style=\"font-family:'Noto Sans';font-size:24px\">Provisioned</p>\
        </body></html>";
    let body = render_body(html, "", &HashMap::new());

    let (status, _, provisioned) = post_render(&font_dir_app(dir.path()), &body).await;
    assert_eq!(status, StatusCode::OK, "provisioned render must succeed");
    assert_valid_pdf(&provisioned);

    let (status, _, bare) = post_render(&app(), &body).await;
    assert_eq!(status, StatusCode::OK);
    assert_ne!(
        provisioned, bare,
        "the directory-provisioned face must change the output — otherwise it was never used",
    );
}

/// A font directory that does not exist must not take the service down:
/// the server still boots and renders with the bundled faces.
#[tokio::test]
async fn issue464_missing_font_dir_is_not_fatal() {
    let app = font_dir_app(std::path::Path::new("/nonexistent/otisk-fonts"));
    let body = render_body(
        "<!doctype html><html><body><p>x</p></body></html>",
        "",
        &HashMap::new(),
    );
    let (status, _, pdf) = post_render(&app, &body).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "a bad font dir must not break rendering"
    );
    assert_valid_pdf(&pdf);
}

// ---------------------------------------------------------------------------
// Issue 466 — render straight into the object store
// ---------------------------------------------------------------------------

/// The artifact is written to the store and the response is small JSON —
/// **no artwork in the response body at all**.
///
/// The read direction was already key-based (`assets` references content
/// by `sha256`, so stored bytes are not re-sent per render); this closes
/// the write direction, so with the `s3` backend a poster-sized PDF never
/// transits the caller's runtime in either direction.
#[tokio::test]
async fn issue466_store_output_returns_a_key_not_the_pdf() {
    let app = app();
    let html = "<!doctype html><html><body><p>stored</p></body></html>";

    // Baseline: the inline shape still returns the PDF itself.
    let inline_body = render_body(html, "", &HashMap::new());
    let (status, ctype, inline_pdf) = post_render(&app, &inline_body).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ctype.as_deref(), Some("application/pdf"));
    assert!(inline_pdf.starts_with(b"%PDF-"));

    // Store shape: same document, `store_output: true`.
    let stored_req = serde_json::json!({
        "html": html,
        "css": "",
        "assets": {},
        "store_output": true,
    });
    let (status, ctype, body) =
        post_render(&app, &serde_json::to_string(&stored_req).unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        ctype.as_deref().unwrap_or_default().contains("json"),
        "store_output must answer JSON, got {ctype:?}",
    );
    assert!(
        !body.starts_with(b"%PDF-"),
        "the PDF must NOT be in the body"
    );
    assert!(
        body.len() < 512,
        "the response must be small (got {} bytes) — the whole point is that \
         artwork does not travel through the caller",
        body.len(),
    );

    let v: serde_json::Value = serde_json::from_slice(&body).expect("JSON body");
    let sha = v["sha256"].as_str().expect("sha256 reported");
    let size = v["bytes"].as_u64().expect("bytes reported");
    let key = v["key"].as_str().expect("object key reported");

    // The stored artifact must be byte-identical to the inline one, and its
    // hash must actually address it.
    assert_eq!(
        sha,
        sha256_hex(&inline_pdf),
        "stored artifact differs from the inline render"
    );
    assert_eq!(size as usize, inline_pdf.len());
    assert!(
        key.ends_with(sha),
        "the reported object path must address the artifact ({key} vs {sha})",
    );

    // And it is really in the store: HEAD by content hash finds it.
    let req = Request::builder()
        .method("HEAD")
        .uri(format!("/assets/{sha}"))
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "the render's artifact must be present in the store under its hash",
    );
}

/// The inline shape is untouched by the new field: omitting it renders
/// byte-identically to a request that predates the field entirely.
#[tokio::test]
async fn issue466_inline_shape_is_unchanged() {
    let app = app();
    let html = "<!doctype html><html><body><p>unchanged</p></body></html>";
    let (_, _, a) = post_render(&app, &render_body(html, "", &HashMap::new())).await;
    let explicit = serde_json::json!({
        "html": html, "css": "", "assets": {}, "store_output": false,
    });
    let (_, _, b) = post_render(&app, &serde_json::to_string(&explicit).unwrap()).await;
    assert_eq!(a, b, "store_output:false must equal the field being absent");
}

// ---------------------------------------------------------------------------
// Issue 468 — an unsupported `format` is refused, not silently ignored
// ---------------------------------------------------------------------------

fn render_body_with_format(html: &str, format: &str) -> String {
    serde_json::to_string(&serde_json::json!({
        "html": html,
        "css": "",
        "assets": {},
        "options": { "format": format },
    }))
    .unwrap()
}

/// A `format` this server cannot produce must be a `415`, **not** a `200`
/// carrying a PDF.
///
/// Measured on v1.6.1 before the fix: `200`, `content-type:
/// application/pdf`, `%PDF-1.7`. A consumer storing the response at
/// `<label>.<format>` therefore wrote PDF bytes to a `.png` key and
/// recorded `format: 'png'`, with nothing to detect short of sniffing
/// magic bytes. Asserting the body is NOT a PDF is the load-bearing half
/// of this test — a status check alone would pass on a `4xx` that still
/// somehow returned one.
#[tokio::test]
async fn issue468_unsupported_format_is_refused_not_silently_ignored() {
    let app = app();
    let html = "<!doctype html><html><body><p>x</p></body></html>";
    // `png` / `jpeg` moved to the supported set in Issue 469; what this test
    // guards is the *refusal*, so it now uses formats that are still outside
    // it. The property is unchanged and still the point: a format this
    // server cannot produce never comes back as a PDF under a `200`.
    for format in ["webp", "avif", "tiff", "gif", "WEBP", "  webp  "] {
        let (status, _, body) = post_render(&app, &render_body_with_format(html, format)).await;
        assert_eq!(
            status,
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "format {format:?} must be refused with 415",
        );
        assert!(
            !body.starts_with(b"%PDF-"),
            "format {format:?} must NOT return a PDF — that is the corruption trap",
        );
        let v: serde_json::Value = serde_json::from_slice(&body).expect("JSON error body");
        assert_eq!(v["error"], "unsupported_format", "distinguishable code");
        assert!(
            v["message"].as_str().unwrap_or_default().contains("pdf"),
            "the error must name the supported set; got {v:?}",
        );
    }
}

/// `format: "pdf"` is accepted and byte-identical to omitting the field —
/// the default path must not move.
#[tokio::test]
async fn issue468_explicit_pdf_matches_omitting_the_field() {
    let app = app();
    let html = "<!doctype html><html><body><p>x</p></body></html>";

    let (status, ctype, explicit) = post_render(&app, &render_body_with_format(html, "pdf")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ctype.as_deref(), Some("application/pdf"));

    let (_, _, omitted) = post_render(&app, &render_body(html, "", &HashMap::new())).await;
    assert_eq!(
        explicit, omitted,
        "an explicit pdf format must render identically to omitting it",
    );

    // Case and whitespace tolerance, matching the neighbouring options.
    let (status, _, _) = post_render(&app, &render_body_with_format(html, "PDF")).await;
    assert_eq!(status, StatusCode::OK, "format is case-insensitive");
}

/// The async submit route deserialises the same body, so it must refuse at
/// SUBMIT time — not accept a job that later fails, or worse, succeeds with
/// the wrong media type.
///
/// Issue 469 kept this true for `png` even after the sync route learned to
/// produce it: a job's bytes are served back under a hard-coded
/// `application/pdf`, so an accepted raster job would be the same corruption
/// trap on the other route. The refusal names the route that can.
#[tokio::test]
async fn issue468_async_submit_refuses_the_same_format() {
    let app = app();
    // `png` became a supported async format in Issue 470; what this test
    // guards is the refusal of a format NO route can produce, and that it
    // still happens synchronously at submit rather than becoming a queued job
    // that fails later.
    for format in ["webp", "avif", "tiff"] {
        let req = Request::builder()
            .method("POST")
            .uri("/render/jobs")
            .header("content-type", "application/json")
            .body(Body::from(render_body_with_format(
                "<!doctype html><html><body><p>x</p></body></html>",
                format,
            )))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "the async route must refuse {format:?} synchronously at submit",
        );
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let v: serde_json::Value = serde_json::from_slice(&body).expect("JSON error body");
        assert_eq!(v["error"], "unsupported_format");
        assert!(
            !body.starts_with(b"%PDF-"),
            "{format:?} must not yield a PDF at submit either",
        );
    }
}

// ---------------------------------------------------------------------------
// Issue 469 — PNG / JPEG output from POST /render
// ---------------------------------------------------------------------------

/// A `POST /render` body with an arbitrary `options` object.
fn render_body_with_options(html: &str, options: &serde_json::Value) -> String {
    serde_json::to_string(&serde_json::json!({
        "html": html,
        "css": "",
        "assets": {},
        "options": options,
    }))
    .unwrap()
}

/// A one-page document, rendered at a fixed page size by
/// [`raster_page_options`] so the device dimensions a given `dpi` produces
/// are arithmetic (see [`expected_px`]) rather than a guess.
const RASTER_HTML: &str = "<!doctype html><html><body><p>raster</p></body></html>";

/// The `options` object selecting a fixed 96 × 48 mm page.
fn raster_page_options(extra: serde_json::Value) -> serde_json::Value {
    let mut opts = serde_json::json!({
        "page_size": { "w_mm": 96.0, "h_mm": 48.0 },
        "margins_mm": 5.0,
    });
    let (serde_json::Value::Object(o), serde_json::Value::Object(e)) = (&mut opts, extra) else {
        panic!("options must be objects");
    };
    o.extend(e);
    opts
}

/// mm → device px at `dpi`, the same arithmetic the engine does
/// (`pt = mm × 72/25.4`, `px = round(pt × dpi/72)`).
fn expected_px(mm: f32, dpi: f32) -> u32 {
    let pt = mm * 72.0 / 25.4;
    (pt * (dpi / 72.0)).round() as u32
}

/// ACCEPTANCE (469): `format: "png"` returns a real PNG under the right
/// media type — the whole point of the issue, and the thing that was a
/// silently-wrong PDF two releases ago.
#[tokio::test]
async fn issue469_png_render_returns_a_png() {
    let app = app();
    let (status, ctype, body) = post_render(
        &app,
        &render_body_with_options(
            RASTER_HTML,
            &raster_page_options(serde_json::json!({
                "format": "png",
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "png must render");
    assert_eq!(ctype.as_deref(), Some("image/png"));
    assert_eq!(
        &body[..8],
        b"\x89PNG\r\n\x1a\n",
        "the body must be a PNG, not a PDF wearing a PNG content-type",
    );
    assert!(
        !body.starts_with(b"%PDF-"),
        "the pre-469 failure mode was PDF bytes under a raster request",
    );
}

/// ACCEPTANCE (469): `jpeg` returns a JPEG, and `jpg` is the same thing —
/// a caller mapping a filename extension onto the field sends `jpg`.
#[tokio::test]
async fn issue469_jpeg_render_returns_a_jpeg() {
    let app = app();
    for format in ["jpeg", "jpg", "JPEG"] {
        let (status, ctype, body) = post_render(
            &app,
            &render_body_with_options(
                RASTER_HTML,
                &raster_page_options(serde_json::json!({ "format": format })),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{format:?} must render");
        assert_eq!(ctype.as_deref(), Some("image/jpeg"), "for {format:?}");
        assert_eq!(&body[..2], b"\xff\xd8", "{format:?}: JPEG SOI marker");
        assert_eq!(
            &body[body.len() - 2..],
            b"\xff\xd9",
            "{format:?}: JPEG EOI marker — a truncated encode would pass a \
             magic-byte check on the head alone",
        );
    }
}

/// ACCEPTANCE (469): the raster's geometry follows the page, and `dpi` — not
/// a raw scale — is the knob. The default is 96 dpi so CSS pixels map 1:1.
#[tokio::test]
async fn issue469_dpi_drives_the_device_dimensions() {
    let app = app();
    let cases: [(Option<f32>, f32); 3] = [(None, 96.0), (Some(72.0), 72.0), (Some(150.0), 150.0)];
    for (dpi, effective) in cases {
        let mut extra = serde_json::json!({ "format": "png" });
        if let Some(d) = dpi {
            extra["dpi"] = serde_json::json!(d);
        }
        let (status, _, body) = post_render(
            &app,
            &render_body_with_options(RASTER_HTML, &raster_page_options(extra)),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "dpi {dpi:?} must render");
        let (w, h) = png_dimensions(&body);
        assert_eq!(
            (w, h),
            (expected_px(96.0, effective), expected_px(48.0, effective)),
            "dpi {dpi:?} must produce the page at {effective} dpi",
        );
    }
}

/// Read `IHDR` width/height straight out of the PNG header — deliberately
/// not through an image decoder, so the assertion is about the bytes this
/// server emitted rather than about what a decoder makes of them.
fn png_dimensions(png: &[u8]) -> (u32, u32) {
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n", "not a PNG");
    assert_eq!(&png[12..16], b"IHDR", "first chunk must be IHDR");
    let w = u32::from_be_bytes([png[16], png[17], png[18], png[19]]);
    let h = u32::from_be_bytes([png[20], png[21], png[22], png[23]]);
    (w, h)
}

/// ACCEPTANCE (469): raster and PDF agree on page size. Layout is shared, so
/// this should hold by construction — the test exists because "should hold
/// by construction" is exactly the claim worth pinning.
#[tokio::test]
async fn issue469_raster_geometry_matches_the_pdf() {
    let app = app();
    let (status, ctype, pdf) = post_render(
        &app,
        &render_body_with_options(RASTER_HTML, &raster_page_options(serde_json::json!({}))),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ctype.as_deref(), Some("application/pdf"));

    // The PDF's MediaBox, in points.
    let doc = lopdf::Document::load_mem(&pdf).expect("valid PDF");
    let page_id = *doc.get_pages().values().next().expect("one page");
    let media_box = doc
        .get_dictionary(page_id)
        .ok()
        .and_then(|d| d.get(b"MediaBox").ok())
        .and_then(|o| o.as_array().ok())
        .expect("MediaBox");
    let num = |i: usize| -> f32 {
        media_box[i]
            .as_float()
            .unwrap_or_else(|_| media_box[i].as_i64().unwrap_or(0) as f32)
    };
    let (pdf_w_pt, pdf_h_pt) = (num(2) - num(0), num(3) - num(1));

    // The same page at 72 dpi is 1 device px per point, so the two are
    // directly comparable with no conversion to argue about.
    let (_, _, png) = post_render(
        &app,
        &render_body_with_options(
            RASTER_HTML,
            &raster_page_options(serde_json::json!({ "format": "png", "dpi": 72.0 })),
        ),
    )
    .await;
    let (w, h) = png_dimensions(&png);
    assert!(
        (f64::from(w) - f64::from(pdf_w_pt)).abs() <= 1.0
            && (f64::from(h) - f64::from(pdf_h_pt)).abs() <= 1.0,
        "raster {w}x{h} px must match the PDF's {pdf_w_pt}x{pdf_h_pt} pt within \
         one pixel of rounding",
    );
}

/// ACCEPTANCE (469): an out-of-range `page` is refused with its own code and
/// the document's real page count — never clamped to the last page, which
/// would be answering a question the caller did not ask.
#[tokio::test]
async fn issue469_out_of_range_page_is_refused_not_clamped() {
    let app = app();
    let (status, _, body) = post_render(
        &app,
        &render_body_with_options(
            RASTER_HTML,
            &raster_page_options(serde_json::json!({ "format": "png", "page": 7 })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let v: serde_json::Value = serde_json::from_slice(&body).expect("JSON error body");
    assert_eq!(v["error"], "page_out_of_range", "distinguishable code");
    let message = v["message"].as_str().unwrap_or_default();
    assert!(
        message.contains('1'),
        "the refusal must carry the real page count so the caller learns the \
         range; got {message:?}",
    );
    assert!(!body.starts_with(b"\x89PNG"), "must not answer with page 0");
}

/// ACCEPTANCE (469): an over-cap `dpi` is refused with a distinguishable
/// `413` naming the dimensions it would have produced — not clamped, and not
/// allowed through to allocate the buffer.
#[tokio::test]
async fn issue469_over_cap_resolution_is_refused() {
    let mut config = Config::from_env();
    config.store_max_bytes = 256 * 1024 * 1024;
    // A deliberately tiny ceiling, so the test does not have to ask for a
    // gigabyte to prove the bound exists.
    config.max_raster_pixels = 10_000;
    let app = build_app(AppState::new(config).expect("memory store always builds"));

    let (status, _, body) = post_render(
        &app,
        &render_body_with_options(
            RASTER_HTML,
            &raster_page_options(serde_json::json!({ "format": "png", "dpi": 300.0 })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    let v: serde_json::Value = serde_json::from_slice(&body).expect("JSON error body");
    assert_eq!(v["error"], "raster_too_large", "distinguishable code");
    let message = v["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("10000") && message.contains("dpi"),
        "the refusal must name the ceiling and the knob; got {message:?}",
    );

    // Under the ceiling the same request renders — the cap is a bound, not a
    // ban on raster.
    let (status, _, _) = post_render(
        &app,
        &render_body_with_options(
            RASTER_HTML,
            &raster_page_options(serde_json::json!({ "format": "png", "dpi": 20.0 })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "a small raster still renders");
}

/// A nonsense `dpi` is refused rather than normalised. The rasteriser
/// substitutes 1.0 for a bad scale, so accepting it would answer with a
/// plausible image at a resolution nobody asked for.
#[tokio::test]
async fn issue469_invalid_dpi_is_refused() {
    let app = app();
    for dpi in [0.0, -150.0] {
        let (status, _, body) = post_render(
            &app,
            &render_body_with_options(
                RASTER_HTML,
                &raster_page_options(serde_json::json!({ "format": "png", "dpi": dpi })),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "dpi {dpi} must be refused");
        assert!(!body.starts_with(b"\x89PNG"), "dpi {dpi} must not render");
    }
}

/// The raster-only knobs are never *silently* dropped on a PDF render — the
/// failure Issue 468 was filed about, applied to the options Issue 469 added.
///
/// **Rewritten by Issue 473, deliberately — read this before restoring it.**
/// As written for 469 this asserted `400` for all five cases. That was the
/// right instinct applied to two cases that are not alike, and the
/// difference is what the output looks like when the field is ignored:
///
/// - ignoring `format` gives the caller a **PDF where they asked for a PNG**
///   — wrong bytes at a `.png` key, undetectable short of sniffing magic
///   bytes. Still a hard `415`; see `issue468_unsupported_format_…`.
/// - ignoring `dpi` / `page` / `jpeg_quality` on a PDF gives the caller
///   **exactly the correct document** — a PDF is vector, there is no raster
///   to scale and no page to pick. The refusal bought no output correctness
///   and converted a harmless no-op into a total render failure.
///
/// It was also wider than it looked: the check sat in the `format`-is-`None`
/// arm, so it fired for callers who never sent `format` at all — i.e. every
/// caller sending `dpi`, including a v1.6.1 client that had never heard of
/// the field.
///
/// So 473 downgraded those four to `option_ignored` diagnostics on an
/// otherwise byte-identical render. What this test still pins is the part
/// that must not regress: **the option is never silently ignored** — every
/// case that used to `400` now renders *and says so*. The byte-identity and
/// the header's shape are pinned by the `issue473_*` tests below.
#[tokio::test]
async fn issue469_raster_only_options_are_never_silently_ignored() {
    let app = app();
    let cases = [
        (serde_json::json!({ "page": 1 }), "page", "raster_only"),
        (serde_json::json!({ "dpi": 300.0 }), "dpi", "raster_only"),
        (
            serde_json::json!({ "jpeg_quality": 90 }),
            "jpeg_quality",
            "raster_only",
        ),
        (
            serde_json::json!({ "format": "pdf", "dpi": 300.0 }),
            "dpi",
            "raster_only",
        ),
        // jpeg_quality on a PNG is just as meaningless — PNG is lossless —
        // but for a different reason, and the diagnostic says which.
        (
            serde_json::json!({ "format": "png", "jpeg_quality": 90 }),
            "jpeg_quality",
            "jpeg_only",
        ),
    ];
    for (extra, field, reason) in cases {
        let (status, _, diagnostics, body) = post_render_with_diagnostics(
            &app,
            &render_body_with_options(RASTER_HTML, &raster_page_options(extra.clone())),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "{extra} is a no-op on this output and must render (473)",
        );
        assert!(!body.is_empty(), "{extra} must produce a real artifact");
        let entry = &diagnostics[0];
        assert_eq!(entry["code"], "option_ignored", "{extra}: {diagnostics}");
        assert_eq!(entry["field"], field, "{extra}: {diagnostics}");
        assert_eq!(entry["reason"], reason, "{extra}: {diagnostics}");
    }

    // Out-of-range quality, on a request where the field is meaningful, is
    // STILL a refusal — 473 changed only the cases where the value could
    // not have affected the output. Its code moved off the generic
    // `bad_request` (473 task 6) so a client can branch on it.
    for q in [0, 101] {
        let (status, _, body) = post_render(
            &app,
            &render_body_with_options(
                RASTER_HTML,
                &raster_page_options(serde_json::json!({ "format": "jpeg", "jpeg_quality": q })),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "quality {q} is invalid");
        let v: serde_json::Value = serde_json::from_slice(&body).expect("JSON error body");
        assert_eq!(v["error"], "jpeg_quality_out_of_range", "quality {q}");
    }
}

/// ACCEPTANCE (469): the PDF path is byte-identical to before the raster
/// surface existed. The engine gained a raster entry point and this crate
/// gained the `raster-preview` feature — neither may move a PDF byte.
#[tokio::test]
async fn issue469_the_pdf_path_is_unchanged() {
    let app = app();
    let (_, ctype, implicit) =
        post_render(&app, &render_body(RASTER_HTML, "", &HashMap::new())).await;
    assert_eq!(ctype.as_deref(), Some("application/pdf"));
    let (_, _, explicit) = post_render(&app, &render_body_with_format(RASTER_HTML, "pdf")).await;
    assert_eq!(
        implicit, explicit,
        "an explicit pdf format must still render identically to omitting it",
    );
    assert!(implicit.starts_with(b"%PDF-"));
}

/// ACCEPTANCE (469): a raster render is charged the same page ceiling a PDF
/// is. Otherwise `format: "png"` would be a way to lay out a 5000-page
/// document for free — the layout runs over the whole document either way,
/// which is what the ceiling prices.
#[tokio::test]
async fn issue469_raster_pays_the_same_page_ceiling_as_pdf() {
    let mut config = Config::from_env();
    config.store_max_bytes = 256 * 1024 * 1024;
    config.max_pages = 2;
    let app = build_app(AppState::new(config).expect("memory store always builds"));

    // Four forced page breaks — comfortably over the ceiling of 2.
    let html = "<!doctype html><html><body>\
                <p>1</p><p style=\"break-before: page\">2</p>\
                <p style=\"break-before: page\">3</p><p style=\"break-before: page\">4</p>\
                </body></html>";

    let (pdf_status, _, _) = post_render(
        &app,
        &render_body_with_options(html, &raster_page_options(serde_json::json!({}))),
    )
    .await;
    assert_eq!(
        pdf_status,
        StatusCode::FORBIDDEN,
        "the PDF path refuses over-ceiling documents (Issue 462)",
    );

    let (png_status, _, body) = post_render(
        &app,
        &render_body_with_options(
            html,
            &raster_page_options(serde_json::json!({ "format": "png" })),
        ),
    )
    .await;
    assert_eq!(
        png_status,
        StatusCode::FORBIDDEN,
        "and so must the raster path — same document, same ceiling",
    );
    assert!(
        !body.starts_with(b"\x89PNG"),
        "an over-ceiling raster must not be delivered",
    );
}

/// ACCEPTANCE (469): `store_output` works for raster on the same terms, and
/// records the media type — the store is content-addressed and carries no
/// metadata, so the response is the only place the type can come from.
#[tokio::test]
async fn issue469_store_output_records_the_raster_content_type() {
    let app = app();
    let body = serde_json::json!({
        "html": RASTER_HTML,
        "css": "",
        "assets": {},
        "store_output": true,
        "options": raster_page_options(serde_json::json!({ "format": "png" })),
    });
    let (status, ctype, resp) = post_render(&app, &serde_json::to_string(&body).unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ctype.as_deref().unwrap_or_default(), "application/json");
    let v: serde_json::Value = serde_json::from_slice(&resp).expect("JSON body");
    assert_eq!(v["content_type"], "image/png");
    let sha = v["sha256"].as_str().expect("sha256").to_owned();

    // The stored bytes are the PNG itself: the same request rendered inline
    // hashes to the key the store shape reported. That is what proves the
    // artifact is the image and not a PDF filed under an `image/png` label.
    let (_, ctype, inline_png) = post_render(
        &app,
        &render_body_with_options(
            RASTER_HTML,
            &raster_page_options(serde_json::json!({ "format": "png" })),
        ),
    )
    .await;
    assert_eq!(ctype.as_deref(), Some("image/png"));
    assert_eq!(&inline_png[..8], b"\x89PNG\r\n\x1a\n");
    assert_eq!(sha, sha256_hex(&inline_png), "stored artifact is the PNG");
    assert_eq!(v["bytes"].as_u64(), Some(inline_png.len() as u64));

    // And it really is in the store, addressable by that hash.
    let req = Request::builder()
        .method("HEAD")
        .uri(format!("/assets/{sha}"))
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // A PDF artifact states its type too, rather than leaving it implied.
    let pdf_body = serde_json::json!({
        "html": RASTER_HTML, "css": "", "assets": {}, "store_output": true,
    });
    let (_, _, resp) = post_render(&app, &serde_json::to_string(&pdf_body).unwrap()).await;
    let v: serde_json::Value = serde_json::from_slice(&resp).unwrap();
    assert_eq!(v["content_type"], "application/pdf");
}

// ---------------------------------------------------------------------------
// Issue 470 — the async route produces raster too
// ---------------------------------------------------------------------------

/// ACCEPTANCE (470): `POST /render/jobs` with `format: "png"` completes, and
/// `…/result` answers `image/png` carrying a real PNG.
///
/// Before this, the async route refused raster at submit because a job's
/// bytes were served back under a hard-coded `application/pdf` — accepting
/// one would have handed image bytes to a caller under a PDF label, which is
/// the mislabelling GH#20 was filed about, rebuilt on the other route.
#[tokio::test]
async fn issue470_async_png_job_collects_a_png() {
    let app = app();
    let body = render_body_with_options(
        RASTER_HTML,
        &raster_page_options(serde_json::json!({ "format": "png" })),
    );

    let (status, _location, json) = post_job(&app, &body).await;
    assert_eq!(
        status,
        StatusCode::ACCEPTED,
        "submit must be accepted: {json}"
    );
    let id = json["job_id"].as_str().expect("job_id").to_owned();

    assert_eq!(
        poll_until_terminal(&app, &id).await,
        "done",
        "a png job must complete, not fail",
    );

    let (status, ctype, bytes) = collect_result(&app, &id).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        ctype.as_deref(),
        Some("image/png"),
        "the collect route must serve the type the render produced",
    );
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n", "must be a real PNG");
    assert!(!bytes.starts_with(b"%PDF-"));
}

/// ACCEPTANCE (470): the async raster result is byte-identical to the same
/// request on the sync route — the parity guarantee Issue 437 established for
/// PDF, now holding for raster because both routes run the same
/// `render_output`.
#[tokio::test]
async fn issue470_async_raster_is_byte_identical_to_the_sync_render() {
    let app = app();
    for format in ["png", "jpeg"] {
        let body = render_body_with_options(
            RASTER_HTML,
            &raster_page_options(serde_json::json!({ "format": format })),
        );

        let (sync_status, sync_ct, sync_bytes) = post_render(&app, &body).await;
        assert_eq!(sync_status, StatusCode::OK);

        let (_, _, json) = post_job(&app, &body).await;
        let id = json["job_id"].as_str().expect("job_id").to_owned();
        assert_eq!(poll_until_terminal(&app, &id).await, "done");
        let (_, async_ct, async_bytes) = collect_result(&app, &id).await;

        assert_eq!(async_ct, sync_ct, "{format}: same media type");
        assert_eq!(
            async_bytes, sync_bytes,
            "{format}: the async result must be byte-identical to the sync one",
        );
    }
}

/// The `done` poll reports the media type, so a client can prepare its sink —
/// pick an extension, set a bucket's content type — before fetching bytes.
#[tokio::test]
async fn issue470_poll_reports_the_result_content_type() {
    let app = app();
    let cases = [
        (serde_json::json!({ "format": "png" }), "image/png"),
        (serde_json::json!({ "format": "jpeg" }), "image/jpeg"),
        (serde_json::json!({}), "application/pdf"),
    ];
    for (extra, expected) in cases {
        let body = render_body_with_options(RASTER_HTML, &raster_page_options(extra));
        let (_, _, json) = post_job(&app, &body).await;
        let id = json["job_id"].as_str().expect("job_id").to_owned();
        assert_eq!(poll_until_terminal(&app, &id).await, "done");
        let (_, poll) = poll_job(&app, &id).await;
        assert_eq!(
            poll["content_type"], expected,
            "the done poll must name the media type; got {poll}",
        );
        // And the content hash on the poll really addresses those bytes.
        let (_, _, bytes) = collect_result(&app, &id).await;
        assert_eq!(poll["content_hash"], sha256_hex(&bytes));
        assert_eq!(poll["size"].as_u64(), Some(bytes.len() as u64));
    }
}

/// A raster refusal on the async path lands as a `failed` job carrying the
/// SAME machine code the sync route would have returned — the two surfaces
/// stay indistinguishable in failure as well as success.
#[tokio::test]
async fn issue470_raster_refusals_reach_the_job_as_the_sync_error_code() {
    let app = app();
    let body = render_body_with_options(
        RASTER_HTML,
        &raster_page_options(serde_json::json!({ "format": "png", "page": 7 })),
    );

    // The sync route's answer, for comparison.
    let (sync_status, _, sync_body) = post_render(&app, &body).await;
    assert_eq!(sync_status, StatusCode::BAD_REQUEST);
    let sync: serde_json::Value = serde_json::from_slice(&sync_body).unwrap();

    let (_, _, json) = post_job(&app, &body).await;
    let id = json["job_id"].as_str().expect("job_id").to_owned();
    assert_eq!(
        poll_until_terminal(&app, &id).await,
        "failed",
        "an out-of-range page must fail the job, not produce an image",
    );
    let (_, poll) = poll_job(&app, &id).await;
    assert_eq!(
        poll["error"], sync["error"],
        "the job must carry the sync route's code ({})",
        sync["error"],
    );
    assert_eq!(poll["error"], "page_out_of_range");
}

// ---------------------------------------------------------------------------
// Issue 473 — the render diagnostics channel
// ---------------------------------------------------------------------------

/// The header the diagnostics channel travels in. One name, four response
/// sites (inline, `store_output`, job poll, job collect) — the property that
/// makes it a *channel* rather than a field on whichever shape happened to
/// have room.
const DIAGNOSTICS_HEADER: &str = "x-render-diagnostics";

/// Parse the diagnostics header off a response's headers.
///
/// Absent → `Value::Null`, which is what a clean render must produce: the
/// header is omitted entirely rather than sent as an empty `[]`, so the
/// common response stays byte-for-byte what pre-473 builds sent.
fn diagnostics_of(headers: &axum::http::HeaderMap) -> serde_json::Value {
    let Some(raw) = headers.get(DIAGNOSTICS_HEADER) else {
        return serde_json::Value::Null;
    };
    let text = raw.to_str().expect("the header value must be ASCII");
    serde_json::from_str(text).expect("the header value must be a JSON array")
}

/// `POST /render`, returning `(status, content_type, diagnostics, bytes)`.
async fn post_render_with_diagnostics(
    app: &axum::Router,
    json: &str,
) -> (StatusCode, Option<String>, serde_json::Value, Vec<u8>) {
    let req = Request::builder()
        .method("POST")
        .uri("/render")
        .header("content-type", "application/json")
        .body(Body::from(json.to_owned()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let content_type = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let diagnostics = diagnostics_of(resp.headers());
    let body = resp
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .to_vec();
    (status, content_type, diagnostics, body)
}

/// `GET /render/jobs/{id}` returning the diagnostics header too.
async fn poll_job_with_diagnostics(
    app: &axum::Router,
    id: &str,
) -> (serde_json::Value, serde_json::Value) {
    let req = Request::builder()
        .method("GET")
        .uri(format!("/render/jobs/{id}"))
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let diagnostics = diagnostics_of(resp.headers());
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    (
        serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null),
        diagnostics,
    )
}

/// `GET /render/jobs/{id}/result` returning the diagnostics header too.
async fn collect_result_with_diagnostics(
    app: &axum::Router,
    id: &str,
) -> (StatusCode, serde_json::Value, Vec<u8>) {
    let req = Request::builder()
        .method("GET")
        .uri(format!("/render/jobs/{id}/result"))
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let diagnostics = diagnostics_of(resp.headers());
    let body = resp
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
        .to_vec();
    (status, diagnostics, body)
}

/// A document that makes the engine raise a real diagnostic — an unknown CSS
/// property, which the cascade drops and reports as `W0003`.
///
/// Chosen because it is deterministic and needs no font or asset: the point
/// of the test is the *channel*, not which code travels through it.
const DIAGNOSTIC_CSS: &str = "p { frobnicate: 3px }";

/// ACCEPTANCE (473): a raster-only option on a PDF render produces the
/// **same bytes** as omitting it, plus a diagnostic naming it.
///
/// This is the whole issue in one assertion. The refusal it replaces bought
/// no output correctness — the PDF was always going to be identical — and
/// cost every caller that forwards one options object across formats a
/// total render failure.
#[tokio::test]
async fn issue473_an_ignored_option_renders_byte_identically_and_warns() {
    let app = app();
    // The reference: the same document with no raster knobs at all.
    let (status, ctype, clean_diagnostics, reference) = post_render_with_diagnostics(
        &app,
        &render_body_with_options(RASTER_HTML, &raster_page_options(serde_json::json!({}))),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ctype.as_deref(), Some("application/pdf"));
    assert!(
        clean_diagnostics.is_null(),
        "a clean render must carry NO diagnostics header at all, got {clean_diagnostics}",
    );

    // Each case: (options, the field the diagnostic must name).
    let cases = [
        // The headline — `format: "pdf"` stated explicitly.
        (
            serde_json::json!({ "format": "pdf", "dpi": 300.0 }),
            "dpi",
            "raster_only",
        ),
        // …and with `format` OMITTED ENTIRELY, which is the wider half of
        // the trigger: the refusal lived in the `format`-is-`None` arm, so a
        // caller that had never heard of the field got the `400` too.
        (serde_json::json!({ "dpi": 300.0 }), "dpi", "raster_only"),
        (serde_json::json!({ "page": 2 }), "page", "raster_only"),
        (
            serde_json::json!({ "jpeg_quality": 90 }),
            "jpeg_quality",
            "raster_only",
        ),
        (
            serde_json::json!({ "format": "pdf", "jpeg_quality": 90 }),
            "jpeg_quality",
            "raster_only",
        ),
    ];
    for (extra, field, reason) in cases {
        let (status, ctype, diagnostics, bytes) = post_render_with_diagnostics(
            &app,
            &render_body_with_options(RASTER_HTML, &raster_page_options(extra.clone())),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{extra} must render");
        assert_eq!(ctype.as_deref(), Some("application/pdf"), "{extra}");
        assert_eq!(
            bytes, reference,
            "{extra}: PROJECT POLICY — a diagnostic must not move a single \
             rendered byte; the output must equal the same request without it",
        );
        assert_eq!(
            diagnostics.as_array().map(Vec::len),
            Some(1),
            "{extra}: exactly one diagnostic; got {diagnostics}",
        );
        assert_eq!(diagnostics[0]["code"], "option_ignored", "{extra}");
        assert_eq!(diagnostics[0]["severity"], "warning", "{extra}");
        assert_eq!(diagnostics[0]["count"], 1, "{extra}");
        assert_eq!(diagnostics[0]["field"], field, "{extra}");
        assert_eq!(diagnostics[0]["reason"], reason, "{extra}");
    }
}

/// ACCEPTANCE (473): `jpeg_quality` on a PNG warns and renders, byte-identical
/// to omitting it — PNG is lossless, so the value could never have applied.
#[tokio::test]
async fn issue473_jpeg_quality_on_a_png_warns_rather_than_refusing() {
    let app = app();
    let (_, _, clean, reference) = post_render_with_diagnostics(
        &app,
        &render_body_with_options(
            RASTER_HTML,
            &raster_page_options(serde_json::json!({ "format": "png" })),
        ),
    )
    .await;
    assert!(clean.is_null(), "a clean PNG render says nothing: {clean}");

    let (status, ctype, diagnostics, bytes) = post_render_with_diagnostics(
        &app,
        &render_body_with_options(
            RASTER_HTML,
            &raster_page_options(serde_json::json!({ "format": "png", "jpeg_quality": 90 })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ctype.as_deref(), Some("image/png"));
    assert_eq!(bytes, reference, "the PNG must be byte-identical");
    assert_eq!(diagnostics[0]["code"], "option_ignored", "{diagnostics}");
    assert_eq!(diagnostics[0]["field"], "jpeg_quality", "{diagnostics}");
    assert_eq!(
        diagnostics[0]["reason"], "jpeg_only",
        "the reason must distinguish 'PNG is lossless' from 'this is a PDF': \
         {diagnostics}",
    );
}

/// ACCEPTANCE (473): a *nonsense* value in an ignored field warns and
/// renders; the identical value where the field is used still `400`s.
///
/// Validating a field you have already decided to discard is the worst of
/// both answers — it refuses a request whose output would have been correct,
/// over a value that could not have changed it.
#[tokio::test]
async fn issue473_a_nonsense_value_in_an_ignored_field_is_not_validated() {
    let app = app();
    let (_, _, _, reference) = post_render_with_diagnostics(
        &app,
        &render_body_with_options(RASTER_HTML, &raster_page_options(serde_json::json!({}))),
    )
    .await;

    // Ignored on a PDF → warn and render, whatever the value is.
    for extra in [
        serde_json::json!({ "dpi": -5.0 }),
        serde_json::json!({ "dpi": 0.0 }),
        serde_json::json!({ "format": "pdf", "jpeg_quality": 200 }),
        serde_json::json!({ "page": 9_999 }),
    ] {
        let (status, _, diagnostics, bytes) = post_render_with_diagnostics(
            &app,
            &render_body_with_options(RASTER_HTML, &raster_page_options(extra.clone())),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "{extra} is ignored on a PDF, so its value is not validated either",
        );
        assert_eq!(bytes, reference, "{extra}: still byte-identical");
        assert_eq!(diagnostics[0]["code"], "option_ignored", "{extra}");
    }

    // The same values where the field IS used → still refused, and now
    // under a code a client can branch on (473 task 6).
    let refusals = [
        (
            serde_json::json!({ "format": "png", "dpi": -5.0 }),
            "invalid_dpi",
        ),
        (
            serde_json::json!({ "format": "png", "dpi": 0.0 }),
            "invalid_dpi",
        ),
        (
            serde_json::json!({ "format": "jpeg", "jpeg_quality": 200 }),
            "jpeg_quality_out_of_range",
        ),
    ];
    for (extra, code) in refusals {
        let (status, _, body) = post_render(
            &app,
            &render_body_with_options(RASTER_HTML, &raster_page_options(extra.clone())),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{extra} must be refused");
        let v: serde_json::Value = serde_json::from_slice(&body).expect("JSON error body");
        assert_eq!(v["error"], code, "{extra}");
    }
}

/// ACCEPTANCE (473): every `400` left on the raster path carries a code
/// other than the generic `bad_request`.
///
/// The point is branchability. Issue 468's own acceptance demanded "a code a
/// caller can branch on" and 469's raster-knob refusals never got one, which
/// is why the consumer's only recovery from the `dpi` refusal was to
/// string-match an English message.
#[tokio::test]
async fn issue473_no_raster_path_refusal_is_a_generic_bad_request() {
    let app = app();
    let cases = [
        (
            serde_json::json!({ "format": "png", "dpi": 0.0 }),
            "invalid_dpi",
        ),
        (
            serde_json::json!({ "format": "png", "dpi": -1.0 }),
            "invalid_dpi",
        ),
        (
            serde_json::json!({ "format": "jpeg", "jpeg_quality": 0 }),
            "jpeg_quality_out_of_range",
        ),
        (
            serde_json::json!({ "format": "jpeg", "jpeg_quality": 101 }),
            "jpeg_quality_out_of_range",
        ),
        (
            serde_json::json!({ "format": "png", "page": 7 }),
            "page_out_of_range",
        ),
    ];
    for (extra, code) in cases {
        let (status, _, body) = post_render(
            &app,
            &render_body_with_options(RASTER_HTML, &raster_page_options(extra.clone())),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{extra}");
        let v: serde_json::Value = serde_json::from_slice(&body).expect("JSON error body");
        assert_ne!(
            v["error"], "bad_request",
            "{extra} must be branchable, not the generic code",
        );
        assert_eq!(v["error"], code, "{extra}");
    }
}

/// ACCEPTANCE (473): an engine diagnostic raised by a real render reaches
/// the caller through **all three** response shapes — inline bytes,
/// `store_output` JSON, and the async collect.
///
/// This is the finding the issue was really about: `render_artifact` has
/// held `result.diagnostics` and `preview.diagnostics` since 1.6.0 and threw
/// both away, so the service could substitute a font or truncate an
/// overflowing box and tell nobody. Three shapes, one header.
#[tokio::test]
async fn issue473_an_engine_diagnostic_reaches_all_three_response_shapes() {
    let app = app();

    // 1. The inline response — opaque bytes, so the header is the only
    //    place a diagnostic could possibly go.
    let inline_body = serde_json::json!({
        "html": RASTER_HTML,
        "css": DIAGNOSTIC_CSS,
        "assets": {},
        "options": raster_page_options(serde_json::json!({})),
    });
    let (status, ctype, inline, bytes) =
        post_render_with_diagnostics(&app, &serde_json::to_string(&inline_body).unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ctype.as_deref(), Some("application/pdf"));
    assert!(bytes.starts_with(b"%PDF-"));
    let engine_entry = inline
        .as_array()
        .expect("diagnostics present")
        .iter()
        .find(|e| e["code"] == "engine_diagnostic")
        .cloned()
        .unwrap_or_else(|| panic!("no engine diagnostic reached the caller: {inline}"));
    assert_eq!(
        engine_entry["diag"], "W0003",
        "the engine's own stable slug travels in `diag`: {inline}",
    );
    assert_eq!(engine_entry["severity"], "warning", "{inline}");

    // 2. `store_output` — a JSON body naming the stored object. The channel
    //    is the same header, deliberately: one carrier for all three shapes
    //    beats a body field that only one of them can have.
    let stored_body = serde_json::json!({
        "html": RASTER_HTML,
        "css": DIAGNOSTIC_CSS,
        "assets": {},
        "store_output": true,
        "options": raster_page_options(serde_json::json!({})),
    });
    let (status, ctype, stored, json) =
        post_render_with_diagnostics(&app, &serde_json::to_string(&stored_body).unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ctype.as_deref(), Some("application/json"));
    let artifact: serde_json::Value = serde_json::from_slice(&json).unwrap();
    assert_eq!(artifact["content_type"], "application/pdf");
    assert_eq!(
        stored, inline,
        "store_output must report the SAME diagnostics as the inline render \
         of the same document",
    );

    // 3. The async path — poll AND collect. The render is long over by the
    //    time either runs, so the diagnostics are recorded on the result.
    let (_, _, submitted) = post_job(&app, &serde_json::to_string(&inline_body).unwrap()).await;
    let id = submitted["job_id"].as_str().expect("job_id").to_owned();
    assert_eq!(poll_until_terminal(&app, &id).await, "done");

    let (poll, polled) = poll_job_with_diagnostics(&app, &id).await;
    assert_eq!(poll["status"], "done");
    assert_eq!(
        polled, inline,
        "the done poll must carry the same diagnostics — a client decides \
         what to do with the artifact there, before it fetches the bytes",
    );

    let (status, collected, async_bytes) = collect_result_with_diagnostics(&app, &id).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        collected, inline,
        "the async collect must carry the same diagnostics as the sync render",
    );
    assert_eq!(
        async_bytes, bytes,
        "…and the same bytes, which is the parity property this must not disturb",
    );
}

/// ACCEPTANCE (473): a PNG render on a server that can produce PNG is
/// unaffected, and an unsupported `format` is still `415 unsupported_format`.
///
/// The asymmetry is the rule, not an inconsistency: ignoring `format`
/// produces **wrong bytes at the caller's key**, which is the failure the
/// whole lane exists to remove. Ignoring `dpi` on a PDF produces exactly the
/// right document.
#[tokio::test]
async fn issue473_format_stays_hard_while_the_raster_knobs_warn() {
    let app = app();
    let (status, ctype, diagnostics, bytes) = post_render_with_diagnostics(
        &app,
        &render_body_with_options(
            RASTER_HTML,
            &raster_page_options(serde_json::json!({ "format": "png", "dpi": 96.0 })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ctype.as_deref(), Some("image/png"));
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
    assert!(
        diagnostics.is_null(),
        "a raster render that USES its raster knobs has nothing to report: {diagnostics}",
    );

    for format in ["webp", "tiff", "svg", "PDF/A"] {
        let (status, _, diagnostics, body) = post_render_with_diagnostics(
            &app,
            &render_body_with_options(
                RASTER_HTML,
                &raster_page_options(serde_json::json!({ "format": format })),
            ),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "{format} must still be refused — ignoring it puts the wrong \
             bytes at the caller's key",
        );
        assert!(
            diagnostics.is_null(),
            "a refusal carries no diagnostics channel: {diagnostics}",
        );
        let v: serde_json::Value = serde_json::from_slice(&body).expect("JSON error body");
        assert_eq!(v["error"], "unsupported_format");
    }
}

/// Several ignored options in one request produce several diagnostics, in a
/// stable order — so a client can enumerate every field it wasted rather
/// than fixing them one round-trip at a time.
#[tokio::test]
async fn issue473_every_ignored_option_gets_its_own_entry() {
    let app = app();
    let (status, _, diagnostics, _) = post_render_with_diagnostics(
        &app,
        &render_body_with_options(
            RASTER_HTML,
            &raster_page_options(serde_json::json!({
                "format": "pdf",
                "page": 1,
                "dpi": 300.0,
                "jpeg_quality": 90,
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let entries = diagnostics.as_array().expect("diagnostics present");
    let fields: Vec<&str> = entries
        .iter()
        .map(|e| e["field"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(
        fields,
        vec!["page", "dpi", "jpeg_quality"],
        "all three, in a stable order: {diagnostics}",
    );
}

// ---------------------------------------------------------------------------
// Issue 475 — the channel reaches a FAILED render
// ---------------------------------------------------------------------------

/// A document that raises a real engine diagnostic **and** then runs past the
/// page ceiling — the fixture the whole issue is about.
///
/// The two halves are independent on purpose: an unknown CSS property
/// (`W0003`) is what the render *reports*, 120 paragraphs against a 2-page
/// ceiling is what makes it *fail*. Before Issue 475 the caller got the
/// `403` and none of the report.
fn diagnostic_body_over_the_page_ceiling(options: &serde_json::Value) -> String {
    let mut html = String::from("<html><body>");
    for i in 0..120 {
        html.push_str(&format!(
            "<p class=\"t\">Paragraph {i}: sazba, řádkování a dělení slov — \
             a long-enough line of prose to force real layout work in the \
             engine rather than a trivial one-box page.</p>"
        ));
    }
    html.push_str("</body></html>");
    let css =
        format!(".t {{ font-size: 11pt; line-height: 1.45; margin: 0 0 6pt 0; }} {DIAGNOSTIC_CSS}");
    serde_json::to_string(&serde_json::json!({
        "html": html,
        "css": css,
        "assets": {},
        "options": options,
    }))
    .unwrap()
}

/// The `engine_diagnostic` entry for `diag`, or a panic naming what did come
/// back — the assertion these tests make over and over.
fn engine_entry(diagnostics: &serde_json::Value, diag: &str) -> serde_json::Value {
    diagnostics
        .as_array()
        .unwrap_or_else(|| panic!("a diagnostics header was expected, got {diagnostics}"))
        .iter()
        .find(|e| e["code"] == "engine_diagnostic" && e["diag"] == diag)
        .cloned()
        .unwrap_or_else(|| panic!("no {diag} diagnostic reached the caller: {diagnostics}"))
}

/// ACCEPTANCE (475): a render that raises a diagnostic and then fails a
/// post-render check reports **both** — the refusal in the body, and what the
/// engine saw in the same header a success would have used.
///
/// The page ceiling is the natural fixture because it fires *after* a render
/// that produced bytes and diagnostics both: the `403` says the document ran
/// long, and the header is the only thing that can say *why*. Issue 473
/// collected these and then dropped them at exactly that moment.
#[tokio::test]
async fn issue475_a_ceiling_refusal_carries_what_the_render_saw() {
    let app = app_with_page_ceiling(2);
    let (status, _ctype, diagnostics, body) = post_render_with_diagnostics(
        &app,
        // A raster-only knob on a PDF render, so the request-level entry
        // (Issue 473's `option_ignored`) rides along too and the merge order
        // on the failure path is observable.
        &diagnostic_body_over_the_page_ceiling(&serde_json::json!({ "dpi": 300.0 })),
    )
    .await;

    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "the refusal is unchanged — 475 changes what a failure REPORTS, never \
         which renders fail: {}",
        String::from_utf8_lossy(&body),
    );
    let error: serde_json::Value = serde_json::from_slice(&body).expect("JSON error body");
    assert_eq!(error["error"], "page_limit_exceeded");
    assert!(
        error.get("diagnostics").is_none(),
        "the diagnostics ride the header, NOT the error body — a body field \
         would exist on the sync failure and on none of the async shapes: {error}",
    );

    let entries = diagnostics
        .as_array()
        .unwrap_or_else(|| panic!("the failure must carry the channel, got {diagnostics}"));
    assert_eq!(
        entries[0]["code"], "option_ignored",
        "request-level entries first, exactly as on a success: {diagnostics}",
    );
    assert_eq!(entries[0]["field"], "dpi");
    let engine = engine_entry(&diagnostics, "W0003");
    assert_eq!(engine["severity"], "warning", "{diagnostics}");
}

/// ACCEPTANCE (475): the sync and async failure paths expose the diagnostics
/// through the **same** carrier, pinned by asserting the two agree for one
/// input.
///
/// This is the test that keeps the answer to task 2 honest. If the sync
/// refusal ever grows a body field while the async poll keeps the header — or
/// vice versa — a client needs two readers for one channel, and this fails.
#[tokio::test]
async fn issue475_the_sync_and_async_failures_expose_one_channel() {
    let app = app_with_page_ceiling(2);
    let body = diagnostic_body_over_the_page_ceiling(&serde_json::json!({ "dpi": 300.0 }));

    let (sync_status, _, sync_diagnostics, sync_body) =
        post_render_with_diagnostics(&app, &body).await;
    assert_eq!(sync_status, StatusCode::FORBIDDEN);
    let sync_error: serde_json::Value = serde_json::from_slice(&sync_body).expect("JSON");

    let (status, _loc, submitted) = post_job(&app, &body).await;
    assert_eq!(status, StatusCode::ACCEPTED, "submit body: {submitted}");
    let id = submitted["job_id"].as_str().expect("job_id").to_owned();
    assert_eq!(poll_until_terminal(&app, &id).await, "failed");

    // 1. The poll — the async analogue of the sync error body, and the route
    //    a client actually waits on.
    let (poll, polled) = poll_job_with_diagnostics(&app, &id).await;
    assert_eq!(poll["status"], "failed");
    assert_eq!(
        poll["error"], sync_error["error"],
        "the two paths already agreed on the failure ({poll})",
    );
    assert_eq!(
        polled, sync_diagnostics,
        "…and must now agree on the diagnostics, through the same header — \
         one channel, one reader, whichever transport the caller chose",
    );

    // 2. The collect — `409`, because a failed job has no bytes. It is still
    //    an answer *about this job*, so it carries the same report rather
    //    than being the one shape that says nothing.
    let (status, collected, _) = collect_result_with_diagnostics(&app, &id).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        collected, sync_diagnostics,
        "the collect of a failed job must carry the same channel as its poll",
    );
}

/// ACCEPTANCE (475): a refusal that fires **before** the engine runs carries
/// no diagnostics — and that is the documented, sensible answer rather than
/// an oversight.
///
/// There is nothing to report: request validation refused, so no render
/// happened, and the request-level list is built by the very validation that
/// failed (a `400 invalid_dpi` is raised *while* resolving which options this
/// output can use, so the list is not even complete). The response is
/// therefore byte-for-byte what every earlier build sent.
#[tokio::test]
async fn issue475_a_pre_render_refusal_carries_no_diagnostics() {
    let app = app();
    let cases = [
        // A `400` from option validation, on a render that would have used
        // the field.
        (
            serde_json::json!({ "format": "png", "dpi": -5.0 }),
            StatusCode::BAD_REQUEST,
            "invalid_dpi",
        ),
        (
            serde_json::json!({ "format": "jpeg", "jpeg_quality": 200 }),
            StatusCode::BAD_REQUEST,
            "jpeg_quality_out_of_range",
        ),
        // A `415`: the server cannot produce this at all.
        (
            serde_json::json!({ "format": "webp" }),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "unsupported_format",
        ),
    ];
    for (options, status, code) in cases {
        let (got, _, diagnostics, body) = post_render_with_diagnostics(
            &app,
            &render_body_with_options(RASTER_HTML, &raster_page_options(options.clone())),
        )
        .await;
        assert_eq!(got, status, "{options} must still be refused as it was");
        let error: serde_json::Value = serde_json::from_slice(&body).expect("JSON error body");
        assert_eq!(error["error"], code);
        assert!(
            diagnostics.is_null(),
            "nothing rendered, so there is nothing to report: {options} gave {diagnostics}",
        );
    }

    // And a `422` raised even earlier — before options are looked at at all.
    let missing = send(
        &app,
        "POST",
        "/render",
        Body::from(render_body(
            "<p>x</p>",
            "",
            &HashMap::from([("img/logo.png".to_owned(), "0".repeat(64))]),
        )),
    )
    .await;
    assert_eq!(missing.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        header_of(&missing, DIAGNOSTICS_HEADER).is_none(),
        "a missing-asset refusal never reached a render either",
    );
}

/// A refusal the **engine itself** raises — it returns an error instead of a
/// result — carries the request-level entries and no engine ones, because
/// there is no result to read them off.
///
/// The distinction task 3 draws, made observable: `page_out_of_range` is
/// discovered by the render, so it is not a pre-render refusal (the header is
/// present), yet the engine handed back an error rather than a laid-out page,
/// so the header carries only what validation already knew.
#[tokio::test]
async fn issue475_a_refusal_the_engine_raised_carries_the_request_level_entries() {
    let app = app();
    let (status, _, diagnostics, body) = post_render_with_diagnostics(
        &app,
        &render_body_with_options(
            RASTER_HTML,
            // `jpeg_quality` is meaningless on a PNG → a request-level
            // `option_ignored`; `page: 9999` is only discoverable once the
            // document has been laid out → the refusal.
            &raster_page_options(
                serde_json::json!({ "format": "png", "jpeg_quality": 90, "page": 9999 }),
            ),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let error: serde_json::Value = serde_json::from_slice(&body).expect("JSON error body");
    assert_eq!(error["error"], "page_out_of_range");

    let entries = diagnostics
        .as_array()
        .unwrap_or_else(|| panic!("the request-level entry must survive: {diagnostics}"));
    assert_eq!(entries.len(), 1, "no engine entry can exist: {diagnostics}");
    assert_eq!(entries[0]["code"], "option_ignored");
    assert_eq!(entries[0]["field"], "jpeg_quality");
    assert_eq!(entries[0]["reason"], "jpeg_only");
}

// ---------------------------------------------------------------------------
// Issue 477 — the channel reaches an engine `RenderError`
// ---------------------------------------------------------------------------

/// A document the **engine** refuses outright: nested past its `MAX_DOM_DEPTH`
/// guard, which returns `RenderError::ResourceLimit` rather than a
/// `RenderResult`.
///
/// This is the failure class Issue 475 could not cover and Issue 477 does:
/// pre-477 `render_output`'s PDF arm mapped the engine error straight to an
/// `ApiError` and the `?` gave it an empty diagnostics list by construction.
/// It now goes through `Engine::render_with_failure_diagnostics`, so the list
/// is whatever the render had raised — here nothing, because the depth guard
/// runs before the cascade, which is exactly why the *request-level* entry
/// below is the observable half over HTTP.
fn engine_refused_body(options: &serde_json::Value) -> String {
    // 1200 > the engine's MAX_DOM_DEPTH of 1024.
    let html = format!("{}{}", "<div>".repeat(1200), "</div>".repeat(1200));
    serde_json::to_string(&serde_json::json!({
        "html": html,
        "css": DIAGNOSTIC_CSS,
        "assets": {},
        "options": options,
    }))
    .unwrap()
}

/// ACCEPTANCE (477): an engine `RenderError` is still a `500 engine_error`,
/// and it still carries the channel.
///
/// The rewiring in `render_output` replaced a bare `map_err(engine_error)`
/// with one that builds a `RenderFailure`. This pins that the swap moved
/// neither the status nor the stable `code` — 477 changes what a failure
/// reports, never which renders fail — and that the header is stamped with
/// the request-level entries in the same position they occupy on every other
/// path.
///
/// What it cannot show is an *engine* entry on this response, because no body
/// this surface accepts makes the real engine fail after raising one (the
/// depth guard runs before the cascade; the wall-clock guards lose to the
/// HTTP timeout; `PreflightLevel::Fail` never trips on the engine's own
/// output). That half is pinned one frame down, in
/// `routes::render::tests::issue477_an_engine_error_arrives_with_the_diagnostics_it_raised`.
#[tokio::test]
async fn issue477_an_engine_error_is_unchanged_and_still_carries_the_channel() {
    let app = app();
    let (status, _ctype, diagnostics, body) = post_render_with_diagnostics(
        &app,
        // A raster-only knob on a PDF render, so a request-level entry rides
        // along and the merge order on this path is observable.
        &engine_refused_body(&serde_json::json!({ "dpi": 300.0 })),
    )
    .await;

    assert_eq!(
        status,
        StatusCode::INTERNAL_SERVER_ERROR,
        "the refusal is unchanged: {}",
        String::from_utf8_lossy(&body),
    );
    let error: serde_json::Value = serde_json::from_slice(&body).expect("JSON error body");
    assert_eq!(error["error"], "engine_error");
    assert!(
        error.get("diagnostics").is_none(),
        "the diagnostics ride the header, not the error body: {error}",
    );

    let entries = diagnostics
        .as_array()
        .unwrap_or_else(|| panic!("the failure must carry the channel, got {diagnostics}"));
    assert_eq!(
        entries[0]["code"], "option_ignored",
        "request-level entries first, exactly as on every other path: {diagnostics}",
    );
    assert_eq!(entries[0]["field"], "dpi");
}

/// ACCEPTANCE (477): the sync route, the job poll and the job collect report
/// the **same** channel for an engine `RenderError`.
///
/// 475 pinned this for a post-render refusal. The engine-error path reaches
/// the same three shapes through the same `RenderFailure`, and this is what
/// keeps them from drifting apart now that a fourth failure class flows
/// through it.
#[tokio::test]
async fn issue477_the_sync_and_async_engine_errors_expose_one_channel() {
    let app = app();
    let body = engine_refused_body(&serde_json::json!({ "dpi": 300.0 }));

    let (sync_status, _, sync_diagnostics, _) = post_render_with_diagnostics(&app, &body).await;
    assert_eq!(sync_status, StatusCode::INTERNAL_SERVER_ERROR);

    let (status, _loc, submitted) = post_job(&app, &body).await;
    assert_eq!(status, StatusCode::ACCEPTED, "submit body: {submitted}");
    let id = submitted["job_id"].as_str().expect("job_id").to_owned();
    assert_eq!(poll_until_terminal(&app, &id).await, "failed");

    let (poll_body, poll_diagnostics) = poll_job_with_diagnostics(&app, &id).await;
    assert_eq!(poll_body["status"], "failed", "{poll_body}");
    assert_eq!(poll_body["error"], "engine_error", "{poll_body}");
    assert_eq!(
        poll_diagnostics, sync_diagnostics,
        "the poll must report what the sync refusal reported",
    );

    let (collect_status, collect_diagnostics, _) = collect_result_with_diagnostics(&app, &id).await;
    assert_eq!(collect_status, StatusCode::CONFLICT);
    assert_eq!(
        collect_diagnostics, sync_diagnostics,
        "…and so must the collect",
    );
}

// ---------------------------------------------------------------------------
// Issue 480 — the channel reaches the raster branch's failures
// ---------------------------------------------------------------------------

/// A raster request whose document raises a diagnostic, with the knobs that
/// make both halves of the merge observable: `jpeg_quality` on a PNG is a
/// request-level `option_ignored`, and `frobnicate` in the CSS is an engine
/// `W0003` the cascade raises before any of the raster refusals can fire.
fn raster_diagnostic_body(extra: serde_json::Value) -> String {
    serde_json::to_string(&serde_json::json!({
        "html": RASTER_HTML,
        "css": DIAGNOSTIC_CSS,
        "assets": {},
        "options": raster_page_options(extra),
    }))
    .unwrap()
}

/// ACCEPTANCE (480): `400 page_out_of_range` carries what the render saw.
///
/// The refusal is unchanged — same status, same `code`, same message — and
/// the header now carries the request-level entry **and** the engine's, in
/// the merge order every other path uses.
///
/// Note what this makes of
/// `issue475_a_refusal_the_engine_raised_carries_the_request_level_entries`
/// above: that test still reports exactly one entry, but only because its
/// fixture (empty CSS, a bare `<p>`) raises nothing. Its prose reads "no
/// engine entry *can* exist", and since Issue 480 that is no longer general —
/// this test is the same refusal with a document that does raise one. The
/// 475 test is left untouched: it passes as written, and it always did.
#[tokio::test]
async fn issue480_a_page_out_of_range_carries_what_the_render_saw() {
    let app = app();
    let (status, _ctype, diagnostics, body) = post_render_with_diagnostics(
        &app,
        // `page: 9999` is only discoverable once the document has been laid
        // out, which is precisely why the diagnostics exist by then.
        &raster_diagnostic_body(
            serde_json::json!({ "format": "png", "jpeg_quality": 90, "page": 9999 }),
        ),
    )
    .await;

    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "the refusal is unchanged: {}",
        String::from_utf8_lossy(&body),
    );
    let error: serde_json::Value = serde_json::from_slice(&body).expect("JSON error body");
    assert_eq!(error["error"], "page_out_of_range");
    assert!(
        error.get("diagnostics").is_none(),
        "the diagnostics ride the header, not the error body: {error}",
    );

    let entries = diagnostics
        .as_array()
        .unwrap_or_else(|| panic!("the failure must carry the channel: {diagnostics}"));
    assert_eq!(
        entries[0]["code"], "option_ignored",
        "request-level entries first, exactly as on every other path: {diagnostics}",
    );
    assert_eq!(entries[0]["field"], "jpeg_quality");
    let engine_entry = entries
        .iter()
        .find(|e| e["code"] == "engine_diagnostic")
        .unwrap_or_else(|| panic!("the engine half is the whole issue: {diagnostics}"));
    assert_eq!(engine_entry["diag"], "W0003", "{diagnostics}");
    assert_eq!(engine_entry["severity"], "warning", "{diagnostics}");
}

/// ACCEPTANCE (480): `413 raster_too_large` carries what the render saw.
///
/// The dimensions in this refusal are measured off the laid-out page, so the
/// front-end has necessarily run — the diagnostics were there to report and
/// were dropped.
#[tokio::test]
async fn issue480_a_raster_too_large_refusal_carries_what_the_render_saw() {
    let mut config = Config::from_env();
    config.store_max_bytes = 256 * 1024 * 1024;
    // The same deliberately tiny ceiling Issue 469's test uses.
    config.max_raster_pixels = 10_000;
    let app = build_app(AppState::new(config).expect("memory store always builds"));

    let (status, _ctype, diagnostics, body) = post_render_with_diagnostics(
        &app,
        &raster_diagnostic_body(serde_json::json!({ "format": "png", "dpi": 300.0 })),
    )
    .await;

    assert_eq!(
        status,
        StatusCode::PAYLOAD_TOO_LARGE,
        "the refusal is unchanged: {}",
        String::from_utf8_lossy(&body),
    );
    let error: serde_json::Value = serde_json::from_slice(&body).expect("JSON error body");
    assert_eq!(error["error"], "raster_too_large");

    let entries = diagnostics
        .as_array()
        .unwrap_or_else(|| panic!("the failure must carry the channel: {diagnostics}"));
    let engine_entry = entries
        .iter()
        .find(|e| e["code"] == "engine_diagnostic")
        .unwrap_or_else(|| panic!("the engine half is the whole issue: {diagnostics}"));
    assert_eq!(engine_entry["diag"], "W0003", "{diagnostics}");
}

/// ACCEPTANCE (480): the sync route, the job poll and the job collect report
/// the **same** channel for a raster refusal the engine raised.
///
/// 475 pinned this for a post-render refusal and 477 for an engine
/// `RenderError`; the raster refusals reach the same three shapes through the
/// same `RenderFailure`, and this is what keeps them from drifting apart now
/// that a fifth failure class flows through it.
#[tokio::test]
async fn issue480_the_sync_and_async_raster_refusals_expose_one_channel() {
    let app = app();
    let body = raster_diagnostic_body(
        serde_json::json!({ "format": "png", "jpeg_quality": 90, "page": 9999 }),
    );

    let (sync_status, _, sync_diagnostics, _) = post_render_with_diagnostics(&app, &body).await;
    assert_eq!(sync_status, StatusCode::BAD_REQUEST);

    let (status, _loc, submitted) = post_job(&app, &body).await;
    assert_eq!(status, StatusCode::ACCEPTED, "submit body: {submitted}");
    let id = submitted["job_id"].as_str().expect("job_id").to_owned();
    assert_eq!(poll_until_terminal(&app, &id).await, "failed");

    let (poll_body, poll_diagnostics) = poll_job_with_diagnostics(&app, &id).await;
    assert_eq!(poll_body["status"], "failed", "{poll_body}");
    assert_eq!(poll_body["error"], "page_out_of_range", "{poll_body}");
    assert_eq!(
        poll_diagnostics, sync_diagnostics,
        "the poll must report what the sync refusal reported",
    );

    let (collect_status, collect_diagnostics, _) = collect_result_with_diagnostics(&app, &id).await;
    assert_eq!(collect_status, StatusCode::CONFLICT);
    assert_eq!(
        collect_diagnostics, sync_diagnostics,
        "…and so must the collect",
    );
}

/// The bytes a *successful* render produces are untouched by any of this: the
/// same document under a ceiling it fits reports its diagnostics on a `200`
/// and is byte-identical to the pre-475 render.
///
/// Zero engine-byte delta, pinned on the path this issue actually edited —
/// `render_output` now returns a `RenderFailure` instead of an `ApiError`, and
/// that must not have moved a single rendered byte.
#[tokio::test]
async fn issue475_the_success_path_is_byte_identical_and_still_reports() {
    let roomy = app_with_page_ceiling(500);
    let body = diagnostic_body_over_the_page_ceiling(&serde_json::json!({}));

    let (status, ctype, diagnostics, bytes) = post_render_with_diagnostics(&roomy, &body).await;
    assert_eq!(status, StatusCode::OK, "the document fits this ceiling");
    assert_eq!(ctype.as_deref(), Some("application/pdf"));
    assert_valid_pdf(&bytes);
    engine_entry(&diagnostics, "W0003");

    // The async render of the same body: identical bytes AND identical
    // diagnostics — the parity property 473 established, still holding after
    // the carrier moved off the result.
    let (status, _loc, submitted) = post_job(&roomy, &body).await;
    assert_eq!(status, StatusCode::ACCEPTED, "submit body: {submitted}");
    let id = submitted["job_id"].as_str().expect("job_id").to_owned();
    assert_eq!(poll_until_terminal(&roomy, &id).await, "done");
    let (status, collected, async_bytes) = collect_result_with_diagnostics(&roomy, &id).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        async_bytes, bytes,
        "the async result must be byte-identical"
    );
    assert_eq!(collected, diagnostics, "…and report the same diagnostics");
}

// ---------------------------------------------------------------------------
// GH #199: every page of a multi-page document in one raster render
// ---------------------------------------------------------------------------

/// A three-slide carousel authored the way social templates are: in CSS px,
/// 1080 × 1350, each slide its own page.
const CAROUSEL_HTML: &str = "<!doctype html><html><body>\
    <section style=\"break-after: page; background: #c00; height: 100%\">one</section>\
    <section style=\"break-after: page; background: #0c0; height: 100%\">two</section>\
    <section style=\"background: #00c; height: 100%\">three</section>\
    </body></html>";
const CAROUSEL_CSS: &str =
    "@page { size: 1080px 1350px; margin: 0 } html, body { margin: 0; height: 100% }";

/// A `POST /render` body for [`CAROUSEL_HTML`] with these `options`.
fn carousel_body(options: &serde_json::Value) -> String {
    serde_json::to_string(&serde_json::json!({
        "html": CAROUSEL_HTML,
        "css": CAROUSEL_CSS,
        "assets": {},
        "options": options,
    }))
    .unwrap()
}

/// Read a stored zip back through its central directory, checking every
/// CRC, as an unzip would. Returns `(name, bytes)` in archive order.
fn unzip(zip: &[u8]) -> Vec<(String, Vec<u8>)> {
    let u16_at = |i: usize| u16::from_le_bytes([zip[i], zip[i + 1]]);
    let u32_at = |i: usize| u32::from_le_bytes([zip[i], zip[i + 1], zip[i + 2], zip[i + 3]]);
    assert_eq!(&zip[..4], b"PK\x03\x04", "a zip starts with a local header");
    let eocd = zip.len() - 22;
    assert_eq!(u32_at(eocd), 0x0605_4b50, "end of central directory");
    let count = usize::from(u16_at(eocd + 10));
    let mut at = u32_at(eocd + 16) as usize;
    let mut files = Vec::new();
    for _ in 0..count {
        assert_eq!(u32_at(at), 0x0201_4b50, "central directory header");
        let crc = u32_at(at + 16);
        let size = u32_at(at + 20) as usize;
        let name_len = usize::from(u16_at(at + 28));
        let local = u32_at(at + 42) as usize;
        let name = String::from_utf8(zip[at + 46..at + 46 + name_len].to_vec()).unwrap();
        let start = local + 30 + usize::from(u16_at(local + 26));
        let data = zip[start..start + size].to_vec();
        assert_eq!(crc32fast::hash(&data), crc, "CRC of {name}");
        files.push((name, data));
        at += 46 + name_len;
    }
    files
}

/// ACCEPTANCE (GH #199): `pages: "all"` answers one zip holding one image per
/// page, named by page number, each at the template's exact pixel size, and
/// each the same image a single-page render of that page gives.
#[tokio::test]
async fn gh199_pages_all_answers_a_zip_of_every_page() {
    let app = app();
    let (status, ctype, body) = post_render(
        &app,
        &carousel_body(&serde_json::json!({ "format": "png", "pages": "all" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(ctype.as_deref(), Some("application/zip"));
    let files = unzip(&body);
    let names: Vec<_> = files.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["page-1.png", "page-2.png", "page-3.png"]);
    for (index, (name, png)) in files.iter().enumerate() {
        assert_eq!(png_dimensions(png), (1080, 1350), "{name}: exact px size");
        let (status, _, single) = post_render(
            &app,
            &carousel_body(&serde_json::json!({ "format": "png", "page": index })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(png, &single, "{name}: same image as a single-page render");
    }
    assert_ne!(files[0].1, files[1].1, "the slides are different pages");
}

/// A list picks pages, in the caller's order, and JPEG entries say `.jpg`.
#[tokio::test]
async fn gh199_a_page_list_is_answered_in_the_order_asked() {
    let app = app();
    let (status, ctype, body) = post_render(
        &app,
        &carousel_body(&serde_json::json!({ "format": "jpeg", "pages": [2, 0] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert_eq!(ctype.as_deref(), Some("application/zip"));
    let files = unzip(&body);
    let names: Vec<_> = files.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["page-3.jpg", "page-1.jpg"]);
    for (name, jpeg) in &files {
        assert_eq!(&jpeg[..2], b"\xff\xd8", "{name} is a JPEG");
    }
}

/// `width_px` / `height_px` give an exact size whatever unit the page was
/// authored in: a 96 × 48 mm page asked for 1080 px wide is 1080 × 540.
#[tokio::test]
async fn gh199_width_px_and_height_px_set_the_exact_size() {
    let app = app();
    for (extra, expected) in [
        (serde_json::json!({ "width_px": 1080 }), (1080, 540)),
        (serde_json::json!({ "height_px": 300 }), (600, 300)),
    ] {
        let mut options = serde_json::json!({ "format": "png" });
        options
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let (status, _, png) = post_render(
            &app,
            &render_body_with_options(RASTER_HTML, &raster_page_options(options)),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::OK,
            "{extra}: {}",
            String::from_utf8_lossy(&png)
        );
        assert_eq!(png_dimensions(&png), expected, "{extra}");
    }
}

/// Every malformed selection or size is refused before anything renders,
/// under a code a caller can branch on.
#[tokio::test]
async fn gh199_malformed_pages_and_sizes_are_refused() {
    let app = app();
    let cases = [
        (
            serde_json::json!({ "page": 0, "pages": "all" }),
            "bad_request",
        ),
        (serde_json::json!({ "pages": [] }), "bad_request"),
        (serde_json::json!({ "pages": [1, 1] }), "bad_request"),
        (serde_json::json!({ "pages": "some" }), "bad_request"),
        (serde_json::json!({ "pages": [0, 5] }), "page_out_of_range"),
        (
            serde_json::json!({ "dpi": 96.0, "width_px": 1080 }),
            "bad_request",
        ),
        (
            serde_json::json!({ "width_px": 1080, "height_px": 1350 }),
            "bad_request",
        ),
        (serde_json::json!({ "width_px": 0 }), "bad_request"),
        (serde_json::json!({ "height_px": 20001 }), "bad_request"),
    ];
    for (extra, code) in cases {
        let mut options = serde_json::json!({ "format": "png" });
        options
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let (status, _, body) = post_render(&app, &carousel_body(&options)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{extra}");
        let v: serde_json::Value = serde_json::from_slice(&body).expect("JSON error body");
        assert_eq!(v["error"], code, "{extra}: {v}");
    }
}

/// The total ceiling sums the selected pages and refuses before painting
/// any; a selection under it renders.
#[tokio::test]
async fn gh199_the_total_pixel_ceiling_bounds_the_whole_selection() {
    let mut config = Config::from_env();
    config.store_max_bytes = 256 * 1024 * 1024;
    // Two slides fit, three do not.
    config.max_raster_total_pixels = 2 * 1080 * 1350;
    let app = build_app(AppState::new(config).expect("memory store always builds"));

    let (status, _, body) = post_render(
        &app,
        &carousel_body(&serde_json::json!({ "format": "png", "pages": "all" })),
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    let v: serde_json::Value = serde_json::from_slice(&body).expect("JSON error body");
    assert_eq!(v["error"], "raster_too_large");
    let message = v["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("OTISK_MAX_RASTER_TOTAL_PIXELS") && message.contains('3'),
        "the refusal names the page count and the ceiling; got {message:?}",
    );

    let (status, _, _) = post_render(
        &app,
        &carousel_body(&serde_json::json!({ "format": "png", "pages": [0, 1] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "two slides are under the ceiling");

    // A single page answers to the per-page ceiling alone, as it always
    // did: the total is not a new limit on `page` renders.
    let mut config = Config::from_env();
    config.store_max_bytes = 256 * 1024 * 1024;
    config.max_raster_total_pixels = 1;
    let app = build_app(AppState::new(config).expect("memory store always builds"));
    let (status, ctype, _) = post_render(
        &app,
        &carousel_body(&serde_json::json!({ "format": "png", "page": 1 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "a single page ignores the total");
    assert_eq!(ctype.as_deref(), Some("image/png"));
}

/// The refusals keep the precedence the single-page path always had: a
/// document over the page ceiling asked for too many pixels is refused for
/// the pixels (`413`), as before, not for the pages.
#[tokio::test]
async fn gh199_the_pixel_ceiling_still_answers_before_the_page_ceiling() {
    let mut config = Config::from_env();
    config.store_max_bytes = 256 * 1024 * 1024;
    config.max_pages = 2;
    config.max_raster_pixels = 10_000;
    let app = build_app(AppState::new(config).expect("memory store always builds"));
    for options in [
        serde_json::json!({ "format": "png", "page": 0 }),
        serde_json::json!({ "format": "png", "pages": "all" }),
    ] {
        let (status, _, body) = post_render(&app, &carousel_body(&options)).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{options}");
        let v: serde_json::Value = serde_json::from_slice(&body).expect("JSON error body");
        assert_eq!(v["error"], "raster_too_large", "{options}: {v}");
    }
}

/// With `store_output`, every page is its own stored object, listed in order
/// with its pixel size; the objects are the zip's entries byte for byte.
#[tokio::test]
async fn gh199_store_output_stores_each_page() {
    let app = app();
    let body = serde_json::json!({
        "html": CAROUSEL_HTML,
        "css": CAROUSEL_CSS,
        "assets": {},
        "store_output": true,
        "options": { "format": "png", "pages": "all" },
    });
    let (status, ctype, resp) = post_render(&app, &serde_json::to_string(&body).unwrap()).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&resp));
    assert_eq!(ctype.as_deref(), Some("application/json"));
    let v: serde_json::Value = serde_json::from_slice(&resp).expect("JSON body");
    let pages = v["pages"].as_array().expect("pages");
    assert_eq!(pages.len(), 3);

    let (_, _, zip) = post_render(
        &app,
        &carousel_body(&serde_json::json!({ "format": "png", "pages": "all" })),
    )
    .await;
    let files = unzip(&zip);
    for (index, (page, (name, png))) in pages.iter().zip(&files).enumerate() {
        assert_eq!(page["page"], index, "{page}");
        assert_eq!(page["content_type"], "image/png", "{page}");
        assert_eq!(page["width_px"], 1080, "{page}");
        assert_eq!(page["height_px"], 1350, "{page}");
        assert_eq!(
            page["sha256"],
            sha256_hex(png),
            "{name}: the stored object is that page"
        );
        assert_eq!(page["bytes"].as_u64(), Some(png.len() as u64));
        let sha = page["sha256"].as_str().unwrap();
        assert_eq!(page["key"], format!("assets/{sha}"));
        let req = Request::builder()
            .method("HEAD")
            .uri(format!("/assets/{sha}"))
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{name} is in the store");
    }
}

/// The async route serves the same zip, byte for byte, under the same type.
#[tokio::test]
async fn gh199_the_async_route_serves_the_same_zip() {
    let app = app();
    let body = carousel_body(&serde_json::json!({ "format": "png", "pages": "all" }));
    let (_, sync_ct, sync_bytes) = post_render(&app, &body).await;

    let (status, _, json) = post_job(&app, &body).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{json}");
    let id = json["job_id"].as_str().expect("job_id").to_owned();
    assert_eq!(poll_until_terminal(&app, &id).await, "done");
    let (status, async_ct, async_bytes) = collect_result(&app, &id).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(async_ct.as_deref(), Some("application/zip"));
    assert_eq!(async_ct, sync_ct);
    assert_eq!(async_bytes, sync_bytes, "byte-identical to the sync answer");
}

/// The new knobs are raster-only like the old ones: on a PDF they are
/// reported, not refused, and the PDF is unchanged.
#[tokio::test]
async fn gh199_the_new_knobs_on_a_pdf_are_reported_not_refused() {
    let app = app();
    for field in ["pages", "width_px", "height_px"] {
        let value = if field == "pages" {
            serde_json::json!("all")
        } else {
            serde_json::json!(1080)
        };
        let (status, ctype, diagnostics, body) = post_render_with_diagnostics(
            &app,
            &carousel_body(&serde_json::json!({ field: value })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{field}");
        assert_eq!(ctype.as_deref(), Some("application/pdf"), "{field}");
        assert!(body.starts_with(b"%PDF-"));
        assert_eq!(
            diagnostics[0]["code"], "option_ignored",
            "{field}: {diagnostics}"
        );
        assert_eq!(diagnostics[0]["field"], field, "{diagnostics}");
        assert_eq!(diagnostics[0]["reason"], "raster_only", "{diagnostics}");
    }
}
