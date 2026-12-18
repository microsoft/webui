// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Checkpoint, update, span-completion, and terminal serialization.

use super::inventory::{
    commit_checkpoint_inventory, expand_static_checkpoint_reachability,
    mark_streaming_style_resource_sent, mark_streaming_template_sent,
    replace_checkpoint_reachability,
};
use super::state::StateUpdatePlan;
use super::state_ref::{commit_range_state, plan_range_state_ref, RangeStateInput, StateRefDelta};
use super::{flush_streaming_transport, streaming_state, MarkerBuffer};
use crate::plugin::WebUiTemplatePayload;
use crate::{
    collect_hydration_key_ids_into, write_selected_state, write_webui_bootstrap, HandlerError,
    HydrationKeySelection, Result, StateSelection, WebUIHandler, WebUIProcessContext,
    WebUiBootstrap, WebUiBootstrapState,
};
use webui_protocol::CssStrategy;

pub(super) const RECORD_KIND_FINAL_CHECKPOINT: usize = 0;
pub(super) const RECORD_KIND_UPDATABLE_CHECKPOINT: usize = 1;
pub(super) const RECORD_KIND_STATE_UPDATE: usize = 2;
pub(super) const RECORD_KIND_SPAN_COMPLETION: usize = 3;
pub(super) const RECORD_KIND_TERMINAL: usize = 4;

/// The range-bearing record currently being committed.
pub(super) enum RangeRecord<'a> {
    Boundary {
        instance_id: u32,
        declaration_id: u32,
        enclosing_span_instance_id: Option<u32>,
        enclosing_span_tag: Option<&'a str>,
        updatable: bool,
        deferred: bool,
    },
    Span {
        instance_id: u32,
        pending_deferred: u32,
    },
}

impl RangeRecord<'_> {
    fn target(&self) -> u32 {
        match self {
            Self::Boundary { instance_id, .. } | Self::Span { instance_id, .. } => *instance_id,
        }
    }

    fn kind(&self) -> usize {
        match self {
            Self::Boundary {
                updatable: true, ..
            } => RECORD_KIND_UPDATABLE_CHECKPOINT,
            Self::Boundary {
                updatable: false, ..
            } => RECORD_KIND_FINAL_CHECKPOINT,
            Self::Span { .. } => RECORD_KIND_SPAN_COMPLETION,
        }
    }
}

impl WebUIHandler {
    pub(super) fn emit_streaming_range_record(
        &self,
        record: RangeRecord<'_>,
        context: &mut WebUIProcessContext,
    ) -> Result<()> {
        let first_checkpoint = context
            .streaming
            .as_ref()
            .is_some_and(|streaming| !streaming.bootstrap_sent);
        let component_index = context.component_index;
        let needs_route_walk = {
            let streaming = streaming_state(context)?;
            commit_checkpoint_inventory(streaming)?;
            !expand_static_checkpoint_reachability(streaming)?
        };
        if needs_route_walk {
            let protocol = context.protocol;
            let request_path = context.request_path;
            let route_index = context.route_index;
            let reachable = {
                let streaming = streaming_state(context)?;
                crate::route_handler::collect_reachable_components_from_roots(
                    protocol,
                    &streaming.checkpoint_walk_roots,
                    streaming.component_reachability,
                    request_path,
                    route_index,
                )
            };
            replace_checkpoint_reachability(streaming_state(context)?, component_index, &reachable);
        }

        // Names are derived from the tag indices on demand: materializing them
        // into a second buffer would allocate once per record for data that is
        // only ever streamed through twice.
        let mut checkpoint_tags = {
            let streaming = streaming_state(context)?;
            let reachability = streaming.component_reachability;
            let tags = std::mem::take(&mut streaming.checkpoint_tags);
            if tags.iter().any(|&index| reachability.name(index).is_none()) {
                return Err(missing_reachability_name_error());
            }
            tags
        };
        let mut new_template_tags = {
            let streaming = streaming_state(context)?;
            std::mem::take(&mut streaming.template_tag_scratch)
        };
        new_template_tags.clear();
        {
            let streaming = streaming_state(context)?;
            let reachability = streaming.component_reachability;
            for &index in &checkpoint_tags {
                let Some(name) = reachability.name(index) else {
                    return Err(missing_reachability_name_error());
                };
                if mark_streaming_template_sent(streaming, index)? {
                    new_template_tags.push(name);
                }
            }
        }

        let mut template_payloads = context.plugin.as_ref().and_then(|plugin| {
            plugin.collect_template_payloads_slice(context.protocol, &new_template_tags)
        });
        {
            let component_index = context.component_index;
            let progress = &mut *streaming_state(context)?.progress;
            let known_inv = &progress.client_inventory_bits;
            if !known_inv.is_empty() {
                if let Some(ref mut list) = template_payloads {
                    list.retain(|payload| {
                        component_index
                            .get(payload.tag_name)
                            .is_none_or(|&idx| !crate::route_handler::has_component(known_inv, idx))
                    });
                }
                if first_checkpoint {
                    let known_clone = known_inv.clone();
                    crate::route_handler::merge_inventory_bytes(
                        &mut progress.inventory,
                        &known_clone,
                    );
                    crate::route_handler::merge_inventory_bytes(
                        &mut progress.inventory_delta,
                        &known_clone,
                    );
                    let byte_count = progress
                        .inventory_delta
                        .iter()
                        .rposition(|byte| *byte != 0)
                        .map_or(0, |index| index + 1);
                    crate::route_handler::encode_inventory_into(
                        &progress.inventory_delta[..byte_count],
                        &mut progress.inventory_hex,
                    );
                }
            }
            if first_checkpoint && !progress.client_style_inventory_bits.is_empty() {
                for (i, &b) in progress.client_style_inventory_bits.iter().enumerate() {
                    if let Some(slot) = progress.style_resource_inventory.get_mut(i) {
                        *slot |= b;
                    }
                }
            }
        }
        let (mut state_key_ids, checkpoint_reachability) = {
            let streaming = streaming_state(context)?;
            (
                std::mem::take(&mut streaming.state_key_ids),
                streaming.component_reachability,
            )
        };
        if let RangeRecord::Boundary {
            deferred: true,
            enclosing_span_tag: Some(tag),
            ..
        } = record
        {
            if let Some(owner_id) = component_index.get(tag).copied() {
                if !checkpoint_tags.contains(&owner_id) {
                    checkpoint_tags.push(owner_id);
                }
            }
        }
        let requires_full_state = collect_hydration_key_ids_into(
            context.protocol,
            checkpoint_reachability,
            checkpoint_tags.iter().copied(),
            &mut state_key_ids,
        );
        let mut hydration_reads = if requires_full_state {
            None
        } else {
            crate::hydration_reads::select(
                context.protocol,
                checkpoint_tags
                    .iter()
                    .filter_map(|&id| checkpoint_reachability.name(id)),
                crate::KeyView::Ids(HydrationKeySelection {
                    ids: &state_key_ids,
                    index: checkpoint_reachability,
                }),
                false,
            )?
        };
        let has_narrow_state = hydration_reads.is_some();
        let (record_sequence, mut range_state) = {
            let streaming = streaming_state(context)?;
            (
                streaming.next_record_sequence,
                std::mem::take(&mut streaming.range_state),
            )
        };
        let range_input = RangeStateInput {
            protocol: context.protocol,
            reachability: checkpoint_reachability,
            state: context.state,
            checkpoint_tags: &checkpoint_tags,
            state_key_ids: &state_key_ids,
            requires_full_state,
        };
        let state_ref = plan_range_state_ref(&mut range_state, &range_input, &mut hydration_reads);
        let chain_dirty = std::mem::take(&mut streaming_state(context)?.route_chain_dirty);
        let chain = if first_checkpoint || chain_dirty {
            let has_entry_ifs = context.lazy_index.is_some_and(|index| {
                context
                    .render_fragments
                    .index(context.entry_id)
                    .is_some_and(|slot| index.entry_has_entry_ifs(slot))
            });
            if has_entry_ifs {
                // Recompute checkpoint route chain strictly from actually
                // executed entry `<if>` gates, never from head-time prediction.
                context.active_ifs = None;
                context.route_chain = None;
            }
            crate::WebUIHandler::ensure_request_route_chain(context);
            match context.route_chain.as_deref() {
                Some(chain) => chain
                    .iter()
                    .map(crate::route_handler::RouteChainEntry::to_json)
                    .collect::<Vec<_>>(),
                None => Vec::new(),
            }
        } else {
            Vec::new()
        };
        let (mut css_hrefs, mut style_specs) = {
            let streaming = streaming_state(context)?;
            (
                std::mem::take(&mut streaming.css_href_scratch),
                std::mem::take(&mut streaming.style_spec_scratch),
            )
        };
        css_hrefs.clear();
        style_specs.clear();
        let mut deferred_css_modules = Vec::new();
        let has_link_strategy = crate::route_handler::css_strategy_mask_has(
            context.css_strategy_mask,
            CssStrategy::Link,
        );
        let has_module_strategy = crate::route_handler::css_strategy_mask_has(
            context.css_strategy_mask,
            CssStrategy::Module,
        );
        if has_link_strategy || has_module_strategy {
            for &name in &new_template_tags {
                let Some(component) = context.protocol.components.get(name) else {
                    continue;
                };
                match context.protocol.component_data_css_strategy(component) {
                    CssStrategy::Style => {}
                    CssStrategy::Link => {
                        let href = component.css_href.as_str();
                        if !href.is_empty() {
                            css_hrefs.push(href);
                        }
                    }
                    CssStrategy::Module => {
                        if !component.css.is_empty() {
                            style_specs.push(name);
                            // Rendered components already emitted their own import maps.
                            if !context.rendered_components.contains(name) {
                                deferred_css_modules.push((name, component.css.as_str()));
                            }
                        }
                    }
                }
            }
        }

        let empty_payloads: [WebUiTemplatePayload<'_>; 0] = [];
        let payloads = template_payloads.as_deref().unwrap_or(&empty_payloads);
        let entry_style_root = first_checkpoint.then_some(context.entry_id);
        let (shell_if_owned, checkpoint_if_owned) = {
            let streaming = streaming_state(context)?;
            (
                if first_checkpoint {
                    std::mem::take(&mut streaming.shell_entry_if_styles)
                } else {
                    Vec::new()
                },
                std::mem::take(&mut streaming.checkpoint_entry_if_styles),
            )
        };
        let mut merged_entry_ifs: Vec<&str> = Vec::new();
        for name in shell_if_owned.iter().chain(checkpoint_if_owned.iter()) {
            if let Some((key, _)) = context.protocol.fragments.get_key_value(name.as_str()) {
                let key_str = key.as_str();
                if !merged_entry_ifs.contains(&key_str) {
                    merged_entry_ifs.push(key_str);
                }
            }
        }
        let extra_roots_for_later: &[&str] = if !first_checkpoint
            && (!context.protocol.style_chunks.is_empty() || context.has_style_only_inlined)
        {
            &merged_entry_ifs
        } else {
            &[]
        };
        let style_roots = entry_style_root
            .into_iter()
            .chain(extra_roots_for_later.iter().copied())
            .chain(new_template_tags.iter().copied());
        let entry_style_plan = context.lazy_index.and_then(|index| {
            context
                .render_fragments
                .index(context.entry_id)
                .and_then(|slot| index.entry_style_plan(slot))
        });
        let entry_if_merge = (first_checkpoint && !merged_entry_ifs.is_empty())
            .then_some(entry_style_plan)
            .flatten()
            .map(|plan| crate::route_handler::EntryStyleMerge {
                entry_id: context.entry_id,
                plan,
                active_ifs: merged_entry_ifs.as_slice(),
            });
        let mut component_styles = {
            let style_inventory = context.streaming.as_ref().map_or(&[][..], |streaming| {
                streaming.style_resource_inventory.as_slice()
            });
            crate::route_handler::collect_borrowed_component_style_delta_merged(
                context.protocol,
                style_roots,
                entry_if_merge,
                style_inventory,
                crate::route_handler::StyleDeltaIndexes {
                    style_resource_index: context.style_resource_index,
                    chunk_index: &context.style_chunk_index,
                },
            )?
        };
        {
            let style_resource_index = context.style_resource_index;
            let sources = &mut streaming_state(context)?.inline_style_sources;
            if !sources.is_empty() {
                component_styles.refer_to_inline_sources(sources, style_resource_index);
                sources.clear();
            }
        }
        if context.has_style_only_inlined && (has_link_strategy || has_module_strategy) {
            crate::collect_style_only_inlined_assets(
                context.protocol,
                &context.rendered_components,
                &component_styles,
                (&mut css_hrefs, &mut style_specs, &mut deferred_css_modules),
            );
        }
        for resource in component_styles.resource_names() {
            let Some(&index) = context.style_resource_index.get(resource) else {
                continue;
            };
            mark_streaming_style_resource_sent(streaming_state(context)?, index)?;
        }
        write_record_open(context, record.kind(), record.target())?;
        let (declaration_id, enclosing_span_instance_id, pending_deferred) = match record {
            RangeRecord::Boundary {
                declaration_id,
                enclosing_span_instance_id,
                ..
            } => (Some(declaration_id), enclosing_span_instance_id, None),
            RangeRecord::Span {
                pending_deferred, ..
            } => (
                None,
                None,
                (pending_deferred > 0).then_some(pending_deferred),
            ),
        };
        if context.protocol.build_id.is_empty() {
            streaming_state(context)?.style_inventory_hex.clear();
        } else {
            let style_resource_index = context.style_resource_index;
            let progress = &mut *streaming_state(context)?.progress;
            crate::route_handler::borrowed_style_inventory_into(
                &component_styles,
                style_resource_index,
                &mut progress.style_inventory_bits,
                &mut progress.style_inventory_hex,
            )?;
            if first_checkpoint && !progress.client_style_inventory_bits.is_empty() {
                crate::route_handler::merge_inventory_bytes(
                    &mut progress.style_inventory_bits,
                    &progress.client_style_inventory_bits,
                );
                crate::route_handler::encode_inventory_into(
                    &progress.style_inventory_bits,
                    &mut progress.style_inventory_hex,
                );
            }
        }
        let (inventory, style_inventory) = context.streaming.as_ref().map_or(("", ""), |s| {
            (s.inventory_hex.as_str(), s.style_inventory_hex.as_str())
        });
        let bootstrap_state = match state_ref {
            Some(planned) => {
                let (delta, reads) = match planned.delta {
                    StateRefDelta::Empty => (None, None),
                    StateRefDelta::KeyIds => (
                        Some(StateSelection::KeyIds(HydrationKeySelection {
                            ids: &range_state.delta_key_ids,
                            index: checkpoint_reachability,
                        })),
                        None,
                    ),
                    StateRefDelta::ChangedKeyNames => (
                        Some(StateSelection::KeyBoxed(range_state.changed_keys.keys())),
                        None,
                    ),
                    StateRefDelta::FullExceptRetained => (
                        Some(StateSelection::FullExceptKeyIds(HydrationKeySelection {
                            ids: &range_state.retained_key_ids,
                            index: checkpoint_reachability,
                        })),
                        None,
                    ),
                    StateRefDelta::KeyIdsAndReads => (
                        Some(StateSelection::KeyIds(HydrationKeySelection {
                            ids: &range_state.delta_key_ids,
                            index: checkpoint_reachability,
                        })),
                        hydration_reads,
                    ),
                };
                WebUiBootstrapState::Reference {
                    record_sequence: planned.record_sequence,
                    value: context.state,
                    delta,
                    reads,
                }
            }
            None => WebUiBootstrapState::Complete {
                value: context.state,
                reads: hydration_reads,
                selection: if requires_full_state {
                    StateSelection::Full
                } else {
                    StateSelection::KeyIds(HydrationKeySelection {
                        ids: &state_key_ids,
                        index: checkpoint_reachability,
                    })
                },
            },
        };
        let virtual_seeds = context.virtual_ssr.take_seeds();
        write_webui_bootstrap(
            context.writer,
            &mut context.json_scratch,
            WebUiBootstrap {
                build_id: &context.protocol.build_id,
                document_link_root: (first_checkpoint
                    && context.route_index.has_routes()
                    && has_link_strategy)
                    .then_some(context.entry_id),
                style_inventory,
                // Response-wide, like the route chain: the first record
                // carries it to the browser before any range activates.
                asset_base: first_checkpoint
                    .then(|| context.state_inject.effective_asset_base(context.protocol))
                    .flatten(),
                declaration_id,
                enclosing_span_instance_id,
                pending_deferred,
                state: bootstrap_state,
                chain: &chain,
                inventory,
                nonce: context.nonce,
                css_hrefs: &css_hrefs,
                style_specs: &style_specs,
                component_styles: &component_styles,
                templates: payloads,
                virtual_seeds: &virtual_seeds,
            },
        )?;
        context.writer.write("]</script>")?;

        // The range's end comment must be the JSON script's previous sibling.
        // Batch deferred imports after the record within the sentinel's lookback.
        if let Some(importmap) =
            crate::css_module::build_importmap_tag_batch(&deferred_css_modules, context.nonce)
        {
            context.writer.write(&importmap)?;
        }
        if template_payloads.is_none() {
            if let Some(plugin) = context.plugin.as_ref() {
                let mut writer = crate::template_assets::TemplateAssetWriter {
                    base: context.state_inject.effective_asset_base(context.protocol),
                    writer: context.writer,
                };
                plugin.emit_templates_slice(
                    context.protocol,
                    &new_template_tags,
                    context.nonce,
                    &mut writer,
                )?;
            }
        }
        if let Some(plugin) = context.plugin.as_ref() {
            plugin.emit_bootstrap_extension_payloads(payloads, context.nonce, context.writer)?;
        }
        context.writer.write("<webui-hydrate></webui-hydrate>")?;
        if matches!(record, RangeRecord::Boundary { deferred: true, .. }) {
            // Trailing newline creates `tpl.nextSibling` immediately after
            // `</template>` so non-DPU browsers detect closure in O(1) on open streams.
            context.writer.write("</template>\n")?;
        }
        flush_streaming_transport(context)?;
        let target = usize::try_from(record.target())
            .map_err(|_| invalid_record_target_error(record.target()))?;
        if let RangeRecord::Boundary {
            updatable: true, ..
        } = record
        {
            let protocol = context.protocol;
            let streaming = streaming_state(context)?;
            if streaming.update_plans.len() <= target {
                streaming.update_plans.resize_with(target + 1, || None);
            }

            // Reuse the slot's existing key buffer so a boundary that commits
            // updatable more than once in a response does not re-allocate.
            let mut plan = streaming.update_plans[target]
                .take()
                .unwrap_or(StateUpdatePlan {
                    requires_full_state,
                    key_ids: Vec::new(),
                    read_resources: Vec::new(),
                });
            plan.requires_full_state = requires_full_state;
            plan.key_ids.clear();
            plan.read_resources.clear();
            if !requires_full_state {
                plan.key_ids.extend_from_slice(&state_key_ids);
                plan.requires_full_state = crate::extend_streaming_update_keys(
                    protocol,
                    checkpoint_reachability,
                    &checkpoint_tags,
                    &mut plan.key_ids,
                );
                if plan.requires_full_state {
                    plan.key_ids.clear();
                }
            }
            if !plan.requires_full_state
                && ((has_narrow_state && plan.key_ids.len() == state_key_ids.len())
                    || crate::hydration_reads::has_narrow_roots(
                        protocol,
                        checkpoint_tags
                            .iter()
                            .filter_map(|&id| checkpoint_reachability.name(id)),
                        crate::KeyView::Ids(HydrationKeySelection {
                            ids: &plan.key_ids,
                            index: checkpoint_reachability,
                        }),
                    ))
            {
                plan.read_resources.extend_from_slice(&checkpoint_tags);
            }
            streaming.update_plans[target] = Some(plan);
        }
        commit_range_state(
            &mut range_state,
            record_sequence,
            &range_input,
            state_ref,
            has_narrow_state,
        );
        streaming_state(context)?.range_state = range_state;
        finish_capture(
            context,
            CapturedBuffers {
                checkpoint_tags,
                template_tags: new_template_tags,
                state_key_ids,
                css_hrefs,
                style_specs,
            },
        );
        streaming_state(context)?.bootstrap_sent = true;
        Ok(())
    }

    pub(super) fn emit_streaming_terminal(
        &self,
        record_sequence: usize,
        context: &mut WebUIProcessContext,
    ) -> Result<()> {
        write_record_open_with_seq(context, record_sequence, RECORD_KIND_TERMINAL, 0)?;
        context
            .writer
            .write("{}]</script><webui-hydrate></webui-hydrate>")
    }

    pub(super) fn emit_streaming_state_update(
        &self,
        record_sequence: usize,
        boundary_id: usize,
        context: &mut WebUIProcessContext,
    ) -> Result<()> {
        if context.state.as_object().is_none() {
            return Err(super::error::state_update_type_error());
        }
        // The plan is moved out for the duration of the write so the record can
        // borrow the writer mutably, then handed straight back: an update never
        // rebuilds or reallocates the projection it committed with.
        let Some(plan) = context
            .streaming
            .as_mut()
            .and_then(|streaming| streaming.update_plans.get_mut(boundary_id))
            .and_then(Option::take)
        else {
            return Err(super::error::boundary_not_updatable_error(boundary_id));
        };

        write_record_open_with_seq(
            context,
            record_sequence,
            RECORD_KIND_STATE_UPDATE,
            boundary_id,
        )?;
        let result = (|| match context.streaming.as_ref() {
            Some(streaming) if !plan.requires_full_state => {
                let index = streaming.component_reachability;
                let keys = HydrationKeySelection {
                    ids: &plan.key_ids,
                    index,
                };
                let reads = if plan.read_resources.is_empty() {
                    None
                } else {
                    crate::hydration_reads::select(
                        context.protocol,
                        plan.read_resources.iter().filter_map(|&id| index.name(id)),
                        crate::KeyView::Ids(keys),
                        true,
                    )?
                };
                if let Some(reads) = reads {
                    reads.write(
                        context.writer,
                        &mut context.json_scratch,
                        context.state,
                        crate::KeyView::Ids(keys),
                    )
                } else {
                    write_selected_state(
                        context.writer,
                        &mut context.json_scratch,
                        context.state,
                        &StateSelection::KeyIds(keys),
                    )
                }
            }
            _ => write_selected_state(
                context.writer,
                &mut context.json_scratch,
                context.state,
                &StateSelection::Full,
            ),
        })();
        // Restore the plan before propagating a write failure so a poisoned
        // response still owns its buffers instead of leaking their capacity.
        if let Some(slot) = context
            .streaming
            .as_mut()
            .and_then(|streaming| streaming.update_plans.get_mut(boundary_id))
        {
            *slot = Some(plan);
        }
        result?;
        context
            .writer
            .write("]</script><webui-hydrate></webui-hydrate>")?;
        flush_streaming_transport(context)
    }
}

fn write_record_open(
    context: &mut WebUIProcessContext<'_, '_, '_>,
    kind: usize,
    target: u32,
) -> Result<()> {
    let record_sequence = streaming_state(context)?.next_record_sequence;
    let target = usize::try_from(target).map_err(|_| invalid_record_target_error(target))?;
    write_record_open_with_seq(context, record_sequence, kind, target)
}

fn write_record_open_with_seq(
    context: &mut WebUIProcessContext<'_, '_, '_>,
    record_sequence: usize,
    kind: usize,
    target: usize,
) -> Result<()> {
    const OPEN: &str = "<script type=\"application/json\" data-webui-boundary";
    let mut buffer = MarkerBuffer::new();
    let inline_ok = (|| -> Result<()> {
        buffer.push_str(OPEN)?;
        if let Some(nonce) = context.nonce {
            buffer.push_str(" nonce=\"")?;
            let escaped = crate::html_encode::encode_safe(nonce);
            buffer.push_str(&escaped)?;
            buffer.push_str("\"")?;
        }
        buffer.push_str(">[")?;
        buffer.push_usize(record_sequence)?;
        buffer.push_str(",")?;
        buffer.push_usize(kind)?;
        buffer.push_str(",")?;
        buffer.push_usize(target)?;
        buffer.push_str(",")
    })();
    if inline_ok.is_ok() {
        return buffer.flush_to(context.writer);
    }
    // Fallback for unusually long nonces exceeding the 160-byte stack buffer.
    context.writer.write(OPEN)?;
    if let Some(nonce) = context.nonce {
        context.writer.write(" nonce=\"")?;
        context
            .writer
            .write(&crate::html_encode::encode_safe(nonce))?;
        context.writer.write("\"")?;
    }
    let mut tail = MarkerBuffer::new();
    tail.push_str(">[")?;
    tail.push_usize(record_sequence)?;
    tail.push_str(",")?;
    tail.push_usize(kind)?;
    tail.push_str(",")?;
    tail.push_usize(target)?;
    tail.push_str(",")?;
    tail.flush_to(context.writer)
}

/// Scratch buffers borrowed for one record and returned for reuse.
struct CapturedBuffers<'a> {
    checkpoint_tags: Vec<u32>,
    template_tags: Vec<&'a str>,
    state_key_ids: Vec<u32>,
    css_hrefs: Vec<&'a str>,
    style_specs: Vec<&'a str>,
}

fn finish_capture<'a>(
    context: &mut WebUIProcessContext<'a, '_, '_>,
    mut buffers: CapturedBuffers<'a>,
) {
    let Some(streaming) = context.streaming.as_mut() else {
        return;
    };
    buffers.checkpoint_tags.clear();
    streaming.checkpoint_tags = buffers.checkpoint_tags;
    streaming.checkpoint_walk_roots.clear();
    buffers.template_tags.clear();
    streaming.template_tag_scratch = buffers.template_tags;
    buffers.state_key_ids.clear();
    streaming.state_key_ids = buffers.state_key_ids;
    buffers.css_hrefs.clear();
    streaming.css_href_scratch = buffers.css_hrefs;
    buffers.style_specs.clear();
    streaming.style_spec_scratch = buffers.style_specs;
    streaming.checkpoint_seen.fill(0);
    streaming.checkpoint_needs_expansion = false;
}

#[cold]
#[inline(never)]
fn missing_reachability_name_error() -> HandlerError {
    HandlerError::Invariant("component reachability name is missing".to_string())
}

#[cold]
#[inline(never)]
fn invalid_record_target_error(target: u32) -> HandlerError {
    HandlerError::Invariant(format!(
        "streaming record target {target} does not fit usize"
    ))
}
