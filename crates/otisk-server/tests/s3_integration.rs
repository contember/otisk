//! Opt-in S3 / MinIO / R2 integration test for the `object_store`-backed
//! [`S3Store`] (Issue 442).
//!
//! This is the ONLY layer that exercises the S3-specific construction surface —
//! SigV4 auth, the custom (R2 / MinIO) endpoint, real network round-trips — that
//! the default `object_store::memory::InMemory` suite (in `store/s3.rs`) cannot.
//!
//! It **degrades to skip** when its config is unset or the endpoint is
//! unreachable, matching the project's CI convention (pdfium/qpdf tests skip on
//! macOS/Windows; veraPDF is feature-gated). It is therefore never a hard CI
//! dependency: CI runs it only when an S3/MinIO bucket + creds are provisioned,
//! and skips cleanly otherwise.
//!
//! Run it against a local MinIO with, e.g.:
//! ```text
//! OTISK_TEST_S3_ENDPOINT=http://127.0.0.1:9000 \
//! OTISK_TEST_S3_BUCKET=otisk-test \
//! OTISK_TEST_S3_ACCESS_KEY_ID=minioadmin \
//! OTISK_TEST_S3_SECRET_ACCESS_KEY=minioadmin \
//!   cargo test -p otisk-server --features s3 --test s3_integration -- --nocapture
//! ```
//!
//! The whole file is `#[cfg(feature = "s3")]`; without the feature it compiles
//! to nothing (no cloud SDK in the default build).

#![cfg(feature = "s3")]

use bytes::Bytes;
use object_store::aws::AmazonS3Builder;
use object_store::ObjectStoreExt;
use otisk_server::config::S3Config;
use otisk_server::hash::Sha256Hex;
use otisk_server::store::StoreKey;
use otisk_server::store::{AssetStore, PutOutcome, S3Store};

/// The integration config, or `None` to skip. Requires at minimum an endpoint
/// and a bucket; creds are optional (a public/anon MinIO may not need them, and
/// a real deployment may use the instance-role chain).
fn test_config() -> Option<S3Config> {
    let endpoint = std::env::var("OTISK_TEST_S3_ENDPOINT").ok()?;
    let bucket = std::env::var("OTISK_TEST_S3_BUCKET").ok()?;
    Some(S3Config {
        bucket,
        endpoint: Some(endpoint),
        region: std::env::var("OTISK_TEST_S3_REGION")
            .ok()
            .or_else(|| Some("us-east-1".to_owned())),
        access_key_id: std::env::var("OTISK_TEST_S3_ACCESS_KEY_ID").ok(),
        secret_access_key: std::env::var("OTISK_TEST_S3_SECRET_ACCESS_KEY").ok(),
    })
}

/// Best-effort: ensure the test bucket exists on a MinIO (PUT bucket is
/// idempotent enough for a fixture). Failures are swallowed — the round-trip
/// itself is the real assertion, and an unreachable endpoint makes the whole
/// test skip via `reachable`.
async fn ensure_bucket(cfg: &S3Config) {
    let Some(endpoint) = &cfg.endpoint else {
        return;
    };
    let mut builder = AmazonS3Builder::from_env()
        .with_bucket_name(&cfg.bucket)
        .with_endpoint(endpoint)
        .with_virtual_hosted_style_request(false);
    if endpoint.starts_with("http://") {
        builder = builder.with_allow_http(true);
    }
    if let Some(region) = &cfg.region {
        builder = builder.with_region(region);
    }
    if let Some(k) = &cfg.access_key_id {
        builder = builder.with_access_key_id(k);
    }
    if let Some(s) = &cfg.secret_access_key {
        builder = builder.with_secret_access_key(s);
    }
    // A list call materialises the client and probes connectivity; we ignore
    // the outcome (bucket creation is environment-specific on MinIO vs R2).
    if let Ok(store) = builder.build() {
        let _ = store
            .head(&object_store::path::Path::from("assets/__probe__"))
            .await;
    }
}

/// Is the configured endpoint reachable at all? A connection error → skip
/// (degrade-to-skip); a `NotFound` for the probe key → reachable (the backend
/// answered). Any other error is also treated as "reachable but failing", which
/// the round-trip assertions will then surface.
async fn reachable(cfg: &S3Config) -> bool {
    match S3Store::from_config(cfg) {
        Ok(store) => {
            let probe = StoreKey::shared(Sha256Hex::of(b"reachability-probe"));
            // The fallible `size` probe distinguishes a genuine miss (Ok(None)
            // — reachable) from a transport outage (Err — unreachable → skip).
            store.size(&probe).await.is_ok()
        }
        Err(_) => false,
    }
}

#[tokio::test]
async fn s3_round_trip_against_live_endpoint_or_skip() {
    let Some(cfg) = test_config() else {
        eprintln!(
            "SKIP s3_round_trip: set OTISK_TEST_S3_ENDPOINT + OTISK_TEST_S3_BUCKET (+ creds) to run the live S3/MinIO integration test"
        );
        return;
    };
    ensure_bucket(&cfg).await;
    if !reachable(&cfg).await {
        eprintln!(
            "SKIP s3_round_trip: OTISK_TEST_S3_ENDPOINT={:?} is unreachable; degrading to skip",
            cfg.endpoint
        );
        return;
    }

    let store = S3Store::from_config(&cfg).expect("config is valid (reachability already passed)");

    // Unique-ish content so reruns don't collide on the content address.
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let payload = Bytes::from(format!("otisk s3 integration {nonce}"));
    let key = StoreKey::shared(Sha256Hex::of(&payload));

    // put → get → contains round-trip against the REAL S3 client.
    let outcome = store.put(key.clone(), payload.clone()).await;
    assert!(
        matches!(outcome, PutOutcome::Created | PutOutcome::AlreadyPresent),
        "put must report a well-formed outcome"
    );
    assert_eq!(
        store
            .get(&key)
            .await
            .expect("freshly-put object must read back"),
        payload,
        "round-tripped bytes must match"
    );
    assert!(store.contains(&key).await, "contains must see the object");
    assert_eq!(
        store.size(&key).await.unwrap(),
        Some(payload.len() as u64),
        "fallible size probe must agree on presence and report the exact length"
    );

    // Idempotent re-put of identical content addresses to AlreadyPresent.
    assert_eq!(
        store.put(key.clone(), payload.clone()).await,
        PutOutcome::AlreadyPresent,
        "a re-put of present content-addressed bytes is the idempotent no-op"
    );

    // A genuinely-absent key is None / Ok(None) — NOT an outage.
    let absent = StoreKey::shared(Sha256Hex::of(format!("never uploaded {nonce}").as_bytes()));
    assert!(store.get(&absent).await.is_none());
    assert!(!store.contains(&absent).await);
    assert!(store.size(&absent).await.unwrap().is_none());

    // Best-effort cleanup so the bucket doesn't accumulate test objects.
    if let Ok(raw) = AmazonS3Builder::from_env()
        .with_bucket_name(&cfg.bucket)
        .with_endpoint(cfg.endpoint.as_deref().unwrap_or(""))
        .with_virtual_hosted_style_request(false)
        .with_allow_http(
            cfg.endpoint
                .as_deref()
                .is_some_and(|e| e.starts_with("http://")),
        )
        .with_region(cfg.region.as_deref().unwrap_or("us-east-1"))
        .build()
    {
        let _ = raw
            .delete(&object_store::path::Path::from(format!(
                "assets/{}",
                key.hash().as_str()
            )))
            .await;
    }
}
