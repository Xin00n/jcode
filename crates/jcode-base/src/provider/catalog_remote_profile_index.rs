//! Cached per-profile model maps for the remote (client-side) route builder.
//!
//! `remote_openai_compatible_route_for_model` used to resolve every configured
//! OpenAI-compatible profile and read its on-disk catalog for *each* model it
//! was asked about. Building a picker for a few thousand models therefore
//! resolved profiles and re-read catalogs a few thousand times, which is the
//! single largest cost in the remote fallback path.
//!
//! Both inputs change rarely: profile definitions come from config (bumped by
//! `config_reload_generation`), their credentials live in env/config files
//! (bumped by the auth generation), and their model catalogs come from the
//! on-disk caches (whose mtimes key the catalog index). So resolve once, build
//! a model -> route-source map per profile, and keep it until one of those
//! generations moves.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

/// One configured OpenAI-compatible profile, resolved once.
#[derive(Debug)]
pub(super) struct ResolvedProfileRoutes {
    pub(super) resolved: crate::provider_catalog::ResolvedOpenAiCompatibleProfile,
    /// Model id -> whether it came from the profile's live catalog rather than
    /// its static fallback list.
    models: HashMap<String, bool>,
}

impl ResolvedProfileRoutes {
    /// Whether this profile serves `model` at all (live catalog or static list).
    pub(super) fn contains_model(&self, model: &str) -> bool {
        self.models.contains_key(model)
    }
}

/// All configured profiles plus a flat model -> profile lookup.
#[derive(Debug, Default)]
pub(super) struct ProfileRouteIndex {
    profiles: Vec<ResolvedProfileRoutes>,
    /// Model id -> index into `profiles`. First configured profile that claims
    /// a model wins, matching the old sequential loop order.
    by_model: HashMap<String, usize>,
}

impl ProfileRouteIndex {
    /// Route source for `model`, or `None` when no configured profile claims it.
    pub(super) fn lookup(&self, model: &str) -> Option<(&ResolvedProfileRoutes, bool)> {
        let index = *self.by_model.get(model)?;
        let profile = self.profiles.get(index)?;
        Some((profile, *profile.models.get(model)?))
    }

    /// Resolved profile addressed by its display name (the label the remote
    /// server reports), matching `openai_compatible_profile_id_for_display_name`
    /// followed by a by-id lookup.
    pub(super) fn resolved_for_display_name(
        &self,
        display_name: &str,
    ) -> Option<&ResolvedProfileRoutes> {
        let trimmed = display_name.trim();
        self.profiles.iter().find(|profile| {
            profile.resolved.id == trimmed.to_ascii_lowercase()
                || profile.resolved.display_name.eq_ignore_ascii_case(trimmed)
        })
    }

    fn build() -> Self {
        let mut profiles = Vec::new();
        let mut by_model = HashMap::new();

        for profile in crate::provider_catalog::openai_compatible_profiles()
            .iter()
            .copied()
        {
            if !crate::provider_catalog::openai_compatible_profile_is_configured(profile) {
                continue;
            }
            let resolved = crate::provider_catalog::resolve_openai_compatible_profile(profile);
            let models = profile_model_map(&resolved, profile);
            let slot = profiles.len();
            for model in models.keys() {
                by_model.entry(model.clone()).or_insert(slot);
            }
            profiles.push(ResolvedProfileRoutes { resolved, models });
        }

        Self { profiles, by_model }
    }
}

/// Model -> `from_live_catalog` for one resolved profile.
///
/// Live catalog entries win over static ones, and duplicates keep the first
/// occurrence, matching `remote_openai_compatible_profile_models`.
fn profile_model_map(
    resolved: &crate::provider_catalog::ResolvedOpenAiCompatibleProfile,
    profile: crate::provider_catalog::OpenAiCompatibleProfile,
) -> HashMap<String, bool> {
    let mut models: HashMap<String, bool> = HashMap::new();

    if let Some(index) = crate::provider::openrouter::namespace_catalog_index(&resolved.id) {
        let source_matches = index
            .source_api_base()
            .and_then(crate::provider_catalog::normalize_api_base)
            == crate::provider_catalog::normalize_api_base(&resolved.api_base);
        if source_matches {
            for model in &index.models {
                let id = model.id.trim().to_string();
                if !id.is_empty() {
                    models.entry(id).or_insert(true);
                }
            }
        }
    }

    for model in crate::provider_catalog::openai_compatible_profile_static_models(profile) {
        let id = model.trim().to_string();
        if !id.is_empty() {
            models.entry(id).or_insert(false);
        }
    }

    models
}

/// Memo key: profile definitions, the credentials that decide which profiles
/// are configured, and the catalogs they read all have to be unchanged for a
/// cached index to stay valid.
///
/// The credential fingerprint matters most: tests and `/login` both set API-key
/// env vars and then expect the new profile to appear immediately. Without it
/// the memo would keep answering from the pre-credential profile set.
#[derive(Debug, Clone, PartialEq, Eq)]
struct IndexKey {
    config_generation: u64,
    catalog_generation: u64,
    credential_fingerprint: u64,
}

/// Fingerprint of the env/config values that decide whether a profile is
/// configured: each profile's API-key env var plus the shared local-enabled
/// and named-profile selectors. Cheap: a handful of env lookups, no file I/O.
fn credential_fingerprint() -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for profile in crate::provider_catalog::openai_compatible_profiles() {
        std::env::var_os(profile.api_key_env).hash(&mut hasher);
    }
    std::env::var_os(crate::provider_catalog::OPENAI_COMPAT_LOCAL_ENABLED_ENV).hash(&mut hasher);
    std::env::var_os("JCODE_NAMED_PROVIDER_PROFILE").hash(&mut hasher);
    std::env::var_os("JCODE_OPENROUTER_ALLOW_NO_AUTH").hash(&mut hasher);
    hasher.finish()
}

type ProfileIndexMemo = Option<(IndexKey, Arc<ProfileRouteIndex>)>;

static PROFILE_ROUTE_INDEX: LazyLock<Mutex<ProfileIndexMemo>> = LazyLock::new(|| Mutex::new(None));

fn current_key() -> IndexKey {
    IndexKey {
        config_generation: crate::config::config_reload_generation(),
        catalog_generation: crate::provider::catalog_memo::catalog_generation(),
        credential_fingerprint: credential_fingerprint(),
    }
}

/// The memoized profile route index for the current config/catalog generation.
pub(super) fn profile_route_index() -> Arc<ProfileRouteIndex> {
    let key = current_key();
    if let Ok(memo) = PROFILE_ROUTE_INDEX.lock()
        && let Some((cached_key, index)) = memo.as_ref()
        && *cached_key == key
    {
        return Arc::clone(index);
    }

    let index = Arc::new(ProfileRouteIndex::build());
    if let Ok(mut memo) = PROFILE_ROUTE_INDEX.lock() {
        *memo = Some((key, Arc::clone(&index)));
    }
    index
}
