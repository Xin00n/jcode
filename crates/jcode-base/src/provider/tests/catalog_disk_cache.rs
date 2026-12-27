use super::*;
use crate::provider::catalog_memo::catalog_disk_cache;

fn seed_routes() -> Vec<ModelRoute> {
    vec![
        build_openai_api_key_route("gpt-seeded-alpha", true, ""),
        build_openai_api_key_route("gpt-seeded-beta", true, ""),
    ]
}

#[test]
fn route_catalog_seed_round_trips_and_keys_on_stable_inputs() {
    with_clean_provider_test_env(|| {
        let rt = enter_test_runtime();
        let _guard = rt.enter();
        let provider = test_multi_provider_with_openai();
        let routes = seed_routes();
        let listable = listable_model_names_from_routes(&routes);

        catalog_disk_cache::save_seed(&provider.routes_seed_key(), &routes, &listable);

        let seeded = catalog_disk_cache::load_seed(&provider.routes_seed_key(), "scope-key")
            .expect("seed written by this process must load back");
        assert_eq!(seeded.scope_key, "scope-key");
        assert_eq!(seeded.routes, routes);
        assert_eq!(seeded.listable_models, listable);
        assert_eq!(seeded.auth_generation, pricing::auth_pricing_generation());
        assert_eq!(seeded.catalog_generation, catalog_generation());
    });
}

#[test]
fn route_catalog_seed_rejects_a_different_catalog_identity() {
    with_clean_provider_test_env(|| {
        let rt = enter_test_runtime();
        let _guard = rt.enter();
        let provider = test_multi_provider_with_openai();
        let routes = seed_routes();
        let listable = listable_model_names_from_routes(&routes);
        catalog_disk_cache::save_seed(&provider.routes_seed_key(), &routes, &listable);

        // A provider instance with a different active model must not serve
        // another model's catalog.
        let other = test_multi_provider_with_openai();
        let key = provider.routes_seed_key();
        assert_eq!(key, other.routes_seed_key());
        other.set_model("gpt-seeded-other").unwrap();
        assert_ne!(key, other.routes_seed_key());
        assert!(catalog_disk_cache::load_seed(&other.routes_seed_key(), "scope").is_none());
    });
}

#[test]
fn route_catalog_seed_is_ignored_when_expired_or_oversized() {
    with_clean_provider_test_env(|| {
        let rt = enter_test_runtime();
        let _guard = rt.enter();
        let provider = test_multi_provider_with_openai();
        let routes = seed_routes();
        let listable = listable_model_names_from_routes(&routes);
        catalog_disk_cache::save_seed(&provider.routes_seed_key(), &routes, &listable);

        // Rewrite the persisted file with a timestamp past the max age.
        let path = crate::storage::app_config_dir()
            .unwrap()
            .join("route_catalog_seed.json");
        let mut stored: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let old = crate::provider::catalog_memo::catalog_disk_cache::seed_timestamp_for_tests();
        stored["saved_at_unix_secs"] = serde_json::json!(old.saturating_sub(60 * 60 * 24 * 30));
        std::fs::write(&path, serde_json::to_vec(&stored).unwrap()).unwrap();
        assert!(catalog_disk_cache::load_seed(&provider.routes_seed_key(), "scope").is_none());

        // A future timestamp (clock skew beyond tolerance) is also rejected.
        stored["saved_at_unix_secs"] = serde_json::json!(old + 60 * 60);
        std::fs::write(&path, serde_json::to_vec(&stored).unwrap()).unwrap();
        assert!(catalog_disk_cache::load_seed(&provider.routes_seed_key(), "scope").is_none());

        // An oversized file is skipped without parsing.
        std::fs::write(&path, vec![b' '; 9 * 1024 * 1024]).unwrap();
        assert!(catalog_disk_cache::load_seed(&provider.routes_seed_key(), "scope").is_none());
    });
}

#[test]
fn cold_start_serves_the_persisted_catalog_before_building() {
    with_clean_provider_test_env(|| {
        let rt = enter_test_runtime();
        let _guard = rt.enter();
        let provider = test_multi_provider_with_openai();
        let routes = seed_routes();
        let listable = listable_model_names_from_routes(&routes);
        catalog_disk_cache::save_seed(&provider.routes_seed_key(), &routes, &listable);
        crate::provider::catalog_memo::reset_disk_seed_loaded_for_tests();

        let entry = provider.fresh_routes_memo_entry();
        assert_eq!(entry.routes, routes);
        assert_eq!(entry.listable_models, listable);
    });
}

#[test]
fn catalog_generation_bump_invalidates_the_disk_seed() {
    with_clean_provider_test_env(|| {
        let rt = enter_test_runtime();
        let _guard = rt.enter();
        let provider = test_multi_provider_with_openai();
        let routes = seed_routes();
        let listable = listable_model_names_from_routes(&routes);
        catalog_disk_cache::save_seed(&provider.routes_seed_key(), &routes, &listable);
        crate::provider::catalog_memo::reset_disk_seed_loaded_for_tests();

        let seeded = provider.fresh_routes_memo_entry();
        assert_eq!(seeded.routes, routes);
        let seeded_generation = seeded.catalog_generation;

        bump_catalog_generation();
        let rebuilt = provider.fresh_routes_memo_entry();
        assert!(
            rebuilt.catalog_generation > seeded_generation,
            "a generation bump must force a fresh build instead of re-serving the seed"
        );
    });
}
