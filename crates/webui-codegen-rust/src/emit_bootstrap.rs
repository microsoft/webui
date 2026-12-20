// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Code generation for structural document boundaries (`head_end`, `body_start`,
//! `body_end`, `shadow_styles`), `#webui-data` bootstrap blocks, and `render_partial`.

use std::fmt::Write as _;

use webui_protocol::{CssStrategy, InitialStateStrategy, WebUIProtocol};

use crate::analyze::{rust_str_lit, AnalyzedProtocol, StaticEntryBootstrap};
use crate::CodegenPlugin;

/// Shared context passed to bootstrap boundary emitters.
#[derive(Clone, Copy)]
pub(crate) struct BootstrapCtx<'a> {
    pub(crate) protocol: &'a WebUIProtocol,
    pub(crate) analyzed: &'a AnalyzedProtocol,
    pub(crate) plugin: CodegenPlugin,
}

/// Options for emitting dynamic closure style units.
#[derive(Clone, Copy)]
pub(crate) struct ClosureEmitOpts {
    pub(crate) dedup_doc_tree: bool,
    pub(crate) lazy_attr: bool,
}

/// Emit code for a `}}}webui:shadow_styles:<root>` structural signal, coalescing
/// `prefix_lit` (pending HTML before the signal) and `suffix_lit` (immediately
/// following raw HTML) into a single `out.write(...)` on the fast path.
pub(crate) fn emit_shadow_styles_hook(
    out: &mut String,
    indent: &str,
    root: &str,
    bctx: BootstrapCtx<'_>,
    surrounding: (&str, &str),
) {
    let (prefix_lit, suffix_lit) = surrounding;
    let analyzed = bctx.analyzed;
    let plugin = bctx.plugin;
    let Some(closure) = analyzed.style_closures.get(root) else {
        if !prefix_lit.is_empty() || !suffix_lit.is_empty() {
            let mut combined = String::with_capacity(prefix_lit.len() + suffix_lit.len());
            combined.push_str(prefix_lit);
            combined.push_str(suffix_lit);
            let _ = writeln!(out, "{indent}out.write({})?;", rust_str_lit(&combined));
        }
        return;
    };
    if closure.unit_indices.is_empty() {
        if !prefix_lit.is_empty() || !suffix_lit.is_empty() {
            let mut combined = String::with_capacity(prefix_lit.len() + suffix_lit.len());
            combined.push_str(prefix_lit);
            combined.push_str(suffix_lit);
            let _ = writeln!(out, "{indent}out.write({})?;", rust_str_lit(&combined));
        }
        if analyzed.has_routes || analyzed.has_lazy {
            let _ = writeln!(out, "{indent}if let Some(__sr) = ctx.shadow_roots.last_mut() {{ __sr.static_emitted = true; }}");
        }
        return;
    }

    let root_lit = rust_str_lit(root);

    // Record buffered inline style sources for CssStrategy::Style when plugin == WebUI,
    // folding all eligible bits within the same `u64` word into one `|=` write.
    if analyzed.uses_style && plugin == CodegenPlugin::WebUI {
        let mut word_masks: Vec<(usize, u64)> = Vec::new();
        for &u in &closure.unit_indices {
            if let Some(res) = analyzed.style_resources.get(u) {
                if res.inline_source_eligible {
                    let word = (res.style_bit / 64) as usize;
                    let mask = 1u64 << (res.style_bit % 64);
                    if let Some((_, existing)) = word_masks.iter_mut().find(|(w, _)| *w == word) {
                        *existing |= mask;
                    } else {
                        word_masks.push((word, mask));
                    }
                }
            }
        }
        if !word_masks.is_empty() {
            let _ = writeln!(out, "{indent}if ctx.buffered_style_source_scope {{");
            for (word, mask) in word_masks {
                let _ = writeln!(
                    out,
                    "{indent}    ctx.inline_style_bits[{word}] |= {mask:#x}u64;"
                );
            }
            let _ = writeln!(out, "{indent}}}");
        }
    }

    // Fast path: when no nonce (for Style/Module) and no request assetBase override (for Link),
    // emit prefix + pre-baked static styles + suffix in ONE contiguous slice write!
    let mut fast_html =
        String::with_capacity(prefix_lit.len() + closure.static_html.len() + suffix_lit.len());
    fast_html.push_str(prefix_lit);
    fast_html.push_str(&closure.static_html);
    fast_html.push_str(suffix_lit);
    let fast_lit = rust_str_lit(&fast_html);

    let opts = ClosureEmitOpts {
        dedup_doc_tree: false,
        lazy_attr: false,
    };
    let fast_cond = closure_static_fast_cond(&closure.unit_indices, analyzed);
    let _ = writeln!(out, "{indent}if {fast_cond} {{");
    let _ = writeln!(out, "{indent}    out.write({fast_lit})?;");
    let _ = writeln!(out, "{indent}}} else {{");
    if !prefix_lit.is_empty() {
        let _ = writeln!(out, "{indent}    out.write({})?;", rust_str_lit(prefix_lit));
    }
    emit_closure_units_dynamic(
        out,
        &format!("{indent}    "),
        &closure.unit_indices,
        analyzed,
        opts,
    );
    if !suffix_lit.is_empty() {
        let _ = writeln!(out, "{indent}    out.write({})?;", rust_str_lit(suffix_lit));
    }
    let _ = writeln!(out, "{indent}}}");

    if analyzed.has_routes || analyzed.has_lazy {
        let _ = writeln!(
            out,
            "{indent}if let Some(__sr) = ctx.shadow_roots.last_mut() {{ let _ = {root_lit}; __sr.static_emitted = true; }}"
        );
    }
}

fn closure_static_fast_cond(units: &[usize], analyzed: &AnalyzedProtocol) -> &'static str {
    let mut has_link = false;
    let mut has_non_link = false;
    for &u in units {
        if let Some(res) = analyzed.style_resources.get(u) {
            if res.css_strategy == CssStrategy::Link {
                has_link = true;
            } else {
                has_non_link = true;
            }
        }
    }
    match (has_link, has_non_link) {
        (true, true) => "ctx.state_inject.asset_base.is_none() && ctx.nonce.is_none()",
        (true, false) => "ctx.state_inject.asset_base.is_none()",
        (false, _) => "ctx.nonce.is_none()",
    }
}

/// Emit dynamic style tags for a list of style resource indices.
pub(crate) fn emit_closure_units_dynamic(
    out: &mut String,
    indent: &str,
    units: &[usize],
    analyzed: &AnalyzedProtocol,
    opts: ClosureEmitOpts,
) {
    let dedup_doc_tree = opts.dedup_doc_tree;
    let lazy_attr = opts.lazy_attr;
    for &idx in units {
        let Some(res) = analyzed.style_resources.get(idx) else {
            continue;
        };
        let word = (res.style_bit / 64) as usize;
        let mask = 1u64 << (res.style_bit % 64);
        let inner_indent = if dedup_doc_tree {
            let _ = writeln!(
                out,
                "{indent}if (ctx.doc_style_bits[{word}] & {mask:#x}u64) == 0 {{"
            );
            let _ = writeln!(
                out,
                "{indent}    ctx.doc_style_bits[{word}] |= {mask:#x}u64;"
            );
            format!("{indent}    ")
        } else {
            indent.to_owned()
        };

        let name_lit = rust_str_lit(&res.name);
        let res_lit = rust_str_lit(&res.resource);
        match res.css_strategy {
            CssStrategy::Link => {
                let _ = writeln!(
                    out,
                    "{inner_indent}aot::write_component_style_link(out, ctx.effective_asset_base(), {res_lit}, {name_lit}, {lazy_attr})?;"
                );
            }
            CssStrategy::Style | CssStrategy::Module => {
                let escaped_name = webui_handler::encode_safe(&res.name);
                let strat_str = if res.css_strategy == CssStrategy::Module {
                    "module"
                } else {
                    "style"
                };
                let lazy_suffix = if lazy_attr {
                    "\" data-webui-lazy-style=\""
                } else {
                    ""
                };
                let tail_attrs = format!(
                    " data-webui-resource=\"{escaped_name}\" data-webui-strategy=\"{strat_str}{lazy_suffix}\">"
                );
                let _ = writeln!(out, "{inner_indent}out.write(\"<style\")?;");
                let _ = writeln!(
                    out,
                    "{inner_indent}if let Some(__n) = ctx.nonce {{ out.write(\" nonce=\\\"\")?; out.write_escaped(__n)?; out.write(\"\\\"\")?; }}"
                );
                let _ = writeln!(
                    out,
                    "{inner_indent}out.write({})?;",
                    rust_str_lit(&tail_attrs)
                );
                if res.needs_style_escape {
                    let _ = writeln!(out, "{inner_indent}aot::write_style_text(out, {res_lit})?;");
                } else {
                    let _ = writeln!(out, "{inner_indent}out.write({res_lit})?;");
                }
                let _ = writeln!(out, "{inner_indent}out.write(\"</style>\")?;");
            }
        }

        if dedup_doc_tree {
            let _ = writeln!(out, "{indent}}}");
        }
    }
}

/// Emit the `head_end` structural boundary for `entry_id`.
pub(crate) fn emit_head_end_hook(
    out: &mut String,
    indent: &str,
    entry_id: &str,
    bctx: BootstrapCtx<'_>,
) {
    let BootstrapCtx {
        protocol,
        analyzed,
        plugin,
    } = bctx;
    let _ = writeln!(out, "{indent}if !ctx.head_end_emitted {{");
    let _ = writeln!(out, "{indent}    ctx.head_end_emitted = true;");
    let inner = format!("{indent}    ");

    // 1. CSP nonce meta.
    let _ = writeln!(
        out,
        "{inner}if let Some(__n) = ctx.nonce {{ out.write(\"<meta name=\\\"webui-nonce\\\" content=\\\"\")?; out.write_escaped(__n)?; out.write(\"\\\">\")?; }}"
    );

    // 2. Effective asset base meta.
    let _ = writeln!(
        out,
        "{inner}if let Some(__base) = ctx.effective_asset_base() {{ out.write(\"<meta name=\\\"webui-asset-base\\\" content=\\\"\")?; out.write_escaped(__base)?; out.write(\"\\\">\")?; }}"
    );

    // 3. Build-generated render-policy CSS.
    if !protocol.component_render_css.is_empty() {
        let css_lit = rust_str_lit(&protocol.component_render_css);
        let _ = writeln!(
            out,
            "{inner}out.write(\"<style data-webui-render-policy\")?;"
        );
        let _ = writeln!(
            out,
            "{inner}if let Some(__n) = ctx.nonce {{ out.write(\" nonce=\\\"\")?; out.write_escaped(__n)?; out.write(\"\\\"\")?; }}"
        );
        let _ = writeln!(out, "{inner}out.write(\">\")?;");
        let _ = writeln!(out, "{inner}out.write({css_lit})?;");
        let _ = writeln!(out, "{inner}out.write(\"</style>\")?;");
    }

    // 4. Document static style closure + active route styles + Shadow Link preloads.
    if analyzed.has_style_closures {
        emit_document_static_closure(out, &inner, entry_id, analyzed, plugin);
        if analyzed.has_routes || analyzed.has_lazy {
            let entry_lit = rust_str_lit(entry_id);
            let _ = writeln!(
                out,
                "{inner}emit_active_route_and_shadow_styles(out, ctx, {entry_lit}, true)?;"
            );
        } else if analyzed.uses_link {
            if let Some(sb) = analyzed.static_entry_bootstraps.get(entry_id) {
                emit_static_shadow_preloads(
                    out,
                    &inner,
                    &sb.reachable_shadow_preload_units,
                    analyzed,
                    None,
                );
            } else {
                // Static preloads for plugin == None when Link strategy has Shadow components.
                let reachable =
                    webui_handler::aot_runtime::codegen::collect_static_reachable_components(
                        protocol, entry_id,
                    );
                let mut units = Vec::new();
                let mut seen = std::collections::HashSet::new();
                for comp in &reachable {
                    if protocol.component_uses_shadow_dom(comp) {
                        if let Some(closure) = analyzed.style_closures.get(comp) {
                            for &u in &closure.unit_indices {
                                if analyzed
                                    .style_resources
                                    .get(u)
                                    .is_some_and(|r| r.css_strategy == CssStrategy::Link)
                                    && seen.insert(u)
                                {
                                    units.push(u);
                                }
                            }
                        }
                    }
                }
                emit_static_shadow_preloads(out, &inner, &units, analyzed, None);
            }
        }
    }

    // 5. Compiler-resolved modulepreload hints (never asset-base prefixed).
    if !protocol.module_preloads.is_empty() {
        for href in &protocol.module_preloads {
            let prefix = format!("<link rel=\"modulepreload\" href=\"{href}\"");
            let _ = writeln!(out, "{inner}out.write({})?;", rust_str_lit(&prefix));
            let _ = writeln!(
                out,
                "{inner}if let Some(__n) = ctx.nonce {{ out.write(\" nonce=\\\"\")?; out.write_escaped(__n)?; out.write(\"\\\"\")?; }}"
            );
            let _ = writeln!(out, "{inner}out.write(\">\")?;");
        }
    }

    // 6. Component asset styles & manifest.
    if !analyzed.component_asset_links.is_empty() || !analyzed.component_asset_manifest.is_empty() {
        let _ = writeln!(out, "{inner}emit_component_asset_styles(out, ctx)?;");
    }

    // 7. Opt-in MPA navigation preset.
    let (mpa_allow, mpa_exclude) = analyzed
        .mpa_patterns
        .get(entry_id)
        .map(|(a, e)| (a.as_slice(), e.as_slice()))
        .unwrap_or((&[], &[]));
    let allow_lits: Vec<String> = mpa_allow.iter().map(|s| rust_str_lit(s)).collect();
    let exclude_lits: Vec<String> = mpa_exclude.iter().map(|s| rust_str_lit(s)).collect();
    let _ = writeln!(
        out,
        "{inner}if let Some(__mpa) = ctx.mpa_navigation {{ aot::write_mpa_head_tags(out, &[{}], &[{}], __mpa, ctx.nonce)?; }}",
        allow_lits.join(", "),
        exclude_lits.join(", ")
    );

    // 8. Per-render RenderOptions::head_inject and $webui.headEnd.
    let _ = writeln!(
        out,
        "{inner}if let Some(__h) = ctx.head_inject {{ out.write(__h)?; }}"
    );
    let _ = writeln!(
        out,
        "{inner}if let Some(__h) = ctx.state_inject.head_end {{ out.write(__h)?; }}"
    );

    let _ = writeln!(out, "{indent}}}");
}

/// Emit the static document style closure for `entry_id`.
pub(crate) fn emit_document_static_closure(
    out: &mut String,
    indent: &str,
    entry_id: &str,
    analyzed: &AnalyzedProtocol,
    plugin: CodegenPlugin,
) {
    let Some(closure) = analyzed.style_closures.get(entry_id) else {
        if analyzed.has_style_closures {
            let msg = format!("component style closure metadata is missing root `{entry_id}`");
            let _ = writeln!(
                out,
                "{indent}return Err(aot::invariant_error({}).into());",
                rust_str_lit(&msg)
            );
        }
        return;
    };
    if closure.unit_indices.is_empty() {
        return;
    }

    // Record inline sources for CssStrategy::Style when plugin == WebUI.
    if analyzed.uses_style && plugin == CodegenPlugin::WebUI {
        for &u in &closure.unit_indices {
            if let Some(res) = analyzed.style_resources.get(u) {
                if res.inline_source_eligible {
                    let word = (res.style_bit / 64) as usize;
                    let mask = 1u64 << (res.style_bit % 64);
                    let _ = writeln!(
                        out,
                        "{indent}ctx.inline_style_bits[{word}] |= {mask:#x}u64;"
                    );
                }
            }
        }
    }

    let need_doc_bits = analyzed.has_routes || analyzed.has_lazy || analyzed.uses_link;
    if need_doc_bits {
        for &u in &closure.unit_indices {
            if let Some(res) = analyzed.style_resources.get(u) {
                let word = (res.style_bit / 64) as usize;
                let mask = 1u64 << (res.style_bit % 64);
                let _ = writeln!(out, "{indent}ctx.doc_style_bits[{word}] |= {mask:#x}u64;");
            }
        }
    }

    let static_lit = rust_str_lit(&closure.static_html);
    let opts = ClosureEmitOpts {
        dedup_doc_tree: false,
        lazy_attr: false,
    };
    let fast_cond = closure_static_fast_cond(&closure.unit_indices, analyzed);
    let _ = writeln!(out, "{indent}if {fast_cond} {{");
    let _ = writeln!(out, "{indent}    out.write({static_lit})?;");
    let _ = writeln!(out, "{indent}}} else {{");
    emit_closure_units_dynamic(
        out,
        &format!("{indent}    "),
        &closure.unit_indices,
        analyzed,
        opts,
    );
    let _ = writeln!(out, "{indent}}}");
}

fn emit_static_shadow_preloads(
    out: &mut String,
    indent: &str,
    units: &[usize],
    analyzed: &AnalyzedProtocol,
    preloaded_ident: Option<&str>,
) {
    for &u in units {
        let Some(res) = analyzed.style_resources.get(u) else {
            continue;
        };
        let word = (res.style_bit / 64) as usize;
        let mask = 1u64 << (res.style_bit % 64);
        let res_lit = rust_str_lit(&res.resource);
        if let Some(preloaded) = preloaded_ident {
            let _ = writeln!(
                out,
                "{indent}if (ctx.doc_style_bits[{word}] & {mask:#x}u64) == 0 && !{preloaded}.contains(&{}u32) {{",
                res.style_bit
            );
        } else {
            let _ = writeln!(
                out,
                "{indent}if (ctx.doc_style_bits[{word}] & {mask:#x}u64) == 0 {{"
            );
        }
        let _ = writeln!(
            out,
            "{indent}    out.write(\"<link rel=\\\"preload\\\" as=\\\"style\\\" href=\\\"\")?;"
        );
        let _ = writeln!(
            out,
            "{indent}    aot::write_asset_href(out, ctx.effective_asset_base(), {res_lit})?;"
        );
        let _ = writeln!(out, "{indent}    out.write(\"\\\">\")?;");
        let _ = writeln!(out, "{indent}}}");
    }
}

/// Emit the `body_start` structural boundary.
pub(crate) fn emit_body_start_hook(out: &mut String, indent: &str, analyzed: &AnalyzedProtocol) {
    let _ = writeln!(out, "{indent}if !ctx.body_start_emitted {{");
    let _ = writeln!(out, "{indent}    ctx.body_start_emitted = true;");
    if !analyzed.component_asset_links.is_empty() || !analyzed.component_asset_manifest.is_empty() {
        let _ = writeln!(out, "{indent}    emit_component_asset_styles(out, ctx)?;");
    }
    let _ = writeln!(
        out,
        "{indent}    if let Some(__h) = ctx.state_inject.body_start {{ out.write(__h)?; }}"
    );
    let _ = writeln!(out, "{indent}}}");
}

/// Emit the `body_end` structural boundary for `entry_id`.
pub(crate) fn emit_body_end_hook(
    out: &mut String,
    indent: &str,
    entry_id: &str,
    bctx: BootstrapCtx<'_>,
) {
    let BootstrapCtx {
        protocol,
        analyzed,
        plugin,
    } = bctx;
    let _ = writeln!(out, "{indent}if !ctx.body_end_emitted {{");
    let _ = writeln!(out, "{indent}    ctx.body_end_emitted = true;");
    let inner = format!("{indent}    ");

    if plugin == CodegenPlugin::WebUI {
        if let Some(sb) = analyzed.static_entry_bootstraps.get(entry_id) {
            emit_static_body_end_bootstrap(out, &inner, entry_id, protocol, analyzed, sb);
        } else {
            let entry_lit = rust_str_lit(entry_id);
            let _ = writeln!(
                out,
                "{inner}emit_dynamic_body_end_bootstrap(out, ctx, {entry_lit})?;"
            );
        }
    }

    let _ = writeln!(
        out,
        "{inner}if let Some(__h) = ctx.body_inject {{ out.write(__h)?; }}"
    );
    let _ = writeln!(
        out,
        "{inner}if let Some(__h) = ctx.state_inject.body_end {{ out.write(__h)?; }}"
    );
    let _ = writeln!(out, "{indent}}}");
}

/// Ultra-fast pre-baked `#webui-data` emission for route-free, lazy-free entries!
///
/// Constant-folds `buildId`, `styleInventory`, `componentStyles` (when Link/Module),
/// `css`, `styles`, `templates` (already root-HTML-elided & script-escaped), and
/// sorted `hydration_keys` into static `&'static str` literals.
#[allow(clippy::too_many_arguments)]
fn emit_static_body_end_bootstrap(
    out: &mut String,
    indent: &str,
    entry_id: &str,
    protocol: &WebUIProtocol,
    analyzed: &AnalyzedProtocol,
    sb: &StaticEntryBootstrap,
) {
    // Emit CSS module importmaps for reachable-but-unrendered components, followed by
    // any style-only compile-time inlined Light-DOM leaf CSS modules.
    if analyzed.uses_module {
        for name in &sb.reachable_components {
            if let Some(&idx) = analyzed.component_by_name.get(name) {
                let comp = &analyzed.components[idx];
                if comp.css_strategy == CssStrategy::Module && !comp.css.is_empty() {
                    let word = (comp.component_bit / 64) as usize;
                    let mask = 1u64 << (comp.component_bit % 64);
                    let _ = writeln!(
                        out,
                        "{indent}if (ctx.rendered_bits[{word}] & {mask:#x}u64) == 0 {{ aot::write_css_module_importmap(out, {}, {}, ctx.nonce)?; }}",
                        rust_str_lit(&comp.name),
                        rust_str_lit(&comp.css)
                    );
                }
            }
        }
    }

    let _ = writeln!(out, "{indent}if ctx.known_style_inventory.is_empty() {{");
    let cold_indent = format!("{indent}    ");
    if analyzed.uses_module {
        for (tag, css) in &sb.inlined_module_importmaps {
            let _ = writeln!(
                out,
                "{cold_indent}aot::write_css_module_importmap(out, {}, {}, ctx.nonce)?;",
                rust_str_lit(tag),
                rust_str_lit(css)
            );
        }
    }

    // Opening `<script type="application/json" id="webui-data"[ nonce="..."]>{`
    let _ = writeln!(
        out,
        "{cold_indent}out.write(\"<script type=\\\"application/json\\\" id=\\\"webui-data\\\"\")?;"
    );
    let _ = writeln!(
        out,
        "{cold_indent}if let Some(__n) = ctx.nonce {{ out.write(\" nonce=\\\"\")?; out.write(__n)?; out.write(\"\\\"\")?; }}"
    );

    // Build prefix up through `"buildId"`, `"styleInventory"`, `"assetBase"`, `"componentStyles"`.
    let mut prefix = String::from(">{");
    let mut wrote_field = false;
    if !protocol.build_id.is_empty() {
        prefix.push_str("\"buildId\":");
        prefix.push_str(&crate::analyze::script_safe_json_string(&protocol.build_id));
        prefix.push_str(",\"styleInventory\":");
        prefix.push_str(&crate::analyze::script_safe_json_string(
            &sb.style_inventory_hex,
        ));
        wrote_field = true;
    }

    let _ = writeln!(out, "{cold_indent}out.write({})?;", rust_str_lit(&prefix));

    // Dynamic `assetBase` if effective asset base is present.
    let comma = if wrote_field { "," } else { "" };
    if wrote_field {
        let _ = writeln!(
            out,
            "{cold_indent}if let Some(__base) = ctx.effective_asset_base() {{ out.write(\",\\\"assetBase\\\":\")?; aot::write_script_safe_json(out, &mut ctx.scratch, __base)?; }}"
        );
    } else {
        let _ = writeln!(out, "{cold_indent}let mut __wf = false;");
        let _ = writeln!(
            out,
            "{cold_indent}if let Some(__base) = ctx.effective_asset_base() {{ out.write(\"\\\"assetBase\\\":\")?; aot::write_script_safe_json(out, &mut ctx.scratch, __base)?; __wf = true; }}"
        );
    }

    // `componentStyles`
    if wrote_field {
        if let Some(static_styles) = &sb.static_component_styles_json {
            let mut chunk = format!("{comma}\"componentStyles\":{static_styles}");
            if !sb.css_hrefs_json.is_empty() {
                chunk.push_str(",\"css\":");
                chunk.push_str(&sb.css_hrefs_json);
            }
            chunk.push_str(",\"inventory\":\"");
            let _ = writeln!(out, "{cold_indent}out.write({})?;", rust_str_lit(&chunk));
        } else {
            let _ = writeln!(
                out,
                "{cold_indent}out.write(\",\\\"componentStyles\\\":\")?;"
            );
            emit_style_component_styles_with_inline_check(out, &cold_indent, sb, analyzed);
            let mut mid = String::new();
            if !sb.css_hrefs_json.is_empty() {
                mid.push_str(",\"css\":");
                mid.push_str(&sb.css_hrefs_json);
            }
            mid.push_str(",\"inventory\":\"");
            let _ = writeln!(out, "{cold_indent}out.write({})?;", rust_str_lit(&mid));
        }
    } else {
        let _ = writeln!(out, "{cold_indent}if __wf {{ out.write(\",\")?; }}");
        if let Some(static_styles) = &sb.static_component_styles_json {
            let mut chunk = format!("\"componentStyles\":{static_styles}");
            if !sb.css_hrefs_json.is_empty() {
                chunk.push_str(",\"css\":");
                chunk.push_str(&sb.css_hrefs_json);
            }
            chunk.push_str(",\"inventory\":\"");
            let _ = writeln!(out, "{cold_indent}out.write({})?;", rust_str_lit(&chunk));
        } else {
            let _ = writeln!(
                out,
                "{cold_indent}out.write(\"\\\"componentStyles\\\":\")?;"
            );
            emit_style_component_styles_with_inline_check(out, &cold_indent, sb, analyzed);
            let mut mid = String::new();
            if !sb.css_hrefs_json.is_empty() {
                mid.push_str(",\"css\":");
                mid.push_str(&sb.css_hrefs_json);
            }
            mid.push_str(",\"inventory\":\"");
            let _ = writeln!(out, "{cold_indent}out.write({})?;", rust_str_lit(&mid));
        }
    }
    let _ = writeln!(out, "{indent}}} else {{");
    emit_static_filtered_style_prefix(out, &cold_indent, entry_id, protocol, analyzed, sb);
    let _ = writeln!(out, "{indent}}}");

    // `inventory` hex directly from stack bitset (ZERO allocation on cold path!)
    let _ = writeln!(
        out,
        "{indent}aot::routes::write_merged_inventory_hex(out, &ctx.rendered_bits, &ctx.known_inventory)?;"
    );
    let _ = writeln!(out, "{indent}out.write(\"\\\"\")?;");

    // Optional `nonce`
    let _ = writeln!(
        out,
        "{indent}if let Some(__n) = ctx.nonce {{ out.write(\",\\\"nonce\\\":\")?; aot::write_script_safe_json(out, &mut ctx.scratch, __n)?; }}"
    );

    // `state` + trailing `styles` + `templates` + closing `}</script>\n`
    let mut suffix = String::new();
    if !sb.style_specs_json.is_empty() {
        suffix.push_str(",\"styles\":");
        suffix.push_str(&sb.style_specs_json);
    }
    if !sb.templates_json.is_empty() {
        suffix.push_str(",\"templates\":");
        suffix.push_str(&sb.templates_json);
    }
    suffix.push_str("}</script>\n");

    let mut style_specs_only_suffix = String::new();
    if !sb.style_specs_json.is_empty() {
        style_specs_only_suffix.push_str(",\"styles\":");
        style_specs_only_suffix.push_str(&sb.style_specs_json);
    }
    let reach_indices: Vec<usize> = sb
        .reachable_components
        .iter()
        .filter_map(|t| analyzed.component_by_name.get(t).copied())
        .collect();
    let emit_tail = |out: &mut String, indent: &str| {
        let _ = writeln!(out, "{indent}if ctx.known_inventory.is_empty() {{");
        let _ = writeln!(out, "{indent}    out.write({})?;", rust_str_lit(&suffix));
        let _ = writeln!(out, "{indent}}} else {{");
        if !style_specs_only_suffix.is_empty() {
            let _ = writeln!(
                out,
                "{indent}    out.write({})?;",
                rust_str_lit(&style_specs_only_suffix)
            );
        }
        if !reach_indices.is_empty() {
            let _ = writeln!(out, "{indent}    let mut __wt = false;");
            let idx_lits: Vec<String> = reach_indices.iter().map(|i| format!("{i}usize")).collect();
            let _ = writeln!(
                out,
                "{indent}    for __cidx in [{}] {{",
                idx_lits.join(", ")
            );
            let _ = writeln!(
                out,
                "{indent}        if let Some(__comp) = COMPONENTS.get(__cidx) {{"
            );
            let _ = writeln!(
                out,
                "{indent}            if !__comp.ssr_template_json.is_empty() && !aot::routes::has_inventory_bit(&ctx.known_inventory, __comp.component_bit) {{"
            );
            let _ = writeln!(
                out,
                "{indent}                if !__wt {{ out.write(\",\\\"templates\\\":{{\")?; __wt = true; }} else {{ out.write(\",\")?; }}"
            );
            let _ = writeln!(
                out,
                "{indent}                aot::write_script_safe_json(out, &mut ctx.scratch, __comp.name)?;"
            );
            let _ = writeln!(out, "{indent}                out.write(\":\")?;");
            let _ = writeln!(
                out,
                "{indent}                out.write(__comp.ssr_template_json)?;"
            );
            let _ = writeln!(out, "{indent}            }}");
            let _ = writeln!(out, "{indent}        }}");
            let _ = writeln!(out, "{indent}    }}");
            let _ = writeln!(out, "{indent}    if __wt {{ out.write(\"}}\")?; }}");
        }
        let _ = writeln!(out, "{indent}    out.write(\"}}</script>\\n\")?;");
        let _ = writeln!(out, "{indent}}}");
    };

    if sb.full_state {
        let _ = writeln!(out, "{indent}out.write(\",\\\"state\\\":\")?;");
        let _ = writeln!(
            out,
            "{indent}aot::write_full_state(out, &mut ctx.scratch, ctx.root)?;"
        );
        emit_tail(out, indent);
    } else if analyzed.has_hydration_reads {
        let keys_lits: Vec<String> = sb.hydration_keys.iter().map(|k| rust_str_lit(k)).collect();
        let tag_lits: Vec<String> = sb
            .reachable_components
            .iter()
            .map(|t| rust_str_lit(t))
            .collect();
        let _ = writeln!(out, "{indent}out.write(\",\\\"state\\\":\")?;");
        let _ = writeln!(
            out,
            "{indent}aot::write_projected_state_with_reads(out, &mut ctx.scratch, ctx.root, &[{}], (hydration_reads()?, &[{}]))?;",
            keys_lits.join(", "),
            tag_lits.join(", "),
        );
        emit_tail(out, indent);
    } else if sb.hydration_keys.is_empty() {
        let _ = writeln!(out, "{indent}out.write(\",\\\"state\\\":{{}}\")?;");
        emit_tail(out, indent);
    } else {
        let keys_lits: Vec<String> = sb.hydration_keys.iter().map(|k| rust_str_lit(k)).collect();
        let _ = writeln!(out, "{indent}out.write(\",\\\"state\\\":\")?;");
        let _ = writeln!(
            out,
            "{indent}aot::write_projected_state(out, &mut ctx.scratch, ctx.root, &[{}])?;",
            keys_lits.join(", ")
        );
        emit_tail(out, indent);
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_static_filtered_style_prefix(
    out: &mut String,
    indent: &str,
    entry_id: &str,
    protocol: &WebUIProtocol,
    analyzed: &AnalyzedProtocol,
    sb: &StaticEntryBootstrap,
) {
    let mut root_lits = Vec::new();
    let candidate_roots =
        std::iter::once(entry_id).chain(sb.reachable_components.iter().map(String::as_str));
    for root in candidate_roots {
        if !webui_handler::aot_runtime::codegen::is_style_root(protocol, root) {
            continue;
        }
        let Some(closure) = analyzed.style_closures.get(root) else {
            continue;
        };
        let units: Vec<String> = closure
            .unit_indices
            .iter()
            .map(|&u| format!("{u}u32"))
            .collect();
        let tags: Vec<String> = closure
            .component_tags
            .iter()
            .map(|t| rust_str_lit(t))
            .collect();
        let root_lit = rust_str_lit(root);
        root_lits.push(format!(
            "aot::routes::StaticStyleRoot {{ root: {root_lit}, units: &[{}], uses_chunks: {}, component_tags: &[{}] }}",
            units.join(", "),
            closure.uses_chunks,
            tags.join(", ")
        ));
    }
    let _ = writeln!(
        out,
        "{indent}const __STATIC_STYLE_ROOTS: &[aot::routes::StaticStyleRoot] = &[{}];",
        root_lits.join(", ")
    );
    let _ = writeln!(
        out,
        "{indent}let mut __comp_styles_buf = String::with_capacity(256);"
    );
    let _ = writeln!(out, "{indent}let __styles_out = {{");
    let _ = writeln!(
        out,
        "{indent}    let mut __cs_sink = aot::StringSink(&mut __comp_styles_buf);"
    );
    let _ = writeln!(
        out,
        "{indent}    aot::routes::write_dynamic_component_styles_filtered(&mut __cs_sink, &PROTOCOL_META, __STATIC_STYLE_ROOTS, &ctx.inline_style_bits, &ctx.known_style_inventory)?"
    );
    let _ = writeln!(out, "{indent}}};");
    if analyzed.uses_module && analyzed.has_style_only_inlined {
        let _ = writeln!(
            out,
            "{indent}for &__ridx in &__styles_out.inlined_style_resources {{"
        );
        let _ = writeln!(
            out,
            "{indent}    if let Some(__res) = STYLE_RESOURCES.get(__ridx as usize) {{"
        );
        let _ = writeln!(
            out,
            "{indent}        if __res.css_strategy == aot::routes::StaticCssStrategy::Module && !__res.resource.is_empty() {{ aot::write_css_module_importmap(out, __res.name, __res.resource, ctx.nonce)?; }}"
        );
        let _ = writeln!(out, "{indent}    }}");
        let _ = writeln!(out, "{indent}}}");
    }
    let _ = writeln!(
        out,
        "{indent}out.write(\"<script type=\\\"application/json\\\" id=\\\"webui-data\\\"\")?;"
    );
    let _ = writeln!(
        out,
        "{indent}if let Some(__n) = ctx.nonce {{ out.write(\" nonce=\\\"\")?; out.write(__n)?; out.write(\"\\\"\")?; }}"
    );
    if !protocol.build_id.is_empty() {
        let head = format!(
            ">{{\"buildId\":{},\"styleInventory\":\"",
            crate::analyze::script_safe_json_string(&protocol.build_id)
        );
        let _ = writeln!(out, "{indent}out.write({})?;", rust_str_lit(&head));
        let _ = writeln!(out, "{indent}out.write(&__styles_out.style_inventory)?;");
        let _ = writeln!(out, "{indent}out.write(\"\\\"\")?;");
        let _ = writeln!(
            out,
            "{indent}if let Some(__base) = ctx.effective_asset_base() {{ out.write(\",\\\"assetBase\\\":\")?; aot::write_script_safe_json(out, &mut ctx.scratch, __base)?; }}"
        );
        let _ = writeln!(out, "{indent}out.write(\",\\\"componentStyles\\\":\")?;");
    } else {
        let _ = writeln!(out, "{indent}out.write(\">{{\")?;");
        let _ = writeln!(
            out,
            "{indent}if let Some(__base) = ctx.effective_asset_base() {{ out.write(\"\\\"assetBase\\\":\")?; aot::write_script_safe_json(out, &mut ctx.scratch, __base)?; out.write(\",\")?; }}"
        );
        let _ = writeln!(out, "{indent}out.write(\"\\\"componentStyles\\\":\")?;");
    }
    let _ = writeln!(out, "{indent}out.write(&__comp_styles_buf)?;");
    let mut mid = String::new();
    if !sb.css_hrefs_json.is_empty() {
        mid.push_str(",\"css\":");
        mid.push_str(&sb.css_hrefs_json);
    }
    mid.push_str(",\"inventory\":\"");
    let _ = writeln!(out, "{indent}out.write({})?;", rust_str_lit(&mid));
}

fn emit_style_component_styles_with_inline_check(
    out: &mut String,
    indent: &str,
    sb: &StaticEntryBootstrap,
    analyzed: &AnalyzedProtocol,
) {
    // Emit static `{"closures":{...},"resources":{` prefix.
    let mut head = String::from("{\"closures\":{");
    for (idx, (root, units)) in sb.style_roots.iter().enumerate() {
        if idx > 0 {
            head.push(',');
        }
        head.push_str(&crate::analyze::script_safe_json_string(root));
        head.push_str(":[");
        for (u_idx, &res_idx) in units.iter().enumerate() {
            if u_idx > 0 {
                head.push(',');
            }
            head.push_str(&crate::analyze::script_safe_json_string(
                &analyzed.style_resources[res_idx].name,
            ));
        }
        head.push(']');
    }
    head.push_str("},\"resources\":{");
    let _ = writeln!(out, "{indent}out.write({})?;", rust_str_lit(&head));

    for (idx, &res_idx) in sb.style_resource_indices.iter().enumerate() {
        let res = &analyzed.style_resources[res_idx];
        let comma = if idx > 0 { "," } else { "" };
        let key_json = crate::analyze::script_safe_json_string(&res.name);
        let members_tail = if res.members_json.is_empty() {
            String::new()
        } else {
            format!(",\"members\":{}", res.members_json)
        };
        match res.css_strategy {
            CssStrategy::Link => {
                let full_entry = format!(
                    "{comma}{key_json}:{{\"href\":{},\"kind\":\"link\"{members_tail}}}",
                    res.resource_json
                );
                let _ = writeln!(out, "{indent}out.write({})?;", rust_str_lit(&full_entry));
            }
            CssStrategy::Style => {
                let full_entry = format!(
                    "{comma}{key_json}:{{\"css\":{},\"kind\":\"style\"{members_tail}}}",
                    res.resource_json
                );
                if res.inline_source_eligible {
                    let null_entry = format!(
                        "{comma}{key_json}:{{\"css\":null,\"kind\":\"style\"{members_tail}}}"
                    );
                    let word = (res.style_bit / 64) as usize;
                    let mask = 1u64 << (res.style_bit % 64);
                    let _ = writeln!(
                        out,
                        "{indent}if (ctx.inline_style_bits[{word}] & {mask:#x}u64) != 0 {{ out.write({})?; }} else {{ out.write({})?; }}",
                        rust_str_lit(&null_entry),
                        rust_str_lit(&full_entry)
                    );
                } else {
                    let _ = writeln!(out, "{indent}out.write({})?;", rust_str_lit(&full_entry));
                }
            }
            CssStrategy::Module => {
                let full_entry = format!(
                    "{comma}{key_json}:{{\"css\":{},\"kind\":\"module\"{members_tail},\"specifier\":{key_json}}}",
                    res.resource_json
                );
                let _ = writeln!(out, "{indent}out.write({})?;", rust_str_lit(&full_entry));
            }
        }
    }

    let tail = format!(
        "}},\"strategy\":\"{}\",\"version\":1}}",
        analyzed.css_strategy.wire_name()
    );
    let _ = writeln!(out, "{indent}out.write({})?;", rust_str_lit(&tail));
}

/// Emit shared helper functions for dynamic route/lazy protocols (`emit_active_route_and_shadow_styles`,
/// `emit_dynamic_body_end_bootstrap`, `collect_route_chain_plan`, `collect_reachable_components`,
/// `render_partial`, `matches_route`).
pub(crate) fn emit_dynamic_protocol_helpers(
    out: &mut String,
    protocol: &WebUIProtocol,
    analyzed: &AnalyzedProtocol,
    plugin: CodegenPlugin,
) {
    // Component asset styles helper (only when present).
    if !analyzed.component_asset_links.is_empty() || !analyzed.component_asset_manifest.is_empty() {
        let links_lit = rust_str_lit(&analyzed.component_asset_links);
        let manifest_lit = rust_str_lit(&analyzed.component_asset_manifest);
        let href_lits: Vec<String> = analyzed
            .component_asset_hrefs
            .iter()
            .map(|h| rust_str_lit(h))
            .collect();
        let _ = writeln!(out, "fn emit_component_asset_styles<W: aot::ResponseWriter + ?Sized>(out: &mut W, ctx: &mut RenderCtx<'_, '_>) -> aot::AotResult<()> {{");
        let _ = writeln!(
            out,
            "    if ctx.component_asset_styles_emitted {{ return Ok(()); }}"
        );
        let _ = writeln!(out, "    ctx.component_asset_styles_emitted = true;");
        if !href_lits.is_empty() {
            let _ = writeln!(
                out,
                "    if let Some(__base) = ctx.effective_asset_base() {{"
            );
            let _ = writeln!(out, "        for __href in [{}] {{", href_lits.join(", "));
            let _ = writeln!(
                out,
                "            out.write(\"<link rel=\\\"stylesheet\\\" href=\\\"\")?;"
            );
            let _ = writeln!(
                out,
                "            aot::write_asset_href(out, Some(__base), __href)?;"
            );
            let _ = writeln!(out, "            out.write(\"\\\">\")?;");
            let _ = writeln!(out, "        }}");
            let _ = writeln!(out, "    }} else {{ out.write({links_lit})?; }}");
        }
        if !analyzed.component_asset_manifest.is_empty() {
            let _ = writeln!(out, "    out.write(\"<script type=\\\"application/json\\\" id=\\\"webui-component-assets\\\"\")?;");
            let _ = writeln!(out, "    if let Some(__n) = ctx.nonce {{ out.write(\" nonce=\\\"\")?; out.write_escaped(__n)?; out.write(\"\\\"\")?; }}");
            let _ = writeln!(out, "    out.write(\">\")?;");
            let _ = writeln!(out, "    out.write({manifest_lit})?;");
            let _ = writeln!(out, "    out.write(\"</script>\")?;");
        }
        let _ = writeln!(out, "    Ok(())");
        let _ = writeln!(out, "}}\n");
    }

    // Dynamic style closure emitter by root name (used by routes, lazy <if>, and dynamic head_end).
    if analyzed.has_routes || analyzed.has_lazy {
        emit_dynamic_style_helpers(out, analyzed, plugin);
        emit_dynamic_route_and_reachability_helpers(out, protocol, analyzed);
        if plugin == CodegenPlugin::WebUI {
            emit_dynamic_body_end_fn(out, protocol, analyzed);
        }
    } else {
        // Route-free, lazy-free `matches_route` and `render_partial`!
        emit_routeless_partial_helpers(out, protocol, analyzed);
    }
}

fn emit_dynamic_style_helpers(
    out: &mut String,
    analyzed: &AnalyzedProtocol,
    plugin: CodegenPlugin,
) {
    let is_style = analyzed.uses_style;
    let is_link = analyzed.uses_link;
    let is_module = analyzed.uses_module;

    let _ = writeln!(
        out,
        "fn emit_style_closure_by_name<W: aot::ResponseWriter + ?Sized>(out: &mut W, ctx: &mut RenderCtx<'_, '_>, root: &str, is_static: bool, is_lazy: bool) -> aot::AotResult<()> {{"
    );
    let _ = writeln!(
        out,
        "    let Some(__units) = style_closure_units_for(root) else {{ return Ok(()); }};"
    );
    let _ = writeln!(out, "    let __is_doc = ctx.shadow_roots.is_empty();");
    let _ = writeln!(out, "    let __shadow_static: &[u32] = if !is_static {{ ctx.shadow_roots.last().and_then(|sr| style_closure_units_for(sr.root)).unwrap_or(&[]) }} else {{ &[] }};");
    let _ = writeln!(out, "    for &__res_idx in __units {{");
    let _ = writeln!(
        out,
        "        let Some(__res) = STYLE_RESOURCES.get(__res_idx as usize) else {{ continue; }};"
    );
    let _ = writeln!(out, "        let __word = (__res.style_bit / 64) as usize;");
    let _ = writeln!(out, "        let __mask = 1u64 << (__res.style_bit % 64);");
    let _ = writeln!(out, "        if __is_doc {{");
    let _ = writeln!(
        out,
        "            if (ctx.doc_style_bits[__word] & __mask) != 0 {{ continue; }}"
    );
    let _ = writeln!(out, "            ctx.doc_style_bits[__word] |= __mask;");
    let _ = writeln!(out, "        }} else if !is_static {{");
    let _ = writeln!(
        out,
        "            if __shadow_static.contains(&__res_idx) {{ continue; }}"
    );
    let _ = writeln!(
        out,
        "            if let Some(__sr) = ctx.shadow_roots.last_mut() {{"
    );
    let _ = writeln!(
        out,
        "                if __sr.routed.contains(&__res_idx) {{ continue; }}"
    );
    let _ = writeln!(out, "                __sr.routed.push(__res_idx);");
    let _ = writeln!(out, "            }}");
    let _ = writeln!(out, "        }}");
    if is_link && !is_style && !is_module {
        let _ = writeln!(out, "        aot::write_component_style_link(out, ctx.effective_asset_base(), __res.resource, __res.name, is_lazy)?;");
    } else if !is_link {
        if is_style && plugin == CodegenPlugin::WebUI {
            let _ = writeln!(out, "        if !is_lazy && __res.inline_source_eligible && ((__is_doc && is_static) || ctx.buffered_style_source_scope) {{");
            let _ = writeln!(out, "            ctx.inline_style_bits[__word] |= __mask;");
            let _ = writeln!(out, "        }}");
        }
        let _ = writeln!(out, "        let __strat_str = match __res.css_strategy {{ aot::routes::StaticCssStrategy::Module => \"module\", _ => \"style\" }};");
        let _ = writeln!(out, "        out.write(\"<style\")?;");
        let _ = writeln!(out, "        if let Some(__n) = ctx.nonce {{ out.write(\" nonce=\\\"\")?; out.write_escaped(__n)?; out.write(\"\\\"\")?; }}");
        let _ = writeln!(out, "        out.write(\" data-webui-resource=\\\"\")?;");
        let _ = writeln!(out, "        out.write_escaped(__res.name)?;");
        let _ = writeln!(
            out,
            "        out.write(\"\\\" data-webui-strategy=\\\"\")?;"
        );
        let _ = writeln!(out, "        out.write(__strat_str)?;");
        let _ = writeln!(
            out,
            "        if is_lazy {{ out.write(\"\\\" data-webui-lazy-style=\\\"\")?; }}"
        );
        let _ = writeln!(out, "        out.write(\"\\\">\")?;");
        let _ = writeln!(out, "        if __res.needs_style_escape {{ aot::write_style_text(out, __res.resource)?; }} else {{ out.write(__res.resource)?; }}");
        let _ = writeln!(out, "        out.write(\"</style>\")?;");
    } else {
        let _ = writeln!(out, "        match __res.css_strategy {{");
        let _ = writeln!(
            out,
            "            aot::routes::StaticCssStrategy::Link => {{"
        );
        let _ = writeln!(out, "                aot::write_component_style_link(out, ctx.effective_asset_base(), __res.resource, __res.name, is_lazy)?;");
        let _ = writeln!(out, "            }}");
        let _ = writeln!(out, "            aot::routes::StaticCssStrategy::Style | aot::routes::StaticCssStrategy::Module => {{");
        if is_style && plugin == CodegenPlugin::WebUI {
            let _ = writeln!(out, "                if !is_lazy && __res.inline_source_eligible && ((__is_doc && is_static) || ctx.buffered_style_source_scope) {{");
            let _ = writeln!(
                out,
                "                    ctx.inline_style_bits[__word] |= __mask;"
            );
            let _ = writeln!(out, "                }}");
        }
        let _ = writeln!(out, "                let __strat_str = match __res.css_strategy {{ aot::routes::StaticCssStrategy::Module => \"module\", _ => \"style\" }};");
        let _ = writeln!(out, "                out.write(\"<style\")?;");
        let _ = writeln!(out, "                if let Some(__n) = ctx.nonce {{ out.write(\" nonce=\\\"\")?; out.write_escaped(__n)?; out.write(\"\\\"\")?; }}");
        let _ = writeln!(
            out,
            "                out.write(\" data-webui-resource=\\\"\")?;"
        );
        let _ = writeln!(out, "                out.write_escaped(__res.name)?;");
        let _ = writeln!(
            out,
            "                out.write(\"\\\" data-webui-strategy=\\\"\")?;"
        );
        let _ = writeln!(out, "                out.write(__strat_str)?;");
        let _ = writeln!(
            out,
            "                if is_lazy {{ out.write(\"\\\" data-webui-lazy-style=\\\"\")?; }}"
        );
        let _ = writeln!(out, "                out.write(\"\\\">\")?;");
        let _ = writeln!(out, "                if __res.needs_style_escape {{ aot::write_style_text(out, __res.resource)?; }} else {{ out.write(__res.resource)?; }}");
        let _ = writeln!(out, "                out.write(\"</style>\")?;");
        let _ = writeln!(out, "            }}");
        let _ = writeln!(out, "        }}");
    }
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out, "    Ok(())");
    let _ = writeln!(out, "}}\n");

    let _ = writeln!(out, "#[allow(dead_code, unused_variables)]");
    let _ = writeln!(
        out,
        "fn emit_active_route_and_shadow_styles<W: aot::ResponseWriter + ?Sized>(out: &mut W, ctx: &mut RenderCtx<'_, '_>, entry_id: &str, include_reachable_shadow: bool) -> aot::AotResult<()> {{"
    );
    if !analyzed.static_route_bootstraps.is_empty() {
        let _ = writeln!(
            out,
            "    match (entry_id, canonical_static_route_path(ctx.request_path)) {{"
        );
        for ((entry, path), srb) in &analyzed.static_route_bootstraps {
            let _ = writeln!(
                out,
                "        ({}, {}) => {{",
                rust_str_lit(entry),
                rust_str_lit(path)
            );
            if is_link {
                let _ = writeln!(
                    out,
                    "            let mut __preloaded: Vec<u32> = Vec::new();"
                );
            }
            for (comp, targets_doc) in &srb.chain_components {
                if *targets_doc {
                    let _ = writeln!(
                        out,
                        "            emit_style_closure_by_name(out, ctx, {}, true, false)?;",
                        rust_str_lit(comp)
                    );
                } else if is_link {
                    let _ = writeln!(
                        out,
                        "            emit_shadow_preloads_for(out, ctx, {}, &mut __preloaded)?;",
                        rust_str_lit(comp)
                    );
                }
            }
            if is_link && !srb.bootstrap.reachable_shadow_preload_units.is_empty() {
                let _ = writeln!(out, "            if include_reachable_shadow {{");
                emit_static_shadow_preloads(
                    out,
                    "                ",
                    &srb.bootstrap.reachable_shadow_preload_units,
                    analyzed,
                    Some("__preloaded"),
                );
                let _ = writeln!(out, "            }}");
            }
            let _ = writeln!(out, "            return Ok(());");
            let _ = writeln!(out, "        }}");
        }
        let _ = writeln!(out, "        _ => {{}}");
        let _ = writeln!(out, "    }}");
    }
    let _ = writeln!(
        out,
        "    let (__chain, __doc_targets) = collect_route_chain_for(entry_id, ctx.request_path, false);"
    );
    if is_link {
        let _ = writeln!(out, "    let mut __preloaded: Vec<u32> = Vec::new();");
    }
    let _ = writeln!(
        out,
        "    for (__entry, __targets_doc) in __chain.iter().zip(__doc_targets.iter()) {{"
    );
    let _ = writeln!(out, "        if *__targets_doc {{");
    let _ = writeln!(
        out,
        "            emit_style_closure_by_name(out, ctx, __entry.node.component, true, false)?;"
    );
    if is_link {
        let _ = writeln!(out, "        }} else {{");
        let _ = writeln!(out, "            emit_shadow_preloads_for(out, ctx, __entry.node.component, &mut __preloaded)?;");
    }
    let _ = writeln!(out, "        }}");
    let _ = writeln!(out, "    }}");
    if analyzed.has_routes {
        let _ = writeln!(out, "    ctx.cached_chain = Some(__chain);");
    }
    if is_link {
        let _ = writeln!(out, "    if include_reachable_shadow {{");
        if analyzed.has_lazy {
            let _ = writeln!(
                out,
                "        let __head_lazy = select_lazy_for_entry(entry_id, ctx.root, ctx.request_path)?;"
            );
            let _ = writeln!(
                out,
                "        let __reachable = collect_reachable_for(entry_id, ctx.request_path, &__head_lazy);"
            );
        } else {
            let _ = writeln!(
                out,
                "        let __reachable = collect_reachable_for(entry_id, ctx.request_path, &ctx.active_lazy_bits);"
            );
        }
        let _ = writeln!(out, "        for &__cidx in &__reachable {{");
        let _ = writeln!(
            out,
            "            if let Some(__comp) = COMPONENTS.get(__cidx as usize) {{"
        );
        let _ = writeln!(out, "                if __comp.uses_shadow_dom {{");
        let _ = writeln!(
            out,
            "                    emit_shadow_preloads_for(out, ctx, __comp.name, &mut __preloaded)?;"
        );
        let _ = writeln!(out, "                }}");
        let _ = writeln!(out, "            }}");
        let _ = writeln!(out, "        }}");
        if analyzed.has_routes && !analyzed.has_lazy {
            let _ = writeln!(out, "        ctx.cached_reachable = Some(__reachable);");
        }
        let _ = writeln!(out, "    }}");
    }
    let _ = writeln!(out, "    Ok(())");
    let _ = writeln!(out, "}}\n");

    if is_link {
        let _ = writeln!(
            out,
            "fn emit_shadow_preloads_for<W: aot::ResponseWriter + ?Sized>(out: &mut W, ctx: &RenderCtx<'_, '_>, root: &str, preloaded: &mut Vec<u32>) -> aot::AotResult<()> {{"
        );
        let _ = writeln!(
            out,
            "    let Some(__units) = style_closure_units_for(root) else {{ return Ok(()); }};"
        );
        let _ = writeln!(out, "    for &__res_idx in __units {{");
        let _ = writeln!(out, "        let Some(__res) = STYLE_RESOURCES.get(__res_idx as usize) else {{ continue; }};");
        let _ = writeln!(
            out,
            "        if __res.css_strategy != aot::routes::StaticCssStrategy::Link {{ continue; }}"
        );
        let _ = writeln!(out, "        let __word = (__res.style_bit / 64) as usize;");
        let _ = writeln!(out, "        let __mask = 1u64 << (__res.style_bit % 64);");
        let _ = writeln!(out, "        if (ctx.doc_style_bits[__word] & __mask) != 0 || preloaded.contains(&__res.style_bit) {{ continue; }}");
        let _ = writeln!(
            out,
            "        out.write(\"<link rel=\\\"preload\\\" as=\\\"style\\\" href=\\\"\")?;"
        );
        let _ = writeln!(
            out,
            "        aot::write_asset_href(out, ctx.effective_asset_base(), __res.resource)?;"
        );
        let _ = writeln!(out, "        out.write(\"\\\">\")?;");
        let _ = writeln!(out, "        preloaded.push(__res.style_bit);");
        let _ = writeln!(out, "    }}");
        let _ = writeln!(out, "    Ok(())");
        let _ = writeln!(out, "}}\n");
    }
}

fn emit_dynamic_route_and_reachability_helpers(
    out: &mut String,
    protocol: &WebUIProtocol,
    analyzed: &AnalyzedProtocol,
) {
    // Unified source-ordered fragment edge list + client-fragment dependency table
    // matching `route_handler::{collect_inventoryable_components_from_stack,
    // collect_route_chain_plan, collect_inventory_and_chain}`.
    let _ = writeln!(out, "#[allow(dead_code)]\n#[derive(Clone, Copy)]");
    let _ = writeln!(out, "enum FragEdge {{");
    let _ = writeln!(out, "    Comp(&'static str, u32),");
    let _ = writeln!(out, "    Sub(&'static str),");
    let _ = writeln!(out, "    Lazy(&'static str, u32),");
    let _ = writeln!(out, "    Route(usize),");
    let _ = writeln!(out, "}}\n");

    let _ = writeln!(out, "struct FragWalkInfo {{");
    let _ = writeln!(out, "    uses_shadow_dom: bool,");
    let _ = writeln!(
        out,
        "    route_group: Option<&'static [aot::routes::StaticRouteNode]>,"
    );
    let _ = writeln!(out, "    edges: &'static [FragEdge],");
    let _ = writeln!(out, "}}\n");

    let _ = writeln!(out, "#[allow(dead_code)]\n#[derive(Clone, Copy)]");
    let _ = writeln!(out, "struct ClientFragInfo {{");
    let _ = writeln!(out, "    idx: u32,");
    let _ = writeln!(out, "    deps: &'static [(&'static str, Option<u32>)],");
    let _ = writeln!(out, "}}\n");

    let _ = writeln!(
        out,
        "#[allow(dead_code, clippy::match_single_binding)]\nfn client_frag_info(id: &str) -> Option<ClientFragInfo> {{"
    );
    let _ = writeln!(out, "    match id {{");
    let mut cf_ids: Vec<&str> = protocol
        .client_fragments
        .keys()
        .map(String::as_str)
        .collect();
    cf_ids.sort_unstable();
    for cf_id in cf_ids {
        let Some(frag) = protocol.client_fragments.get(cf_id) else {
            continue;
        };
        let Some(&cidx) = analyzed.component_by_name.get(cf_id) else {
            continue;
        };
        let deps: Vec<String> = frag
            .dependencies
            .iter()
            .map(|dep| {
                let dep_idx = analyzed
                    .component_by_name
                    .get(dep)
                    .and_then(|&i| u32::try_from(i).ok());
                format!("({}, {dep_idx:?})", rust_str_lit(dep))
            })
            .collect();
        let _ = writeln!(
            out,
            "        {} => Some(ClientFragInfo {{ idx: {cidx}u32, deps: &[{}] }}),",
            rust_str_lit(cf_id),
            deps.join(", ")
        );
    }
    let _ = writeln!(out, "        _ => None,");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out, "}}\n");

    let _ = writeln!(
        out,
        "fn frag_walk_info(id: &str) -> Option<FragWalkInfo> {{"
    );
    let _ = writeln!(out, "    match id {{");
    for frag_id in &analyzed.fragment_ids {
        let Some(list) = protocol.fragments.get(frag_id) else {
            continue;
        };
        let uses_shadow = protocol.component_uses_shadow_dom(frag_id);
        let route_group_expr = match analyzed.fragment_route_group.get(frag_id) {
            Some(&g) => format!("Some(ROUTE_GROUP_{g})"),
            None => "None".to_owned(),
        };
        let mut edges: Vec<String> = Vec::new();
        let mut route_idx = 0usize;

        for frag in &list.fragments {
            match frag.fragment.as_ref() {
                Some(webui_protocol::web_ui_fragment::Fragment::Component(c)) => {
                    if let Some(&cidx) = analyzed.component_by_name.get(&c.fragment_id) {
                        edges.push(format!(
                            "FragEdge::Comp({}, {cidx}u32)",
                            rust_str_lit(&c.fragment_id)
                        ));
                    }
                }
                Some(webui_protocol::web_ui_fragment::Fragment::ForLoop(fl)) => {
                    edges.push(format!("FragEdge::Sub({})", rust_str_lit(&fl.fragment_id)));
                }
                Some(webui_protocol::web_ui_fragment::Fragment::IfCond(ic)) => {
                    if ic.lazy {
                        let lbit = analyzed
                            .lazy_fragment_bits
                            .get(&ic.fragment_id)
                            .copied()
                            .unwrap_or(0);
                        edges.push(format!(
                            "FragEdge::Lazy({}, {lbit}u32)",
                            rust_str_lit(&ic.fragment_id)
                        ));
                    } else {
                        edges.push(format!("FragEdge::Sub({})", rust_str_lit(&ic.fragment_id)));
                    }
                }
                Some(webui_protocol::web_ui_fragment::Fragment::Attribute(attr))
                    if !attr.template.is_empty() =>
                {
                    edges.push(format!("FragEdge::Sub({})", rust_str_lit(&attr.template)));
                }
                Some(webui_protocol::web_ui_fragment::Fragment::Route(_)) => {
                    edges.push(format!("FragEdge::Route({route_idx}usize)"));
                    route_idx += 1;
                }
                _ => {}
            }
        }
        let _ = writeln!(
            out,
            "        {} => Some(FragWalkInfo {{ uses_shadow_dom: {uses_shadow}, route_group: {route_group_expr}, edges: &[{}] }}),",
            rust_str_lit(frag_id),
            edges.join(", "),
        );
    }
    let _ = writeln!(out, "        _ => None,");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out, "}}\n");

    // Iterative `collect_route_chain_for` matching `collect_route_chain_plan`
    // (`traverse_child_components = false`) and `collect_inventory_and_chain`
    // (`traverse_child_components = true`) with zero `String` route_base clones,
    // zero `HashSet` allocations, and zero `RouteChainEntry` copies.
    let _ = writeln!(out, "fn collect_route_chain_for(entry_id: &str, request_path: &str, traverse_child_components: bool) -> (Vec<aot::routes::StaticChainEntry>, Vec<bool>) {{");
    let _ = writeln!(
        out,
        "    let __segments_buf = aot::routes::split_path_inline(request_path);"
    );
    let _ = writeln!(out, "    let __segments = __segments_buf.as_slice();");
    let _ = writeln!(
        out,
        "    let mut __chain: Vec<aot::routes::StaticChainEntry> = Vec::new();"
    );
    let _ = writeln!(out, "    let mut __doc_targets: Vec<bool> = Vec::new();");
    let _ = writeln!(
        out,
        "    let mut __visited: Vec<(&str, usize)> = Vec::new();"
    );
    let _ = writeln!(
        out,
        "    let mut __visited_set: Option<std::collections::HashSet<(&str, usize)>> = None;"
    );
    let _ = writeln!(
        out,
        "    let __root_shadow = frag_walk_info(entry_id).is_some_and(|i| i.uses_shadow_dom);"
    );
    let _ = writeln!(
        out,
        "    let mut __stack: Vec<(&str, usize, bool)> = vec![(entry_id, 0usize, !__root_shadow)];"
    );
    let _ = writeln!(
        out,
        "    while let Some((__id, __base, __targets_doc)) = __stack.pop() {{"
    );
    let _ = writeln!(out, "        if __id.is_empty() {{ continue; }}");
    let _ = writeln!(out, "        let __visit_key = (__id, __base);");
    let _ = writeln!(
        out,
        "        if let Some(ref mut __set) = __visited_set {{ if !__set.insert(__visit_key) {{ continue; }} }} else if __visited.contains(&__visit_key) {{ continue; }} else if __visited.len() >= 32 {{ let mut __set: std::collections::HashSet<(&str, usize)> = __visited.drain(..).collect(); __set.insert(__visit_key); __visited_set = Some(__set); }} else {{ __visited.push(__visit_key); }}"
    );
    let _ = writeln!(
        out,
        "        let Some(__info) = frag_walk_info(__id) else {{ continue; }};"
    );
    let _ = writeln!(
        out,
        "        let __best_route = __info.route_group.and_then(|__routes| aot::routes::select_best_static_route_hit(__routes, __base, __segments));"
    );
    let _ = writeln!(out, "        for &__edge in __info.edges {{");
    let _ = writeln!(out, "            match __edge {{");
    let _ = writeln!(out, "                FragEdge::Comp(__cid, _) => {{");
    let _ = writeln!(
        out,
        "                    let __cs = frag_walk_info(__cid).is_some_and(|i| i.uses_shadow_dom);"
    );
    let _ = writeln!(
        out,
        "                    __stack.push((__cid, __base, __targets_doc && !__cs));"
    );
    let _ = writeln!(out, "                }}");
    let _ = writeln!(
        out,
        "                FragEdge::Sub(__sid) | FragEdge::Lazy(__sid, _) => {{ __stack.push((__sid, __base, __targets_doc)); }}"
    );
    let _ = writeln!(out, "                FragEdge::Route(__ridx) => {{");
    let _ = writeln!(out, "                    if let (Some(__routes), Some((__midx, __m))) = (__info.route_group, &__best_route) {{");
    let _ = writeln!(out, "                        if *__midx == __ridx {{");
    let _ = writeln!(
        out,
        "                            let __r = &__routes[*__midx];"
    );
    let _ = writeln!(out, "                            if traverse_child_components && !__r.content_fragment_id.is_empty() {{ __stack.push((__r.content_fragment_id, __base, __targets_doc)); }}");
    let _ = writeln!(
        out,
        "                            if !__r.component.is_empty() {{"
    );
    let _ = writeln!(out, "                                let __rs = __r.component_idx.and_then(|i| COMPONENTS.get(i as usize)).is_some_and(|c| c.uses_shadow_dom);");
    let _ = writeln!(
        out,
        "                                let __td = __targets_doc && !__rs;"
    );
    let _ = writeln!(out, "                                let __params = aot::routes::extract_static_route_params(&__r.pattern, __base, __segments);");
    let _ = writeln!(out, "                                __chain.push(aot::routes::StaticChainEntry {{ node: __r, params: __params }});");
    let _ = writeln!(
        out,
        "                                __doc_targets.push(__td);"
    );
    let _ = writeln!(
        out,
        "                                let mut __cbase = __m.consumed_segments;"
    );
    let _ = writeln!(
        out,
        "                                __stack.push((__r.component, __cbase, __td));"
    );
    let _ = writeln!(
        out,
        "                                let mut __cur_children = __r.children;"
    );
    let _ = writeln!(
        out,
        "                                let mut __cur_td = __td;"
    );
    let _ = writeln!(out, "                                while let Some((__cidx, __cm)) = aot::routes::select_best_static_route_hit(__cur_children, __cbase, __segments) {{");
    let _ = writeln!(
        out,
        "                                    let __cr = &__cur_children[__cidx];"
    );
    let _ = writeln!(
        out,
        "                                    if __cr.component.is_empty() {{ break; }}"
    );
    let _ = writeln!(out, "                                    let __crs = __cr.component_idx.and_then(|i| COMPONENTS.get(i as usize)).is_some_and(|c| c.uses_shadow_dom);");
    let _ = writeln!(
        out,
        "                                    __cur_td = __cur_td && !__crs;"
    );
    let _ = writeln!(out, "                                    let __cparams = aot::routes::extract_static_route_params(&__cr.pattern, __cbase, __segments);");
    let _ = writeln!(out, "                                    __chain.push(aot::routes::StaticChainEntry {{ node: __cr, params: __cparams }});");
    let _ = writeln!(
        out,
        "                                    __doc_targets.push(__cur_td);"
    );
    let _ = writeln!(
        out,
        "                                    if __cm.consumed_segments > 0 {{ __cbase = __cm.consumed_segments; }}"
    );
    let _ = writeln!(out, "                                    if traverse_child_components {{ __stack.push((__cr.component, __cbase, __cur_td)); }}");
    let _ = writeln!(
        out,
        "                                    __cur_children = __cr.children;"
    );
    let _ = writeln!(out, "                                }}");
    let _ = writeln!(out, "                            }}");
    let _ = writeln!(out, "                        }}");
    let _ = writeln!(out, "                    }}");
    let _ = writeln!(out, "                }}");
    let _ = writeln!(out, "            }}");
    let _ = writeln!(out, "        }}");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out, "    (__chain, __doc_targets)");
    let _ = writeln!(out, "}}\n");

    // Iterative `collect_reachable_for` using stack bitsets and `usize` base offsets
    // (zero `HashSet`, zero `String` clones, zero `vec![false; N]`).
    let seen_words = analyzed.components.len().div_ceil(64).max(1);
    let _ = writeln!(out, "fn collect_reachable_for(entry_id: &str, request_path: &str, active_lazy_bits: &[u64]) -> Vec<u32> {{");
    let _ = writeln!(
        out,
        "    let __segments_buf = aot::routes::split_path_inline(request_path);"
    );
    let _ = writeln!(out, "    let __segments = __segments_buf.as_slice();");
    let _ = writeln!(
        out,
        "    let mut __visited: Vec<(&str, usize)> = Vec::new();"
    );
    let _ = writeln!(
        out,
        "    let mut __visited_set: Option<std::collections::HashSet<(&str, usize)>> = None;"
    );
    let _ = writeln!(out, "    let mut __seen_comp = [0u64; {seen_words}];");
    let _ = writeln!(out, "    let mut __out: Vec<u32> = Vec::new();");
    let _ = writeln!(
        out,
        "    let mut __stack: Vec<(&str, Option<u32>, usize)> = vec![(entry_id, None, 0usize)];"
    );
    let _ = writeln!(
        out,
        "    while let Some((__id, __comp_idx, __base)) = __stack.pop() {{"
    );
    let _ = writeln!(out, "        if __id.is_empty() {{ continue; }}");
    let _ = writeln!(out, "        let __cf = client_frag_info(__id);");
    let _ = writeln!(
        out,
        "        let __inv_idx = __comp_idx.or_else(|| __cf.map(|__c| __c.idx));"
    );
    let _ = writeln!(out, "        if let Some(__ci) = __inv_idx {{");
    let _ = writeln!(
        out,
        "            let __w = (__ci / 64) as usize; let __m = 1u64 << (__ci % 64);"
    );
    let _ = writeln!(
        out,
        "            if let Some(__slot) = __seen_comp.get_mut(__w) {{ if (*__slot & __m) == 0 {{ *__slot |= __m; __out.push(__ci); }} }}"
    );
    let _ = writeln!(out, "        }}");
    let _ = writeln!(out, "        let __visit_key = (__id, __base);");
    let _ = writeln!(
        out,
        "        if let Some(ref mut __set) = __visited_set {{ if !__set.insert(__visit_key) {{ continue; }} }} else if __visited.contains(&__visit_key) {{ continue; }} else if __visited.len() >= 32 {{ let mut __set: std::collections::HashSet<(&str, usize)> = __visited.drain(..).collect(); __set.insert(__visit_key); __visited_set = Some(__set); }} else {{ __visited.push(__visit_key); }}"
    );
    let _ = writeln!(out, "        if let Some(__c) = __cf {{");
    let _ = writeln!(
        out,
        "            for &(__dep_id, __dep_idx) in __c.deps.iter().rev() {{"
    );
    let _ = writeln!(
        out,
        "                __stack.push((__dep_id, __dep_idx, __base));"
    );
    let _ = writeln!(out, "            }}");
    let _ = writeln!(out, "        }}");
    let _ = writeln!(
        out,
        "        let Some(__info) = frag_walk_info(__id) else {{ continue; }};"
    );
    let _ = writeln!(
        out,
        "        let __best_route = __info.route_group.and_then(|__routes| aot::routes::select_best_static_route_hit(__routes, __base, __segments));"
    );
    let _ = writeln!(out, "        for &__edge in __info.edges.iter().rev() {{");
    let _ = writeln!(out, "            match __edge {{");
    let _ = writeln!(
        out,
        "                FragEdge::Comp(__cid, __ci) => {{ __stack.push((__cid, Some(__ci), __base)); }}"
    );
    let _ = writeln!(
        out,
        "                FragEdge::Sub(__sid) => {{ __stack.push((__sid, None, __base)); }}"
    );
    let _ = writeln!(out, "                FragEdge::Lazy(__lid, __lbit) => {{");
    let _ = writeln!(out, "                    if (active_lazy_bits[(__lbit / 64) as usize] & (1u64 << (__lbit % 64))) != 0 {{");
    let _ = writeln!(
        out,
        "                        __stack.push((__lid, None, __base));"
    );
    let _ = writeln!(out, "                    }}");
    let _ = writeln!(out, "                }}");
    let _ = writeln!(out, "                FragEdge::Route(__ridx) => {{");
    let _ = writeln!(out, "                    if let (Some(__routes), Some((__midx, __m))) = (__info.route_group, &__best_route) {{");
    let _ = writeln!(out, "                        if *__midx == __ridx {{");
    let _ = writeln!(
        out,
        "                            let __r = &__routes[*__midx];"
    );
    let _ = writeln!(out, "                            if !__r.content_fragment_id.is_empty() {{ __stack.push((__r.content_fragment_id, None, __base)); }}");
    let _ = writeln!(
        out,
        "                            let __rbase = __m.consumed_segments;"
    );
    let _ = writeln!(
        out,
        "                            if !__r.component.is_empty() {{"
    );
    let _ = writeln!(out, "                                let __inv = __r.component_idx.filter(|&i| COMPONENTS.get(i as usize).is_some_and(|c| c.has_template_payload));");
    let _ = writeln!(
        out,
        "                                __stack.push((__r.component, __inv, __rbase));"
    );
    let _ = writeln!(out, "                                let mut __brem: Vec<&aot::routes::StaticRouteNode> = vec![__r];");
    let _ = writeln!(
        out,
        "                                while let Some(__br) = __brem.pop() {{"
    );
    let _ = writeln!(
        out,
        "                                    if let Some(__pidx) = __br.pending_component_idx {{"
    );
    let _ = writeln!(out, "                                        let __inv = COMPONENTS.get(__pidx as usize).is_some_and(|c| c.has_template_payload).then_some(__pidx);");
    let _ = writeln!(out, "                                        __stack.push((__br.pending_component, __inv, __rbase));");
    let _ = writeln!(out, "                                    }}");
    let _ = writeln!(
        out,
        "                                    if let Some(__eidx) = __br.error_component_idx {{"
    );
    let _ = writeln!(out, "                                        let __inv = COMPONENTS.get(__eidx as usize).is_some_and(|c| c.has_template_payload).then_some(__eidx);");
    let _ = writeln!(out, "                                        __stack.push((__br.error_component, __inv, __rbase));");
    let _ = writeln!(out, "                                    }}");
    let _ = writeln!(
        out,
        "                                    for __ch in __br.children {{ __brem.push(__ch); }}"
    );
    let _ = writeln!(out, "                                }}");
    let _ = writeln!(
        out,
        "                                let mut __cbase = __rbase;"
    );
    let _ = writeln!(
        out,
        "                                let mut __cur_children = __r.children;"
    );
    let _ = writeln!(out, "                                while let Some((__cidx, __cm)) = aot::routes::select_best_static_route_hit(__cur_children, __cbase, __segments) {{");
    let _ = writeln!(
        out,
        "                                    let __cr = &__cur_children[__cidx];"
    );
    let _ = writeln!(
        out,
        "                                    if __cr.component.is_empty() {{ break; }}"
    );
    let _ = writeln!(
        out,
        "                                    if __cm.consumed_segments > 0 {{ __cbase = __cm.consumed_segments; }}"
    );
    let _ = writeln!(out, "                                    let __inv = __cr.component_idx.filter(|&i| COMPONENTS.get(i as usize).is_some_and(|c| c.has_template_payload));");
    let _ = writeln!(
        out,
        "                                    __stack.push((__cr.component, __inv, __cbase));"
    );
    let _ = writeln!(
        out,
        "                                    if let Some(__pidx) = __cr.pending_component_idx {{"
    );
    let _ = writeln!(out, "                                        let __pinv = COMPONENTS.get(__pidx as usize).is_some_and(|c| c.has_template_payload).then_some(__pidx);");
    let _ = writeln!(out, "                                        __stack.push((__cr.pending_component, __pinv, __cbase));");
    let _ = writeln!(out, "                                    }}");
    let _ = writeln!(
        out,
        "                                    if let Some(__eidx) = __cr.error_component_idx {{"
    );
    let _ = writeln!(out, "                                        let __einv = COMPONENTS.get(__eidx as usize).is_some_and(|c| c.has_template_payload).then_some(__eidx);");
    let _ = writeln!(out, "                                        __stack.push((__cr.error_component, __einv, __cbase));");
    let _ = writeln!(out, "                                    }}");
    let _ = writeln!(
        out,
        "                                    __cur_children = __cr.children;"
    );
    let _ = writeln!(out, "                                }}");
    let _ = writeln!(out, "                            }}");
    let _ = writeln!(out, "                        }}");
    let _ = writeln!(out, "                    }}");
    let _ = writeln!(out, "                }}");
    let _ = writeln!(out, "            }}");
    let _ = writeln!(out, "        }}");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out, "    __out");
    let _ = writeln!(out, "}}\n");
}

fn emit_dynamic_body_end_fn(
    out: &mut String,
    protocol: &WebUIProtocol,
    analyzed: &AnalyzedProtocol,
) {
    let is_link = analyzed.uses_link;
    let is_module = analyzed.uses_module;
    let proj_components = analyzed.initial_state_strategy == InitialStateStrategy::Components;
    let has_build_id = !protocol.build_id.is_empty();

    if !analyzed.static_route_bootstraps.is_empty() {
        let _ = writeln!(out, "#[allow(dead_code)]\n#[inline]");
        let _ = writeln!(out, "fn canonical_static_route_path(raw: &str) -> &str {{");
        let _ = writeln!(out, "    let trimmed = raw.trim_end_matches('/');");
        let _ = writeln!(
            out,
            "    if trimmed.is_empty() {{ \"/\" }} else {{ trimmed }}"
        );
        let _ = writeln!(out, "}}\n");
    }

    let _ = writeln!(out, "#[allow(dead_code)]");
    let _ = writeln!(
        out,
        "fn emit_dynamic_body_end_bootstrap<W: aot::ResponseWriter + ?Sized>(out: &mut W, ctx: &mut RenderCtx<'_, '_>, entry_id: &str) -> aot::AotResult<()> {{"
    );
    if !analyzed.static_route_bootstraps.is_empty() {
        let _ = writeln!(
            out,
            "    if ctx.known_inventory.is_empty() && ctx.known_style_inventory.is_empty() {{"
        );
        let _ = writeln!(
            out,
            "        match (entry_id, canonical_static_route_path(ctx.request_path)) {{"
        );
        for ((entry, path), srb) in &analyzed.static_route_bootstraps {
            let _ = writeln!(
                out,
                "            ({}, {}) => {{",
                rust_str_lit(entry),
                rust_str_lit(path)
            );
            emit_prebaked_static_route_body_end(
                out,
                "                ",
                entry,
                srb,
                (protocol, analyzed),
            );
            let _ = writeln!(out, "                return Ok(());");
            let _ = writeln!(out, "            }}");
        }
        let _ = writeln!(out, "            _ => {{}}");
        let _ = writeln!(out, "        }}");
        let _ = writeln!(out, "    }}");
    }
    if analyzed.has_routes && !analyzed.has_lazy {
        let _ = writeln!(
            out,
            "    let __reachable = match ctx.cached_reachable.take() {{ Some(__r) => __r, None => collect_reachable_for(entry_id, ctx.request_path, &ctx.active_lazy_bits) }};"
        );
    } else {
        let _ = writeln!(
            out,
            "    let __reachable = collect_reachable_for(entry_id, ctx.request_path, &ctx.active_lazy_bits);"
        );
    }
    if analyzed.has_routes {
        let _ = writeln!(
            out,
            "    let __chain = match ctx.cached_chain.take() {{ Some(__c) => __c, None => collect_route_chain_for(entry_id, ctx.request_path, false).0 }};"
        );
    } else {
        let _ = writeln!(
            out,
            "    let (__chain, _) = collect_route_chain_for(entry_id, ctx.request_path, false);"
        );
    }

    if is_module {
        let _ = writeln!(out, "    for &__cidx in &__reachable {{");
        let _ = writeln!(
            out,
            "        if let Some(__comp) = COMPONENTS.get(__cidx as usize) {{"
        );
        let _ = writeln!(
            out,
            "            if __comp.css_strategy == aot::routes::StaticCssStrategy::Module && !__comp.css.is_empty() && !ctx.is_rendered(__comp.component_bit) {{"
        );
        let _ = writeln!(out, "                aot::write_css_module_importmap(out, __comp.name, __comp.css, ctx.nonce)?;");
        let _ = writeln!(out, "            }}");
        let _ = writeln!(out, "        }}");
        let _ = writeln!(out, "    }}");
    }

    // Collect style roots & compute styleInventory before writing `#webui-data`.
    let _ = writeln!(
        out,
        "    let mut __style_roots: Vec<aot::routes::StaticStyleRoot> = Vec::new();"
    );
    let _ = writeln!(out, "    if PROTOCOL_META.has_style_closures {{");
    let _ = writeln!(
        out,
        "        if let Some(__r) = entry_style_closure(entry_id) {{ __style_roots.push(__r); }}"
    );
    let _ = writeln!(out, "        for __ce in &__chain {{");
    let _ = writeln!(out, "            if let Some(__r) = named_style_closure(__ce.node.component) {{ __style_roots.push(__r); }}");
    let _ = writeln!(out, "            if !__ce.node.pending_component.is_empty() {{ if let Some(__r) = named_style_closure(__ce.node.pending_component) {{ __style_roots.push(__r); }} }}");
    let _ = writeln!(out, "            if !__ce.node.error_component.is_empty() {{ if let Some(__r) = named_style_closure(__ce.node.error_component) {{ __style_roots.push(__r); }} }}");
    let _ = writeln!(out, "        }}");
    let _ = writeln!(out, "        for &__cidx in &__reachable {{");
    let _ = writeln!(
        out,
        "            if let Some(__comp) = COMPONENTS.get(__cidx as usize) {{"
    );
    let _ = writeln!(out, "                if __comp.has_style_closure && (!__comp.is_client_fragment || (__comp.client_fragment_entry && !__comp.style_closure_units.is_empty())) {{");
    let _ = writeln!(
        out,
        "                    __style_roots.push(aot::routes::StaticStyleRoot {{ root: __comp.name, units: __comp.style_closure_units, uses_chunks: __comp.style_closure_uses_chunks, component_tags: __comp.style_closure_component_tags }});"
    );
    let _ = writeln!(out, "                }}");
    let _ = writeln!(out, "            }}");
    let _ = writeln!(out, "        }}");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(
        out,
        "    let mut __comp_styles_buf = String::with_capacity(256);"
    );
    let _ = writeln!(out, "    let __styles_out = {{");
    let _ = writeln!(
        out,
        "        let mut __cs_sink = aot::StringSink(&mut __comp_styles_buf);"
    );
    let _ = writeln!(out, "        aot::routes::write_dynamic_component_styles_filtered(&mut __cs_sink, &PROTOCOL_META, &__style_roots, &ctx.inline_style_bits, &ctx.known_style_inventory)?");
    let _ = writeln!(out, "    }};");
    let _ = writeln!(out, "    let __style_inv = __styles_out.style_inventory;");
    if is_module && analyzed.has_style_only_inlined {
        let _ = writeln!(
            out,
            "    for &__ridx in &__styles_out.inlined_style_resources {{"
        );
        let _ = writeln!(
            out,
            "        if let Some(__res) = STYLE_RESOURCES.get(__ridx as usize) {{"
        );
        let _ = writeln!(
            out,
            "            if __res.css_strategy == aot::routes::StaticCssStrategy::Module && !__res.resource.is_empty() {{ aot::write_css_module_importmap(out, __res.name, __res.resource, ctx.nonce)?; }}"
        );
        let _ = writeln!(out, "        }}");
        let _ = writeln!(out, "    }}");
    }

    // Emit `<script type="application/json" id="webui-data"[ nonce="..."]>{...}</script>\n`
    let _ = writeln!(
        out,
        "    out.write(\"<script type=\\\"application/json\\\" id=\\\"webui-data\\\"\")?;"
    );
    let _ = writeln!(out, "    if let Some(__n) = ctx.nonce {{ out.write(\" nonce=\\\"\")?; out.write(__n)?; out.write(\"\\\"\")?; }}");
    let _ = writeln!(out, "    out.write(\">{{\")?;");
    let _ = writeln!(out, "    let mut __wf = false;");
    if has_build_id {
        let _ = writeln!(
            out,
            "    out.write({})?;",
            rust_str_lit(&format!(
                "\"buildId\":{},\"styleInventory\":\"",
                crate::analyze::script_safe_json_string(&protocol.build_id)
            ))
        );
        let _ = writeln!(out, "    out.write(&__style_inv)?;");
        let _ = writeln!(out, "    out.write(\"\\\"\")?;");
        let _ = writeln!(out, "    __wf = true;");
    }
    let _ = writeln!(out, "    if let Some(__base) = ctx.effective_asset_base() {{ if __wf {{ out.write(\",\")?; }} __wf = true; out.write(\"\\\"assetBase\\\":\")?; aot::write_script_safe_json(out, &mut ctx.scratch, __base)?; }}");
    if is_link && analyzed.has_routes {
        let _ = writeln!(out, "    if __wf {{ out.write(\",\")?; }} __wf = true; out.write(\"\\\"documentLinkRoot\\\":\")?; aot::write_script_safe_json(out, &mut ctx.scratch, entry_id)?;");
    }
    let _ = writeln!(out, "    if !__chain.is_empty() {{ if __wf {{ out.write(\",\")?; }} __wf = true; out.write(\"\\\"chain\\\":\")?; aot::routes::write_static_chain_json(out, &mut ctx.scratch, &__chain)?; }}");
    let _ = writeln!(out, "    if __wf {{ out.write(\",\")?; }} out.write(\"\\\"componentStyles\\\":\")?; out.write(&__comp_styles_buf)?;");

    if is_link {
        let _ = writeln!(out, "    let mut __wrote_css = false;");
        if analyzed.has_style_only_inlined {
            let _ = writeln!(
                out,
                "    let mut __seen_hrefs: Vec<&'static str> = Vec::new();"
            );
        }
        let _ = writeln!(out, "    for &__cidx in &__reachable {{");
        let _ = writeln!(
            out,
            "        if let Some(__comp) = COMPONENTS.get(__cidx as usize) {{"
        );
        let _ = writeln!(out, "            if __comp.css_strategy == aot::routes::StaticCssStrategy::Link && !__comp.css_href.is_empty() {{");
        if analyzed.has_style_only_inlined {
            let _ = writeln!(out, "                __seen_hrefs.push(__comp.css_href);");
        }
        let _ = writeln!(out, "                if !__wrote_css {{ out.write(\",\\\"css\\\":[\")?; __wrote_css = true; }} else {{ out.write(\",\")?; }}");
        let _ = writeln!(
            out,
            "                aot::write_script_safe_json(out, &mut ctx.scratch, __comp.css_href)?;"
        );
        let _ = writeln!(out, "            }}");
        let _ = writeln!(out, "        }}");
        let _ = writeln!(out, "    }}");
        if analyzed.has_style_only_inlined {
            let _ = writeln!(
                out,
                "    for &__ridx in &__styles_out.inlined_style_resources {{"
            );
            let _ = writeln!(
                out,
                "        if let Some(__res) = STYLE_RESOURCES.get(__ridx as usize) {{"
            );
            let _ = writeln!(
                out,
                "            if __res.css_strategy == aot::routes::StaticCssStrategy::Link && !__res.resource.is_empty() && !__seen_hrefs.contains(&__res.resource) {{"
            );
            let _ = writeln!(out, "                __seen_hrefs.push(__res.resource);");
            let _ = writeln!(out, "                if !__wrote_css {{ out.write(\",\\\"css\\\":[\")?; __wrote_css = true; }} else {{ out.write(\",\")?; }}");
            let _ = writeln!(
                out,
                "                aot::write_script_safe_json(out, &mut ctx.scratch, __res.resource)?;"
            );
            let _ = writeln!(out, "            }}");
            let _ = writeln!(out, "        }}");
            let _ = writeln!(out, "    }}");
        }
        let _ = writeln!(out, "    if __wrote_css {{ out.write(\"]\")?; }}");
    }

    // Inventory bits (rendered components + reachable client_fragments).
    let _ = writeln!(out, "    let mut __inv_bits = ctx.rendered_bits;");
    if analyzed.has_lazy {
        let _ = writeln!(out, "    for &__cidx in &__reachable {{");
        let _ = writeln!(
            out,
            "        if let Some(__comp) = COMPONENTS.get(__cidx as usize) {{"
        );
        let _ = writeln!(out, "            if __comp.is_client_fragment {{");
        let _ = writeln!(out, "                __inv_bits[(__comp.component_bit / 64) as usize] |= 1u64 << (__comp.component_bit % 64);");
        let _ = writeln!(out, "            }}");
        let _ = writeln!(out, "        }}");
        let _ = writeln!(out, "    }}");
    }
    let _ = writeln!(out, "    out.write(\",\\\"inventory\\\":\\\"\")?;");
    let _ = writeln!(
        out,
        "    aot::routes::write_merged_inventory_hex(out, &__inv_bits, &ctx.known_inventory)?;"
    );
    let _ = writeln!(out, "    out.write(\"\\\"\")?;");

    let _ = writeln!(out, "    if let Some(__n) = ctx.nonce {{ out.write(\",\\\"nonce\\\":\")?; aot::write_script_safe_json(out, &mut ctx.scratch, __n)?; }}");

    // Projected or full `state`
    let _ = writeln!(out, "    out.write(\",\\\"state\\\":\")?;");
    if proj_components {
        let _ = writeln!(out, "    let mut __full_state = false;");
        let _ = writeln!(out, "    let mut __keys: Vec<&'static str> = Vec::new();");
        let _ = writeln!(out, "    for &__cidx in &__reachable {{");
        let _ = writeln!(
            out,
            "        if let Some(__comp) = COMPONENTS.get(__cidx as usize) {{"
        );
        let _ = writeln!(out, "            match __comp.hydration_mode {{");
        let _ = writeln!(
            out,
            "                aot::routes::StaticProjectionMode::None if __comp.hydration_keys.is_empty() => {{}}"
        );
        let _ = writeln!(
            out,
            "                aot::routes::StaticProjectionMode::None | aot::routes::StaticProjectionMode::Keys => __keys.extend_from_slice(__comp.hydration_keys),"
        );
        let _ = writeln!(
            out,
            "                aot::routes::StaticProjectionMode::All => {{ __full_state = true; break; }}"
        );
        let _ = writeln!(out, "            }}");
        let _ = writeln!(out, "        }} else {{ __full_state = true; break; }}");
        let _ = writeln!(out, "    }}");
        if analyzed.has_hydration_reads {
            let _ = writeln!(
                out,
                "    if __full_state {{ aot::write_full_state(out, &mut ctx.scratch, ctx.root)?; }} else {{ __keys.sort_unstable(); __keys.dedup(); let __tags: Vec<&'static str> = __reachable.iter().filter_map(|&i| COMPONENTS.get(i as usize).map(|c| c.name)).collect(); aot::write_projected_state_with_reads(out, &mut ctx.scratch, ctx.root, &__keys, (hydration_reads()?, &__tags))?; }}"
            );
        } else {
            let _ = writeln!(out, "    if __full_state {{ aot::write_full_state(out, &mut ctx.scratch, ctx.root)?; }} else {{ __keys.sort_unstable(); __keys.dedup(); aot::write_projected_state(out, &mut ctx.scratch, ctx.root, &__keys)?; }}");
        }
    } else {
        let _ = writeln!(
            out,
            "    aot::write_full_state(out, &mut ctx.scratch, ctx.root)?;"
        );
    }

    if is_module {
        let _ = writeln!(out, "    let mut __wrote_specs = false;");
        if analyzed.has_style_only_inlined {
            let _ = writeln!(
                out,
                "    let mut __seen_specs: Vec<&'static str> = Vec::new();"
            );
        }
        let _ = writeln!(out, "    for &__cidx in &__reachable {{");
        let _ = writeln!(
            out,
            "        if let Some(__comp) = COMPONENTS.get(__cidx as usize) {{"
        );
        let _ = writeln!(out, "            if __comp.css_strategy == aot::routes::StaticCssStrategy::Module && !__comp.css.is_empty() {{");
        if analyzed.has_style_only_inlined {
            let _ = writeln!(out, "                __seen_specs.push(__comp.name);");
        }
        let _ = writeln!(out, "                if !__wrote_specs {{ out.write(\",\\\"styles\\\":[\")?; __wrote_specs = true; }} else {{ out.write(\",\")?; }}");
        let _ = writeln!(
            out,
            "                aot::write_script_safe_json(out, &mut ctx.scratch, __comp.name)?;"
        );
        let _ = writeln!(out, "            }}");
        let _ = writeln!(out, "        }}");
        let _ = writeln!(out, "    }}");
        if analyzed.has_style_only_inlined {
            let _ = writeln!(
                out,
                "    for &__ridx in &__styles_out.inlined_style_resources {{"
            );
            let _ = writeln!(
                out,
                "        if let Some(__res) = STYLE_RESOURCES.get(__ridx as usize) {{"
            );
            let _ = writeln!(
                out,
                "            if __res.css_strategy == aot::routes::StaticCssStrategy::Module && !__res.resource.is_empty() && !__seen_specs.contains(&__res.name) {{"
            );
            let _ = writeln!(out, "                __seen_specs.push(__res.name);");
            let _ = writeln!(out, "                if !__wrote_specs {{ out.write(\",\\\"styles\\\":[\")?; __wrote_specs = true; }} else {{ out.write(\",\")?; }}");
            let _ = writeln!(
                out,
                "                aot::write_script_safe_json(out, &mut ctx.scratch, __res.name)?;"
            );
            let _ = writeln!(out, "            }}");
            let _ = writeln!(out, "        }}");
            let _ = writeln!(out, "    }}");
        }
        let _ = writeln!(out, "    if __wrote_specs {{ out.write(\"]\")?; }}");
    }

    // `templates`
    let _ = writeln!(out, "    let mut __wrote_tmpls = false;");
    let _ = writeln!(out, "    for &__cidx in &__reachable {{");
    let _ = writeln!(
        out,
        "        if let Some(__comp) = COMPONENTS.get(__cidx as usize) {{"
    );
    let _ = writeln!(
        out,
        "            if !__comp.ssr_template_json.is_empty() && !aot::routes::has_inventory_bit(&ctx.known_inventory, __comp.component_bit) {{"
    );
    let _ = writeln!(out, "                if !__wrote_tmpls {{ out.write(\",\\\"templates\\\":{{\")?; __wrote_tmpls = true; }} else {{ out.write(\",\")?; }}");
    let _ = writeln!(
        out,
        "                aot::write_script_safe_json(out, &mut ctx.scratch, __comp.name)?;"
    );
    let _ = writeln!(out, "                out.write(\":\")?;");
    let _ = writeln!(out, "                out.write(__comp.ssr_template_json)?;");
    let _ = writeln!(out, "            }}");
    let _ = writeln!(out, "        }}");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out, "    if __wrote_tmpls {{ out.write(\"}}\")?; }}");

    let _ = writeln!(out, "    out.write(\"}}</script>\\n\")?;");
    let _ = writeln!(out, "    Ok(())");
    let _ = writeln!(out, "}}\n");
}

/// Emit a zero-graph-walk pre-baked `#webui-data` script for one pure-literal static route.
fn emit_prebaked_static_route_body_end(
    out: &mut String,
    indent: &str,
    entry_id: &str,
    srb: &crate::analyze::StaticRouteBootstrap,
    meta: (&WebUIProtocol, &AnalyzedProtocol),
) {
    let (protocol, analyzed) = meta;
    let sb = &srb.bootstrap;
    if analyzed.uses_module {
        for name in &sb.reachable_components {
            if let Some(&idx) = analyzed.component_by_name.get(name) {
                let comp = &analyzed.components[idx];
                if comp.css_strategy == CssStrategy::Module && !comp.css.is_empty() {
                    let word = (comp.component_bit / 64) as usize;
                    let mask = 1u64 << (comp.component_bit % 64);
                    let _ = writeln!(
                        out,
                        "{indent}if (ctx.rendered_bits[{word}] & {mask:#x}u64) == 0 {{ aot::write_css_module_importmap(out, {}, {}, ctx.nonce)?; }}",
                        rust_str_lit(&comp.name),
                        rust_str_lit(&comp.css)
                    );
                }
            }
        }
        for (tag, css) in &sb.inlined_module_importmaps {
            let _ = writeln!(
                out,
                "{indent}aot::write_css_module_importmap(out, {}, {}, ctx.nonce)?;",
                rust_str_lit(tag),
                rust_str_lit(css)
            );
        }
    }

    let _ = writeln!(
        out,
        "{indent}out.write(\"<script type=\\\"application/json\\\" id=\\\"webui-data\\\"\")?;"
    );
    let _ = writeln!(
        out,
        "{indent}if let Some(__n) = ctx.nonce {{ out.write(\" nonce=\\\"\")?; out.write(__n)?; out.write(\"\\\"\")?; }}"
    );

    let has_build_id = !protocol.build_id.is_empty();
    let mut prefix = String::from(">{");
    if has_build_id {
        prefix.push_str("\"buildId\":");
        prefix.push_str(&crate::analyze::script_safe_json_string(&protocol.build_id));
        prefix.push_str(",\"styleInventory\":");
        prefix.push_str(&crate::analyze::script_safe_json_string(
            &sb.style_inventory_hex,
        ));
    }
    let _ = writeln!(out, "{indent}out.write({})?;", rust_str_lit(&prefix));

    let mut wrote_before_tail = has_build_id;
    if has_build_id {
        let _ = writeln!(
            out,
            "{indent}if let Some(__base) = ctx.effective_asset_base() {{ out.write(\",\\\"assetBase\\\":\")?; aot::write_script_safe_json(out, &mut ctx.scratch, __base)?; }}"
        );
    } else {
        let _ = writeln!(out, "{indent}let mut __wf = false;");
        let _ = writeln!(
            out,
            "{indent}if let Some(__base) = ctx.effective_asset_base() {{ out.write(\"\\\"assetBase\\\":\")?; aot::write_script_safe_json(out, &mut ctx.scratch, __base)?; __wf = true; }}"
        );
    }

    let mut mid_head = String::new();
    if analyzed.uses_link {
        if wrote_before_tail {
            mid_head.push(',');
        }
        mid_head.push_str("\"documentLinkRoot\":");
        mid_head.push_str(&crate::analyze::script_safe_json_string(entry_id));
        wrote_before_tail = true;
    }
    if !srb.chain_json.is_empty() {
        if wrote_before_tail {
            mid_head.push(',');
        }
        mid_head.push_str("\"chain\":");
        mid_head.push_str(&srb.chain_json);
        wrote_before_tail = true;
    }
    if wrote_before_tail {
        mid_head.push(',');
    }
    mid_head.push_str("\"componentStyles\":");

    if !has_build_id {
        let _ = writeln!(out, "{indent}if __wf {{ out.write(\",\")?; }}");
    }
    if let Some(static_styles) = &sb.static_component_styles_json {
        mid_head.push_str(static_styles);
        if !sb.css_hrefs_json.is_empty() {
            mid_head.push_str(",\"css\":");
            mid_head.push_str(&sb.css_hrefs_json);
        }
        mid_head.push_str(",\"inventory\":\"");
        let _ = writeln!(out, "{indent}out.write({})?;", rust_str_lit(&mid_head));
    } else {
        let _ = writeln!(out, "{indent}out.write({})?;", rust_str_lit(&mid_head));
        emit_style_component_styles_with_inline_check(out, indent, sb, analyzed);
        let mut after_styles = String::new();
        if !sb.css_hrefs_json.is_empty() {
            after_styles.push_str(",\"css\":");
            after_styles.push_str(&sb.css_hrefs_json);
        }
        after_styles.push_str(",\"inventory\":\"");
        let _ = writeln!(out, "{indent}out.write({})?;", rust_str_lit(&after_styles));
    }

    let _ = writeln!(
        out,
        "{indent}aot::write_inventory_hex(out, &ctx.rendered_bits)?;"
    );
    let _ = writeln!(out, "{indent}out.write(\"\\\"\")?;");
    let _ = writeln!(
        out,
        "{indent}if let Some(__n) = ctx.nonce {{ out.write(\",\\\"nonce\\\":\")?; aot::write_script_safe_json(out, &mut ctx.scratch, __n)?; }}"
    );

    let mut suffix = String::new();
    if !sb.style_specs_json.is_empty() {
        suffix.push_str(",\"styles\":");
        suffix.push_str(&sb.style_specs_json);
    }
    if !sb.templates_json.is_empty() {
        suffix.push_str(",\"templates\":");
        suffix.push_str(&sb.templates_json);
    }
    suffix.push_str("}</script>\n");

    if sb.full_state {
        let _ = writeln!(out, "{indent}out.write(\",\\\"state\\\":\")?;");
        let _ = writeln!(
            out,
            "{indent}aot::write_full_state(out, &mut ctx.scratch, ctx.root)?;"
        );
    } else if analyzed.has_hydration_reads {
        let keys_lits: Vec<String> = sb.hydration_keys.iter().map(|k| rust_str_lit(k)).collect();
        let tag_lits: Vec<String> = sb
            .reachable_components
            .iter()
            .map(|t| rust_str_lit(t))
            .collect();
        let _ = writeln!(out, "{indent}out.write(\",\\\"state\\\":\")?;");
        let _ = writeln!(
            out,
            "{indent}aot::write_projected_state_with_reads(out, &mut ctx.scratch, ctx.root, &[{}], (hydration_reads()?, &[{}]))?;",
            keys_lits.join(", "),
            tag_lits.join(", "),
        );
    } else if sb.hydration_keys.is_empty() {
        let _ = writeln!(out, "{indent}out.write(\",\\\"state\\\":{{}}\")?;");
    } else {
        let keys_lits: Vec<String> = sb.hydration_keys.iter().map(|k| rust_str_lit(k)).collect();
        let _ = writeln!(out, "{indent}out.write(\",\\\"state\\\":\")?;");
        let _ = writeln!(
            out,
            "{indent}aot::write_projected_state(out, &mut ctx.scratch, ctx.root, &[{}])?;",
            keys_lits.join(", ")
        );
    }
    let _ = writeln!(out, "{indent}out.write({})?;", rust_str_lit(&suffix));
}

fn emit_routeless_partial_helpers(
    out: &mut String,
    protocol: &WebUIProtocol,
    analyzed: &AnalyzedProtocol,
) {
    let _ = writeln!(out, "#[allow(dead_code)]\nfn collect_route_chain_for(_entry_id: &str, _request_path: &str, _traverse_child_components: bool) -> (Vec<aot::routes::StaticChainEntry>, Vec<bool>) {{");
    let _ = writeln!(out, "    (Vec::new(), Vec::new())");
    let _ = writeln!(out, "}}\n");

    let _ = writeln!(out, "#[allow(dead_code)]\nfn collect_reachable_for(entry_id: &str, _request_path: &str, _active_lazy_bits: &[u64]) -> Vec<u32> {{");
    let _ = writeln!(out, "    match entry_id {{");
    for entry_id in &analyzed.entry_targets {
        let reachable = webui_handler::aot_runtime::codegen::collect_static_reachable_components(
            protocol, entry_id,
        );
        let idxs: Vec<String> = reachable
            .iter()
            .filter_map(|name| analyzed.component_by_name.get(name))
            .map(|i| format!("{i}u32"))
            .collect();
        let _ = writeln!(
            out,
            "        {} => vec![{}],",
            rust_str_lit(entry_id),
            idxs.join(", ")
        );
    }
    let _ = writeln!(out, "        _ => Vec::new(),");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out, "}}\n");
}
