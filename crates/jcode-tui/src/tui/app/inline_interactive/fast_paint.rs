//! Instant first paint for the `/model` picker.
//!
//! Opening `/model` on a large local catalog (OpenRouter-scale, thousands of
//! models) used to build every route, expand the reasoning-effort ladder, read
//! three disk stores, and sort the whole entry list before the picker could
//! paint. That is hundreds of milliseconds of UI-thread work per open.
//!
//! The full build still happens, but off the UI thread. This module only
//! produces a small, bounded preview so the picker is usable immediately:
//! no disk reads, no usage enrichment, no timestamp index, and a hard cap on
//! the number of rows built.

use super::*;
use crate::tui::{InlineInteractiveState, PickerAction, PickerEntry, PickerKind, PickerOption};
use std::collections::HashSet;

/// Hard cap on preview rows. Big enough to fill any terminal viewport several
/// times over, small enough that building it stays under a frame.
pub(super) const MODEL_PICKER_PREVIEW_LIMIT: usize = 150;

/// Bound the model list used to build the preview routes so the synchronous
/// first-paint path never walks a multi-thousand-model catalog. The current
/// model is always kept so it can be shown as selected.
pub(super) fn bounded_preview_display_models(
    current_model: &str,
    models: Vec<String>,
) -> Vec<String> {
    if models.len() <= MODEL_PICKER_PREVIEW_LIMIT {
        return models;
    }
    let mut bounded: Vec<String> = models
        .into_iter()
        .take(MODEL_PICKER_PREVIEW_LIMIT)
        .collect();
    if !current_model.trim().is_empty() && !bounded.iter().any(|model| model == current_model) {
        bounded.push(current_model.to_string());
    }
    bounded
}

fn preview_entry_from_route(
    route: crate::provider::ModelRoute,
    is_remote: bool,
    current_model: &str,
    current_api_method: Option<&str>,
) -> PickerEntry {
    let estimated_reference_cost_micros = route.estimated_reference_cost_micros();
    let option = PickerOption {
        provider: route.provider,
        api_method: route.api_method,
        available: route.available,
        detail: route.detail,
        estimated_reference_cost_micros,
    };
    let is_current = route.model == current_model
        && (is_remote || current_api_method.is_none_or(|method| method == option.api_method));
    PickerEntry {
        name: route.model,
        options: vec![option],
        action: PickerAction::Model,
        selected_option: 0,
        is_current,
        is_default: false,
        is_favorite: false,
        recommended: false,
        recommendation_rank: usize::MAX,
        usage_score: 0,
        old: false,
        created_date: None,
        effort: None,
    }
}

/// Build a bounded preview from provider display routes.
///
/// The current model is always included and placed first so the picker opens
/// with the selection where the user expects it. Everything expensive in the
/// full builder is deliberately skipped: usage enrichment, favorites lookup,
/// OpenRouter created timestamps, and the global recommendation sort.
pub(super) fn build_model_picker_preview(
    is_remote: bool,
    current_model: &str,
    current_provider: &str,
    current_api_method: Option<&str>,
    routes: Vec<crate::provider::ModelRoute>,
) -> Vec<PickerEntry> {
    let mut routes = routes;
    if !is_remote {
        let config = crate::config::config();
        routes = super::super::filter_routes_by_provider_allowlist(
            routes,
            config.provider.model_picker_providers.as_deref(),
            current_model,
            current_provider,
            current_api_method,
        );
    }
    let current_index = routes.iter().position(|route| {
        route.model == current_model
            && (is_remote || current_api_method.is_none_or(|method| method == route.api_method))
    });

    let mut preview: Vec<PickerEntry> = Vec::with_capacity(MODEL_PICKER_PREVIEW_LIMIT);
    let mut seen: HashSet<String> = HashSet::new();
    if let Some(index) = current_index {
        let route = routes.remove(index);
        let entry = preview_entry_from_route(route, is_remote, current_model, current_api_method);
        seen.insert(entry.name.clone());
        preview.push(entry);
    }

    for route in routes {
        if preview.len() >= MODEL_PICKER_PREVIEW_LIMIT {
            break;
        }
        if seen.contains(&route.model) {
            continue;
        }
        let entry = preview_entry_from_route(route, is_remote, current_model, current_api_method);
        if seen.insert(entry.name.clone()) {
            preview.push(entry);
        }
    }
    preview
}

impl App {
    /// Install a bounded preview into the picker immediately, preserving any
    /// existing picker filter, preview toggle, and selection so an in-place
    /// refresh does not jump the user's cursor.
    pub(super) fn paint_model_picker_preview(
        &mut self,
        entries: Vec<PickerEntry>,
        preserve_input: bool,
    ) {
        if entries.is_empty() {
            return;
        }
        let previous_picker = self.inline_interactive_state.as_ref().and_then(|picker| {
            (picker.kind == PickerKind::Model).then(|| {
                (
                    picker.preview,
                    picker.filter.clone(),
                    picker.selected,
                    picker.column,
                )
            })
        });
        let saved_input = preserve_input.then(|| (self.input.clone(), self.cursor_pos));

        self.inline_view_state = None;
        self.inline_interactive_state = Some(InlineInteractiveState {
            kind: PickerKind::Model,
            filtered: (0..entries.len()).collect(),
            entries,
            selected: 0,
            column: 0,
            filter: String::new(),
            preview: false,
        });

        if let Some((preview, filter, selected, column)) = previous_picker
            && let Some(picker) = self.inline_interactive_state.as_mut()
        {
            picker.preview = preview;
            picker.filter = filter;
            picker.selected = selected;
            picker.column = column;
            Self::apply_inline_interactive_filter(picker);
            picker.selected = picker.selected.min(picker.filtered.len().saturating_sub(1));
            picker.column = picker.column.min(picker.max_navigable_column());
        }

        if let Some((input, cursor_pos)) = saved_input {
            self.input = input;
            self.cursor_pos = cursor_pos;
        }
    }
}
