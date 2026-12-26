use super::*;

pub fn remote_model_routes_fallback(
    remote_provider_name: Option<&str>,
    remote_available_entries: &[String],
) -> Vec<ModelRoute> {
    // Resolve the configured OpenAI-compatible profiles once for this whole
    // build. The per-model helpers below would otherwise resolve every profile
    // and re-read its catalog for each model in the catalog.
    let profile_index = super::remote_profile_index::profile_route_index();
    remote_model_routes_fallback_with_index(
        remote_provider_name,
        remote_available_entries,
        &profile_index,
    )
}

fn remote_model_routes_fallback_with_index(
    remote_provider_name: Option<&str>,
    remote_available_entries: &[String],
    profile_index: &super::remote_profile_index::ProfileRouteIndex,
) -> Vec<ModelRoute> {
    if remote_provider_name.is_some_and(|name| {
        name.eq_ignore_ascii_case(crate::subscription_catalog::JCODE_PROVIDER_DISPLAY_NAME)
    }) {
        return remote_available_entries
            .iter()
            .filter(|model| is_listable_model_name(model))
            .map(|model| ModelRoute {
                model: model.clone(),
                provider: crate::subscription_catalog::JCODE_PROVIDER_DISPLAY_NAME.to_string(),
                api_method: crate::subscription_catalog::JCODE_ROUTE_API_METHOD.to_string(),
                available: true,
                detail: "jcode subscription routing · managed server-side".to_string(),
                usage: None,
                cheapness: None,
            })
            .collect();
    }

    let auth = AuthStatus::check_fast();
    let mut routes = Vec::new();
    for model in remote_available_entries {
        if !is_listable_model_name(model) {
            continue;
        }

        let openrouter_catalog_model = openrouter_catalog_model_id(model);
        let openrouter_cached = openrouter_catalog_model
            .as_deref()
            .and_then(openrouter::load_endpoints_disk_cache_public);

        if crate::provider::bedrock::BedrockProvider::is_bedrock_model_id(model) {
            let available = auth.bedrock != AuthState::NotConfigured
                || crate::provider::bedrock::BedrockProvider::has_credentials();
            routes.push(ModelRoute {
                model: model.clone(),
                provider: "AWS Bedrock".to_string(),
                api_method: "bedrock".to_string(),
                available,
                detail: if available {
                    String::new()
                } else {
                    "no Bedrock credentials or region; run /login bedrock".to_string()
                },
                usage: None,
                cheapness: None,
            });
            continue;
        }

        if model.contains('/')
            && let Some(route) =
                remote_openai_compatible_route_for_model_indexed(profile_index, model)
        {
            routes.push(route);
            continue;
        }

        if model.contains('/') {
            let cached = openrouter_cached;
            // No cached endpoint means there is no routing annotation yet.
            let auto_detail = match cached.as_ref().and_then(|(eps, _)| eps.first()) {
                Some(endpoint) => format!("→ {}", endpoint.provider_name),
                None => String::new(),
            };
            routes.push(build_openrouter_auto_route(
                model,
                auth.openrouter != AuthState::NotConfigured,
                auto_detail,
            ));
            if let Some((endpoints, age)) = cached {
                let age_str = if age < 3600 {
                    format!("{}m ago", age / 60)
                } else if age < 86400 {
                    format!("{}h ago", age / 3600)
                } else {
                    format!("{}d ago", age / 86400)
                };
                for ep in &endpoints {
                    routes.push(build_openrouter_endpoint_route(
                        model,
                        ep,
                        auth.openrouter != AuthState::NotConfigured,
                        Some(&age_str),
                    ));
                }
            }
            continue;
        }

        let mut added_any = false;

        if provider_for_model(model) == Some("claude") {
            append_simplified_anthropic_model_routes(&mut routes, model.clone(), &auth);
            added_any = true;
        }

        // Names-only broadcasts contain live discoveries, not a release
        // allowlist. Recognize future OpenAI IDs just as full catalog routes do.
        if provider_for_model(model) == Some("openai") {
            let availability = model_availability_for_account(model);
            let (available, detail) = if auth.openai == AuthState::NotConfigured {
                (false, "no credentials".to_string())
            } else {
                match availability.state {
                    AccountModelAvailabilityState::Available => (true, String::new()),
                    AccountModelAvailabilityState::Unavailable => (
                        false,
                        format_account_model_availability_detail(&availability)
                            .unwrap_or_else(|| "not available".to_string()),
                    ),
                    AccountModelAvailabilityState::Unknown => (
                        true,
                        format_account_model_availability_detail(&availability)
                            .unwrap_or_else(|| "availability unknown".to_string()),
                    ),
                }
            };
            routes.push(build_openai_oauth_route(model, available, detail));
            added_any = true;
        }

        if auth.openrouter != AuthState::NotConfigured {
            let catalog_lists_model = openrouter_catalog_model
                .as_deref()
                .and_then(openrouter::standard_catalog_lists_model);
            match (provider_for_model(model), openrouter_cached.as_ref()) {
                (_, Some((endpoints, _age))) => {
                    for ep in endpoints {
                        routes.push(build_openrouter_endpoint_route(model, ep, true, None));
                    }
                    added_any = true;
                }
                // Skip fallback routes for models the OpenRouter catalog
                // definitively does not list (e.g. gpt-5.3-codex-spark).
                (Some("claude"), None) if catalog_lists_model != Some(false) => {
                    routes.push(build_openrouter_fallback_provider_route(
                        model,
                        openrouter_catalog_model.as_deref().unwrap_or(model),
                        "Anthropic",
                    ));
                    added_any = true;
                }
                (Some("openai"), None) if catalog_lists_model != Some(false) => {
                    routes.push(build_openrouter_fallback_provider_route(
                        model,
                        openrouter_catalog_model.as_deref().unwrap_or(model),
                        "OpenAI",
                    ));
                    added_any = true;
                }
                _ => {}
            }
        }

        if let Some(route) = remote_openai_compatible_route_for_model_indexed(profile_index, model)
        {
            routes.push(route);
            added_any = true;
        }

        if !added_any
            && let Some(route) = remote_current_openai_compatible_route_for_model_indexed(
                profile_index,
                remote_provider_name,
                model,
            )
        {
            routes.push(route);
            added_any = true;
        }

        if !added_any && remote_model_should_offer_copilot_route(model) && !model.contains("[1m]") {
            routes.push(build_copilot_route(
                model,
                auth.copilot == AuthState::Available || remote_model_is_server_copilot_only(model),
                String::new(),
            ));
            added_any = true;
        }

        if crate::provider::gemini::is_gemini_model_id(model) {
            routes.push(ModelRoute {
                model: model.clone(),
                provider: "Gemini".to_string(),
                api_method: "code-assist-oauth".to_string(),
                available: auth.gemini == AuthState::Available,
                detail: String::new(),
                usage: None,
                cheapness: None,
            });
            added_any = true;
        }

        if !added_any {
            routes.push(ModelRoute {
                model: model.clone(),
                provider: "unknown".to_string(),
                api_method: "unknown".to_string(),
                available: false,
                detail: "no matching configured provider route".to_string(),
                usage: None,
                cheapness: None,
            });
        }
    }
    routes
}

pub fn remote_model_routes_lightweight_fallback(
    remote_provider_name: Option<&str>,
    remote_available_entries: &[String],
    current_model: &str,
) -> Vec<ModelRoute> {
    let is_jcode_subscription = remote_provider_name.is_some_and(|name| {
        name.eq_ignore_ascii_case(crate::subscription_catalog::JCODE_PROVIDER_DISPLAY_NAME)
    });
    let provider = remote_provider_name
        .map(str::to_string)
        .unwrap_or_else(|| "remote".to_string());
    let mut routes = Vec::new();
    for model in remote_available_entries {
        if !is_listable_model_name(model) {
            continue;
        }
        routes.push(ModelRoute {
            model: model.clone(),
            provider: provider.clone(),
            api_method: if is_jcode_subscription {
                crate::subscription_catalog::JCODE_ROUTE_API_METHOD.to_string()
            } else {
                "remote-catalog".to_string()
            },
            available: true,
            detail: if is_jcode_subscription {
                "jcode subscription routing · managed server-side".to_string()
            } else {
                "refreshing route details…".to_string()
            },
            usage: None,
            cheapness: None,
        });
    }

    if routes.is_empty() && !current_model.is_empty() && current_model != "unknown" {
        routes.push(ModelRoute {
            model: current_model.to_string(),
            provider,
            api_method: "current".to_string(),
            available: true,
            detail: "refreshing model catalog…".to_string(),
            usage: None,
            cheapness: None,
        });
    }

    routes
}

pub fn remote_current_openai_compatible_route_for_model(
    remote_provider_name: Option<&str>,
    model: &str,
) -> Option<ModelRoute> {
    let profile_index = super::remote_profile_index::profile_route_index();
    remote_current_openai_compatible_route_for_model_indexed(
        &profile_index,
        remote_provider_name,
        model,
    )
}

fn remote_current_openai_compatible_route_for_model_indexed(
    profile_index: &super::remote_profile_index::ProfileRouteIndex,
    remote_provider_name: Option<&str>,
    model: &str,
) -> Option<ModelRoute> {
    if model.trim().is_empty() || (!model.contains('/') && provider_for_model(model).is_some()) {
        return None;
    }

    let provider_name = remote_provider_name?.trim();
    let resolved = profile_index
        .resolved_for_display_name(provider_name)
        .filter(|profile| {
            crate::provider_catalog::openai_compatible_profile_by_id(&profile.resolved.id)
                .is_some_and(crate::provider_catalog::openai_compatible_profile_is_configured)
        })?;
    if model.contains('/') && !resolved.contains_model(model) {
        return None;
    }

    Some(ModelRoute {
        model: model.to_string(),
        provider: resolved.resolved.display_name.clone(),
        api_method: format!("openai-compatible:{}", resolved.resolved.id),
        available: true,
        detail: resolved.resolved.api_base.clone(),
        usage: None,
        cheapness: None,
    })
}

pub fn remote_model_should_offer_copilot_route(model: &str) -> bool {
    remote_openai_compatible_route_for_model(model).is_none()
        && (remote_model_is_server_copilot_only(model)
            || crate::provider::copilot::is_known_display_model(model))
}

pub fn remote_openai_compatible_route_for_model(model: &str) -> Option<ModelRoute> {
    let profile_index = super::remote_profile_index::profile_route_index();
    remote_openai_compatible_route_for_model_indexed(&profile_index, model)
}

/// Indexed form of [`remote_openai_compatible_route_for_model`].
///
/// Takes the resolved-profile index built once per catalog build so a route
/// build for thousands of models does not resolve (and re-read the catalog
/// for) every configured profile once per model.
fn remote_openai_compatible_route_for_model_indexed(
    profile_index: &super::remote_profile_index::ProfileRouteIndex,
    model: &str,
) -> Option<ModelRoute> {
    let Some((profile, from_live_catalog)) = profile_index.lookup(model) else {
        // Built-in profiles only. A user-declared `[providers.<name>]` profile
        // from config.toml is still routed, as before (issue #694).
        return named_provider_profile_route_for_model(model);
    };
    let resolved = &profile.resolved;
    let detail = if from_live_catalog {
        resolved.api_base.clone()
    } else if resolved.api_base.trim().is_empty() {
        "fallback: static provider model list".to_string()
    } else {
        format!(
            "{}; fallback: static provider model list",
            resolved.api_base
        )
    };
    Some(ModelRoute {
        model: model.to_string(),
        provider: resolved.display_name.clone(),
        api_method: format!("openai-compatible:{}", resolved.id),
        available: true,
        detail,
        usage: None,
        cheapness: None,
    })
}

/// Route for `model` when it belongs to a user-defined `[providers.<name>]`
/// profile from config.toml.
///
/// Built-in OpenAI-compatible profiles are handled above; without this, a
/// bare model id from a custom profile (e.g. a local MLX server) matches no
/// known provider and falls through to the Copilot heuristic, which then
/// labels it `Copilot` and builds a `copilot:<model>` id that no runtime can
/// resolve (issue #694).
pub(super) fn named_provider_profile_route_for_model(model: &str) -> Option<ModelRoute> {
    named_provider_profile_route_for_model_in(model, &crate::config::config().providers)
}

pub(super) fn named_provider_profile_route_for_model_in(
    model: &str,
    providers: &std::collections::BTreeMap<String, crate::config::NamedProviderConfig>,
) -> Option<ModelRoute> {
    let model = model.trim();
    if model.is_empty() {
        return None;
    }
    for (profile_name, profile_config) in providers {
        if !named_provider_profile_routes(profile_name, profile_config)
            .iter()
            .any(|route| route.model == model)
        {
            continue;
        }
        let detail = if profile_config.base_url.trim().is_empty() {
            "configured provider profile".to_string()
        } else {
            profile_config.base_url.trim().to_string()
        };
        return Some(ModelRoute {
            model: model.to_string(),
            provider: profile_name.clone(),
            api_method: format!("openai-compatible:{}", profile_name),
            available: true,
            detail,
            usage: None,
            cheapness: None,
        });
    }
    None
}

pub fn remote_model_is_server_copilot_only(model: &str) -> bool {
    !model.is_empty()
        && !model.contains('/')
        && remote_openai_compatible_route_for_model(model).is_none()
        && !matches!(
            provider_for_model(model),
            Some("claude" | "openai" | "gemini" | "cursor")
        )
}
