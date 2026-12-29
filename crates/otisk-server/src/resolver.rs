//! Build the engine's [`otisk::InMemoryResolver`] from the store for one
//! render request.
//!
//! The spec is explicit: *reuse* the engine's well-tested
//! [`otisk::InMemoryResolver`] (a `HashMap<String, Vec<u8>>` keyed by URL),
//! don't invent a new resolver type. For each entry in the request's `assets`
//! map (`{ url-as-referenced-in-html/css → sha256 }`), we look the content up
//! in the store by its hash and register it under the URL the engine will ask
//! for. The result is passed to `EngineBuilder::with_asset_resolver`.
//!
//! Pre-validation (every referenced hash is present → else `422`) happens in
//! the route handler *before* this runs, so by the time we populate the
//! resolver every `get` is expected to hit; a race-evicted asset would be
//! caught by the pin held across the render, but we still treat a miss here as
//! a hard error rather than silently rendering with a missing asset.

use std::collections::HashMap;

use otisk::InMemoryResolver;

use crate::hash::Sha256Hex;
use crate::store::{AssetStore, StoreKey};

/// A referenced asset that the store could not satisfy when populating the
/// resolver. Carries both the URL (so the diagnostic names what the document
/// asked for) and the hash (so the client knows which content to re-upload).
#[derive(Debug)]
pub struct MissingAsset {
    /// The URL as referenced in the HTML/CSS (the `assets` map key).
    pub url: String,
    /// The content hash that was not in the store.
    pub hash: Sha256Hex,
}

/// Populate an [`InMemoryResolver`] from `store` for every `(url, key)` in
/// `assets`.
///
/// Returns the populated resolver on success, or the list of `(url, hash)`
/// pairs the store could not satisfy. The caller pre-validates presence and
/// pins the keys, so the `Err` arm is effectively the lost-a-race guard.
pub async fn build_resolver(
    store: &dyn AssetStore,
    assets: &HashMap<String, StoreKey>,
) -> Result<InMemoryResolver, Vec<MissingAsset>> {
    let mut resolver = InMemoryResolver::new();
    let mut missing = Vec::new();
    for (url, key) in assets {
        match store.get(key).await {
            // The engine resolver keys on the URL as written in the document
            // (decoded names — see InMemoryResolver::add docs); `url` here is
            // exactly that key, so registration and lookup agree.
            Some(bytes) => resolver.add(url.clone(), bytes.to_vec()),
            // The diagnostic names the CONTENT ADDRESS, never the namespace —
            // an error body must not tell a caller whose keyspace was searched.
            None => missing.push(MissingAsset {
                url: url.clone(),
                hash: key.hash().clone(),
            }),
        }
    }
    if missing.is_empty() {
        Ok(resolver)
    } else {
        Err(missing)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::MemoryStore;
    use bytes::Bytes;
    use otisk::AssetResolver;

    #[tokio::test]
    async fn build_resolver_registers_under_url_keys() {
        let store = MemoryStore::new(1024);
        let bytes = Bytes::from_static(b"FONTBYTES");
        let key = StoreKey::shared(Sha256Hex::of(&bytes));
        store.put(key.clone(), bytes.clone()).await;

        let mut assets = HashMap::new();
        assets.insert("fonts/Inter.woff2".to_owned(), key);

        let resolver = build_resolver(&store, &assets).await.expect("all present");
        // The engine will fetch by the document URL, not the hash.
        assert_eq!(resolver.fetch("fonts/Inter.woff2").unwrap(), b"FONTBYTES");
    }

    #[tokio::test]
    async fn build_resolver_reports_missing_hashes_with_urls() {
        let store = MemoryStore::new(1024);
        let mut assets = HashMap::new();
        let absent = Sha256Hex::of(b"never-uploaded");
        assets.insert("img/logo.png".to_owned(), StoreKey::shared(absent.clone()));

        // `InMemoryResolver` (the Ok arm) is not `Debug`, so match rather
        // than `expect_err`.
        let err = match build_resolver(&store, &assets).await {
            Err(missing) => missing,
            Ok(_) => panic!("hash absent — build_resolver must report it missing"),
        };
        assert_eq!(err.len(), 1);
        assert_eq!(err[0].url, "img/logo.png");
        assert_eq!(err[0].hash, absent);
    }
}
