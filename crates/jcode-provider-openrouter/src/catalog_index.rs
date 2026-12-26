//! O(1) lookup index over a on-disk catalog cache file.
//!
//! Every routing/pricing helper used to re-read the whole `/models` cache and
//! scan it linearly per model. On an OpenRouter-scale catalog that is ~6k
//! models x ~6k linear scans while building one model picker, which is the
//! dominant cost of that path (minutes, not milliseconds).
//!
//! This module keeps one derived index per cache file, keyed by path plus the
//! file's mtime so a rewritten cache invalidates it for free. Callers get
//! hash lookups instead of scans. The index borrows the same freshness rule as
//! [`super::load_disk_cache_entry_for_path`]: a stale cache yields `None`, so
//! behavior matches the previous loader exactly.

use super::*;
use std::collections::HashSet;
use std::sync::Arc;

/// Precomputed lookups for one catalog cache file's contents.
#[derive(Debug)]
pub struct CatalogIndex {
    /// Model ids in catalog order, for callers that still need the list.
    pub models: Vec<ModelInfo>,
    /// Catalog entry by model id.
    entries: HashMap<String, ModelInfo>,
    /// Id set for membership tests without building a route.
    ids: HashSet<String>,
    /// Validated release timestamps by model id.
    timestamps: ModelTimestampIndex,
    /// Endpoint that produced this catalog, when the writer recorded it.
    source_api_base: Option<String>,
}

impl CatalogIndex {
    fn from_models(models: Vec<ModelInfo>, source_api_base: Option<String>) -> Self {
        let mut entries = HashMap::with_capacity(models.len());
        let mut ids = HashSet::with_capacity(models.len());
        let mut timestamps = ModelTimestampIndex::new();

        for model in &models {
            // First occurrence wins, matching `iter().find()` semantics of the
            // previous linear lookups on a catalog with duplicate ids.
            entries
                .entry(model.id.clone())
                .or_insert_with(|| model.clone());
            ids.insert(model.id.clone());
            if let Some(created) = normalize_model_created_timestamp(model.created) {
                timestamps.entry(model.id.clone()).or_insert(created);
            }
        }

        Self {
            models,
            entries,
            ids,
            timestamps,
            source_api_base,
        }
    }

    /// API base recorded by the catalog writer, if any. Used to verify a
    /// profile's cache actually came from that profile's endpoint.
    pub fn source_api_base(&self) -> Option<&str> {
        self.source_api_base.as_deref()
    }

    pub fn pricing(&self, model_id: &str) -> Option<&ModelPricing> {
        self.entries.get(model_id).map(|model| &model.pricing)
    }

    pub fn entry(&self, model_id: &str) -> Option<&ModelInfo> {
        self.entries.get(model_id)
    }

    /// `None` when the catalog is empty (unknown), matching
    /// `standard_catalog_lists_model`'s optimistic contract.
    pub fn contains(&self, model_id: &str) -> Option<bool> {
        if self.ids.is_empty() {
            return None;
        }
        Some(self.ids.contains(model_id))
    }

    pub fn timestamp(&self, model_id: &str) -> Option<u64> {
        model_created_timestamp_from_index(model_id, &self.timestamps)
    }

    pub fn timestamps(&self) -> &ModelTimestampIndex {
        &self.timestamps
    }
}

#[derive(Debug, Clone)]
struct CatalogIndexMemoEntry {
    modified_at: Option<SystemTime>,
    index: Option<Arc<CatalogIndex>>,
}

static CATALOG_INDEX_MEMO: LazyLock<Mutex<HashMap<PathBuf, CatalogIndexMemoEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Derive (or reuse) the index for a catalog cache file.
pub(super) fn catalog_index_for_path(path: PathBuf) -> Option<Arc<CatalogIndex>> {
    let modified_at = disk_cache_modified_at(&path);

    if let Ok(memo) = CATALOG_INDEX_MEMO.lock()
        && let Some(entry) = memo.get(&path)
        && entry.modified_at == modified_at
    {
        return entry.index.clone();
    }

    let index = load_disk_cache_entry_from_path(path.clone()).map(|cache| {
        let source_api_base = cache.source_api_base.clone();
        Arc::new(CatalogIndex::from_models(cache.models, source_api_base))
    });

    if let Ok(mut memo) = CATALOG_INDEX_MEMO.lock() {
        // Bound the memo: cache paths are few (one per namespace) but a
        // namespace is user-controlled, so never grow without limit.
        if memo.len() > 64 {
            memo.clear();
        }
        memo.insert(
            path,
            CatalogIndexMemoEntry {
                modified_at,
                index: index.clone(),
            },
        );
    }

    index
}

/// Index over the standard (default namespace) catalog cache.
pub(super) fn default_catalog_index() -> Option<Arc<CatalogIndex>> {
    catalog_index_for_path(cache_path())
}

/// Index for a named catalog cache namespace (e.g. a direct profile id).
pub(super) fn namespace_catalog_index(namespace: &str) -> Option<Arc<CatalogIndex>> {
    catalog_index_for_path(cache_path_for_namespace(namespace))
}
