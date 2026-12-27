//! Cold-start seed for the multi-provider route catalog.
//!
//! The first `model_routes()` in a process walks every provider family, reads
//! per-provider disk catalogs, and probes account state. That is the expensive
//! half of opening `/model` right after launch, and the result is nearly
//! identical to the previous process's result. The last live build is
//! persisted here and served as a seed on the next cold start, then replaced
//! by the first live build.
//!
//! The seed is a display cache only. It never marks itself fresh: the memo
//! serves it inside a short window and drops it on the next auth or catalog
//! generation bump, so a login, logout, or completed refresh is reflected
//! immediately.

use super::RoutesMemoEntry;
use crate::provider::{ModelRoute, listable_model_names_from_routes, pricing};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

const ROUTE_CATALOG_SEED_FILE: &str = "route_catalog_seed.json";
const ROUTE_CATALOG_SEED_VERSION: u8 = 1;
const ROUTE_CATALOG_SEED_MAX_AGE_SECS: u64 = 7 * 24 * 60 * 60;
const ROUTE_CATALOG_SEED_MAX_BYTES: u64 = 8 * 1024 * 1024;
const ROUTE_CATALOG_SEED_MAX_ROUTES: usize = 20_000;

#[derive(Serialize, Deserialize)]
struct PersistedRouteCatalogSeed {
    version: u8,
    #[serde(default)]
    seed_key: String,
    #[serde(default)]
    saved_at_unix_secs: u64,
    #[serde(default)]
    routes: Vec<ModelRoute>,
    #[serde(default)]
    listable_models: Vec<String>,
}

/// Borrowed writer view: persisting the catalog must not clone thousands of
/// route strings on the thread that just finished the build.
#[derive(Serialize)]
struct PersistedRouteCatalogSeedRef<'a> {
    version: u8,
    seed_key: &'a str,
    saved_at_unix_secs: u64,
    routes: &'a [ModelRoute],
    listable_models: &'a [String],
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
pub(crate) fn seed_timestamp_for_tests() -> u64 {
    now_unix_secs()
}

fn seed_path() -> Option<PathBuf> {
    match crate::storage::app_config_dir() {
        Ok(dir) => Some(dir.join(ROUTE_CATALOG_SEED_FILE)),
        Err(error) => {
            crate::logging::warn(&format!(
                "Cannot resolve route catalog seed directory: {error}"
            ));
            None
        }
    }
}

/// Cheap content fingerprint so repeated builds that produce the same catalog
/// do not rewrite the seed file on every memo expiry. The destination path is
/// part of the fingerprint: a different config dir is a different file.
fn seed_fingerprint(
    path: &std::path::Path,
    seed_key: &str,
    routes: &[ModelRoute],
    listable_models: &[String],
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    path.hash(&mut hasher);
    seed_key.hash(&mut hasher);
    for route in routes {
        route.model.hash(&mut hasher);
        route.api_method.hash(&mut hasher);
        route.available.hash(&mut hasher);
    }
    for model in listable_models {
        model.hash(&mut hasher);
    }
    hasher.finish()
}

static LAST_SAVED_SEED: std::sync::Mutex<Option<u64>> = std::sync::Mutex::new(None);

/// Persist the catalog from a live build. Best-effort: a write failure only
/// costs the next cold start a full build.
pub(in crate::provider) fn save_seed(
    seed_key: &str,
    routes: &[ModelRoute],
    listable_models: &[String],
) {
    if routes.is_empty() || routes.len() > ROUTE_CATALOG_SEED_MAX_ROUTES {
        return;
    }
    let Some(path) = seed_path() else {
        return;
    };
    let fingerprint = seed_fingerprint(&path, seed_key, routes, listable_models);
    {
        let mut last = LAST_SAVED_SEED
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if *last == Some(fingerprint) {
            return;
        }
        *last = Some(fingerprint);
    }
    let payload = PersistedRouteCatalogSeedRef {
        version: ROUTE_CATALOG_SEED_VERSION,
        seed_key,
        saved_at_unix_secs: now_unix_secs(),
        routes,
        listable_models,
    };
    if let Err(error) = crate::storage::write_json_fast(&path, &payload) {
        crate::logging::warn(&format!(
            "Failed to persist route catalog seed {}: {error}",
            path.display()
        ));
    }
}

/// Persist the seed off the caller's thread when a runtime is available, so a
/// cold-start build never pays JSON serialization of a large catalog on the
/// thread that is opening `/model`.
pub(in crate::provider) fn save_seed_async(
    seed_key: &str,
    entry: &std::sync::Arc<RoutesMemoEntry>,
) {
    let seed_key = seed_key.to_string();
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        let entry = std::sync::Arc::clone(entry);
        handle.spawn_blocking(move || {
            save_seed(&seed_key, &entry.routes, &entry.listable_models);
        });
        return;
    }
    save_seed(seed_key.as_str(), &entry.routes, &entry.listable_models);
}

/// Load the seed matching `seed_key`, stamped with `scope_key` and the current
/// generations so the memo can serve it like any other entry.
pub(in crate::provider) fn load_seed(seed_key: &str, scope_key: &str) -> Option<RoutesMemoEntry> {
    let path = seed_path()?;
    let metadata = match std::fs::metadata(&path) {
        Ok(metadata) => metadata,
        Err(_) => return None,
    };
    if metadata.len() > ROUTE_CATALOG_SEED_MAX_BYTES {
        crate::logging::warn(&format!(
            "Ignoring oversized route catalog seed {}",
            path.display()
        ));
        return None;
    }
    let stored: PersistedRouteCatalogSeed = match crate::storage::read_json(&path) {
        Ok(stored) => stored,
        Err(error) => {
            crate::logging::warn(&format!(
                "Ignoring unreadable route catalog seed {}: {error}",
                path.display()
            ));
            return None;
        }
    };
    if stored.version != ROUTE_CATALOG_SEED_VERSION || stored.seed_key != seed_key {
        return None;
    }
    let now = now_unix_secs();
    if stored.saved_at_unix_secs > now.saturating_add(5 * 60)
        || now.saturating_sub(stored.saved_at_unix_secs) > ROUTE_CATALOG_SEED_MAX_AGE_SECS
    {
        return None;
    }
    if stored.routes.is_empty() || stored.routes.len() > ROUTE_CATALOG_SEED_MAX_ROUTES {
        return None;
    }
    let listable_models = if stored.listable_models.is_empty() {
        listable_model_names_from_routes(&stored.routes)
    } else {
        stored.listable_models
    };
    Some(RoutesMemoEntry {
        built_at: std::time::Instant::now(),
        scope_key: scope_key.to_string(),
        auth_generation: pricing::auth_pricing_generation(),
        catalog_generation: super::catalog_generation(),
        routes: stored.routes,
        listable_models,
    })
}
