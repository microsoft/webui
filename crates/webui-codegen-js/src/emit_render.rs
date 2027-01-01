// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Ahead-of-time flat-string JS renderer code generator.
//!
//! Compiles each `WebUIProtocol` fragment list into specialized V8/JSC-friendly
//! JavaScript using:
//! - Static HTML + hydration marker chunk coalescing into single string literals
//! - Direct inlining of single-use, non-recursive `<if>` and `<for>` bodies
//! - Monomorphic property loads on live JS state and loop items (zero `JSON.stringify` crossing)
//! - Monomorphic object-literal prop passing for component callsites
//! - Dense `Uint8Array` bitsets for component inventory and inline style tracking

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt::Write as _;

use webui_protocol::{
    condition_expr, web_ui_fragment::Fragment, ConditionExpr, CssStrategy, PredicateOperand,
    WebUIFragment, WebUIFragmentAttribute, WebUIFragmentComponent, WebUIFragmentIf,
    WebUIFragmentSignal,
};

use crate::analyze::{
    component_prop_name, doctype_prefix_end, fragment_list_has_routes, structural_signal_value,
    AnalyzedProtocol,
};
use crate::expr::{
    emit_condition_expr, emit_resolve_expr, is_object_prototype_key, ConditionDirective,
    ConditionSite, KeyPool, LexicalScope,
};
use crate::i18n::{emit_input_expr, emit_message_expr};
use crate::js_str::{html_escape, is_js_ident, push_js_string, push_prop_access};
use crate::CodegenError;

/// Maximum inline depth for nested `<if>`/`<for>` sub-fragments.
pub(crate) const MAX_INLINE_DEPTH: usize = 12;

/// Maximum concatenated terms in a single `out += ...;` statement.
const MAX_CONCAT_TERMS: usize = 16;

/// Accumulates static HTML chunks and adjacent dynamic JS expressions into
/// compact `out += "static" + expr + "static";` statements.
struct ChunkEmitter {
    pending_static: String,
    terms: Vec<String>,
    indent: usize,
}

impl ChunkEmitter {
    fn new(indent: usize) -> Self {
        Self {
            pending_static: String::new(),
            terms: Vec::new(),
            indent,
        }
    }

    fn push_static(&mut self, text: &str) {
        self.pending_static.push_str(text);
    }

    fn push_expr(&mut self, out: &mut String, expr: String) {
        if !self.pending_static.is_empty() {
            let mut lit = String::with_capacity(self.pending_static.len() + 2);
            push_js_string(&mut lit, &self.pending_static);
            self.pending_static.clear();
            self.terms.push(lit);
        }
        self.terms.push(expr);
        if self.terms.len() >= MAX_CONCAT_TERMS {
            self.flush(out);
        }
    }

    fn flush(&mut self, out: &mut String) {
        if !self.pending_static.is_empty() {
            let mut lit = String::with_capacity(self.pending_static.len() + 2);
            push_js_string(&mut lit, &self.pending_static);
            self.pending_static.clear();
            self.terms.push(lit);
        }
        if self.terms.is_empty() {
            return;
        }
        push_indent(out, self.indent);
        out.push_str("out += ");
        for (i, term) in self.terms.iter().enumerate() {
            if i > 0 {
                out.push_str(" + ");
            }
            out.push_str(term);
        }
        out.push_str(";\n");
        self.terms.clear();
    }
}

fn push_indent(out: &mut String, level: usize) {
    for _ in 0..level {
        out.push_str("  ");
    }
}

/// Emit all AOT fragment render functions, structural hook helpers, and the
/// public `render` / `renderToBytes` exports. Returns the set of fragment IDs
/// emitted as standalone `_fN` functions.
pub(crate) fn emit_renderers<'a>(
    out: &mut String,
    analyzed: &AnalyzedProtocol<'a>,
    keys: &mut KeyPool,
) -> Result<HashSet<&'a str>, CodegenError> {
    emit_shared_render_helpers(out, analyzed);

    let mut emitted: HashSet<&'a str> = HashSet::with_capacity(analyzed.fragment_ids.len());
    let mut needed: BTreeSet<&'a str> = BTreeSet::new();

    // Emit one JS function per non-inlined, non-template-attr-only fragment list.
    for &frag_id in &analyzed.fragment_ids {
        if analyzed.inline_fragments.contains(frag_id)
            || analyzed.template_attr_fragments.contains(frag_id)
        {
            continue;
        }
        if !analyzed.protocol.fragments.contains_key(frag_id) {
            continue;
        }
        emitted.insert(frag_id);
        emit_fragment_function(out, analyzed, frag_id, &mut needed, keys)?;
    }

    // Drain any single-use targets reached through a non-inlined depth-cap edge.
    emit_extra_standalone_fragments(out, analyzed, &mut emitted, &mut needed, keys)?;

    // Emit fragment dispatch map and entry metadata.
    out.push_str("const _FNS = Object.assign(Object.create(null), {");
    let mut first = true;
    for (slot, &frag_id) in analyzed.fragment_ids.iter().enumerate() {
        if !emitted.contains(frag_id) {
            continue;
        }
        if !first {
            out.push(',');
        }
        first = false;
        push_js_string(out, frag_id);
        let _ = write!(out, ":_f{slot}");
    }
    out.push_str("});\n");

    emit_entry_doctype_table(out, analyzed);
    emit_public_render(out, analyzed);
    Ok(emitted)
}

/// Emit standalone `_fN` functions for any fragments referenced by non-inlined
/// fallback edges (from buffered rendering or streaming) that were initially
/// skipped as single-use inline candidates.
pub(crate) fn emit_extra_standalone_fragments<'a>(
    out: &mut String,
    analyzed: &AnalyzedProtocol<'a>,
    emitted: &mut HashSet<&'a str>,
    needed: &mut BTreeSet<&'a str>,
    keys: &mut KeyPool,
) -> Result<(), CodegenError> {
    while let Some(frag_id) = needed.pop_first() {
        if emitted.contains(frag_id) {
            continue;
        }
        if !analyzed.fragment_slots.contains_key(frag_id) {
            return Err(CodegenError::InvalidProtocol(format!(
                "missing fragment `{frag_id}`"
            )));
        }
        emitted.insert(frag_id);
        emit_fragment_function(out, analyzed, frag_id, needed, keys)?;
    }
    Ok(())
}

fn emit_shared_render_helpers(out: &mut String, analyzed: &AnalyzedProtocol<'_>) {
    let comp_bytes = analyzed.component_index.len().div_ceil(8);
    let style_bytes = analyzed.style_resource_index.len().div_ceil(8);
    let _ = writeln!(out, "const _RC_BYTES = {comp_bytes};");
    let _ = writeln!(out, "const _BIS_BYTES = {style_bytes};");

    out.push_str(
        r#"function _encTrimInv(arr) {
  let end = arr.length;
  while (end > 0 && arr[end - 1] === 0) end--;
  let s = "";
  for (let i = 0; i < end; i++) {
    const b = arr[i];
    s += _HEX[b >> 4] + _HEX[b & 15];
  }
  return s;
}
function _getCtxRoutePlan(ctx) {
  if (ctx.routePlan === null) ctx.routePlan = _getRoutePlan(ctx.entryId, ctx.reqPath);
  return ctx.routePlan;
}
function _ensureChain(ctx) {
  if (ctx.chainPlan === null) {
    ctx.chainPlan = (_HAS_ROUTES && _HYDRATION && !ctx.hasLazy)
      ? _getCtxRoutePlan(ctx).chainPlan
      : _collectChainPlan(ctx.entryId, ctx.reqPath);
  }
  return ctx.chainPlan;
}
function _emitActiveRouteStyles(ctx, preloaded) {
  const plan = _ensureChain(ctx);
  let res = "";
  for (let i = 0; i < plan.entries.length; i++) {
    if (plan.docTargets[i]) {
      res += _emitStyleClosure(ctx, plan.entries[i].comp, 0);
    } else if (_CSS_MASK & 1) {
      res += _emitStylePreloads(ctx, plan.entries[i].comp, preloaded);
    }
  }
  return res;
}
function _emitHeadEnd(ctx, s) {
  if (ctx.headEndEmitted) return "";
  ctx.headEndEmitted = true;
  let res = "";
  if (ctx.nonce !== null) res += '<meta name="webui-nonce" content="' + _e(ctx.nonce) + '">';
  if (ctx.ab !== null) res += '<meta name="webui-asset-base" content="' + _e(ctx.ab) + '">';
  if (_RENDER_CSS.length > 0) {
    let t = "<style data-webui-render-policy";
    if (ctx.nonce !== null) t += ' nonce="' + _e(ctx.nonce) + '"';
    res += t + ">" + _RENDER_CSS + "</style>";
  }
  if (_HAS_CLOSURES) {
    res += _emitStyleClosure(ctx, ctx.entryId, 0);
    const preloaded = new Set();
    res += _emitActiveRouteStyles(ctx, preloaded);
    if (_CSS_MASK & 1) {
      if (ctx.reach === null) {
        ctx.reach = (!_HAS_ROUTES && !ctx.hasLazy && _HYDRATION)
          ? _getStaticPlan(ctx.entryId).reach
          : _collectReachable(ctx.entryId, _HAS_ROUTES ? ctx.reqPath : null, ctx.activeLazy, false);
      }
      for (let i = 0; i < ctx.reach.length; i++) {
        const c = _COMP[ctx.reach[i]];
        if (c && c.sh) res += _emitStylePreloads(ctx, ctx.reach[i], preloaded);
      }
    }
  }
  for (let i = 0; i < _MOD_PRELOADS.length; i++) {
    let t = '<link rel="modulepreload" href="' + _MOD_PRELOADS[i] + '"';
    if (ctx.nonce !== null) t += ' nonce="' + _e(ctx.nonce) + '"';
    res += t + ">";
  }
  res += _emitComponentAssetStyles(ctx);
  if (ctx.headInject !== null) res += ctx.headInject;
  if (ctx.inj.he !== null) res += ctx.inj.he;
  return res;
}
function _emitBodyStart(ctx) {
  if (ctx.bodyStartEmitted) return "";
  ctx.bodyStartEmitted = true;
  let res = _emitComponentAssetStyles(ctx);
  if (ctx.inj.bs !== null) res += ctx.inj.bs;
  return res;
}
"#,
    );

    let has_non_style_inlined =
        analyzed.flags.has_style_only_inlined && (analyzed.uses_link || analyzed.uses_module);
    if has_non_style_inlined {
        out.push_str(
            r#"function _addStyleOnlyInlined(ctx, resNames, cssHrefs, styleSpecs, deferredMods) {
  for (let i = 0; i < resNames.length; i++) {
    const tag = resNames[i], c = _COMP[tag];
    if (!c || !c.soi) continue;
    const st = c.cs !== undefined ? c.cs : _CSS_STRAT;
    if (st === 0 && c.href) {
      if (cssHrefs.indexOf(c.href) === -1) cssHrefs.push(c.href);
    } else if (st === 2 && c.muri) {
      if (styleSpecs.indexOf(tag) === -1) styleSpecs.push(tag);
      const idx = _CIDX[tag];
      if ((idx === undefined || !_hasBit(ctx.rc, idx)) && !deferredMods.some((m) => m[0] === tag)) {
        deferredMods.push([tag, c.muri]);
      }
    }
  }
}
"#,
        );
    }

    if analyzed.hydration {
        emit_body_end_hydration_helper(out, analyzed);
    } else {
        out.push_str(
            r#"function _emitBodyEnd(ctx) {
  if (ctx.bodyEndEmitted) return "";
  ctx.bodyEndEmitted = true;
  let res = "";
  if (ctx.bodyInject !== null) res += ctx.bodyInject;
  if (ctx.inj.be !== null) res += ctx.inj.be;
  return res;
}
"#,
        );
    }

    if analyzed.flags.has_routes {
        emit_route_render_helpers(out, analyzed);
    }
}

fn emit_converted_inputs(out: &mut String, analyzed: &AnalyzedProtocol<'_>, prefix: &str) {
    if analyzed.flags.has_message_paths {
        let _ = writeln!(out, "  if (ctx.converted) s = _inputProjection(s, ctx.converted, {prefix}surf, {prefix}reads);");
    }
}

fn emit_body_end_hydration_helper(out: &mut String, analyzed: &AnalyzedProtocol<'_>) {
    out.push_str(
        r#"function _emitBodyEnd(ctx, s) {
  if (ctx.bodyEndEmitted) return "";
  ctx.bodyEndEmitted = true;
  let res = "";
"#,
    );
    if analyzed.flags.has_virtual {
        out.push_str(
            "  if (ctx.vLight) { res += _writeVirtualStyle(ctx, false, ctx.vLight); ctx.vLight = \"\"; }\n",
        );
    }

    let has_non_style_inlined =
        analyzed.flags.has_style_only_inlined && (analyzed.uses_link || analyzed.uses_module);
    if !analyzed.flags.has_routes
        && !analyzed.flags.has_lazy_if
        && !analyzed.flags.has_virtual
        && !has_non_style_inlined
    {
        out.push_str(
            r#"  const plan = _getStaticPlan(ctx.entryId);
  const reach = plan.reach;
  if (_CSS_MASK & 4) {
    for (let i = 0; i < reach.length; i++) res += _emitCssModule(ctx, reach[i]);
  }
  _resolveClientInv(ctx.invOpt);
  const knownStyleInv = _resolveClientInv(ctx.sInvOpt);
  const bisKey = (_CSS_MASK & 2) ? _encTrimInv(ctx.bis) : "";
  let cachedStyles;
  if (knownStyleInv.length > 0) {
    const delta = _collectStyleDelta(plan.styleRoots, knownStyleInv, (_CSS_MASK & 2) ? ctx.bis : null, true);
    let styleInv = "";
    if (_BUILD_ID) {
      const sb = _parseInv(_styleInvHex(delta.resNames));
      _mergeInvBytes(sb, knownStyleInv);
      styleInv = _encTrimInv(sb);
    }
    cachedStyles = { json: delta.json, styleInv };
  } else {
    cachedStyles = plan.stylesByBis[bisKey];
    if (cachedStyles === undefined) {
      const delta = _collectStyleDelta(plan.styleRoots, null, (_CSS_MASK & 2) ? ctx.bis : null, true);
      cachedStyles = { json: delta.json, stylesEsc: _sj(delta.json), styleInv: _styleInvHex(delta.resNames) };
      if (plan.stylesByBisCount < 64) {
        plan.stylesByBis[bisKey] = cachedStyles;
        plan.stylesByBisCount++;
      }
    }
  }
"#,
        );
        emit_converted_inputs(out, analyzed, "plan.");
        out.push_str(
            r#"  const stateJson = _writeSelectedState(s, plan.surf.mode, plan.surf.keys, plan.reads, null, plan.keyPrefixes);
  if (ctx.bw !== null && knownStyleInv.length === 0 && plan.styleSpecsStr === null) {
    if (res.length > 0) _bwStr(ctx.bw, res);
    let pre = '<script type="application/json" id="webui-data"';
    if (ctx.nonce !== null) pre += ' nonce="' + ctx.nonce + '"';
    pre += ">{";
    let w = false;
    if (_BUILD_ID) { pre += '"buildId":' + _jstr(_BUILD_ID) + ',"styleInventory":' + _jstr(cachedStyles.styleInv); w = true; }
    if (ctx.ab !== null) { pre += (w ? ',"assetBase":' : '"assetBase":') + _jstr(ctx.ab); w = true; }
    pre += (w ? ',"componentStyles":' : '"componentStyles":') + cachedStyles.stylesEsc;
    if (plan.cssHrefsStr !== null) pre += ',"css":' + plan.cssHrefsStr;
    if (ctx.nonce !== null) pre += ',"nonce":' + _jstr(ctx.nonce);
    pre += ',"state":';
    _bwStr(ctx.bw, pre);
    _bwStr(ctx.bw, _sj(stateJson));
    _bwBytes(ctx.bw, _getTemplatesSuffixBytes(plan));
    if (ctx.bodyInject !== null) _bwStr(ctx.bw, ctx.bodyInject);
    if (ctx.inj.be !== null) _bwStr(ctx.bw, ctx.inj.be);
    return "";
  }
  const templatesJson = _getTemplatesJson(plan);
  res += '<script type="application/json" id="webui-data"';
  if (ctx.nonce !== null) res += ' nonce="' + ctx.nonce + '"';
  res += ">" + _writeBootstrapJson({
    styleInv: cachedStyles.styleInv,
    ab: ctx.ab,
    docLinkRoot: null,
    declId: null,
    enclosingSpan: null,
    chain: [],
    stylesJson: cachedStyles.json,
    cssHrefs: plan.cssHrefs,
    nonce: ctx.nonce,
    stateRef: null,
    stateDelta: null,
    stateJson,
    styleSpecs: plan.styleSpecs,
    templatesJson,
    virtualSeeds: null,
  }) + "</script>\n";
  if (ctx.bodyInject !== null) res += ctx.bodyInject;
  if (ctx.inj.be !== null) res += ctx.inj.be;
  if (ctx.bw !== null) { _bwStr(ctx.bw, res); return ""; }
  return res;
}
"#,
        );
    } else if analyzed.flags.has_routes
        && !analyzed.flags.has_lazy_if
        && !analyzed.flags.has_virtual
        && !has_non_style_inlined
    {
        out.push_str(
            r#"  const plan = _getCtxRoutePlan(ctx);
  const sh = plan.shared;
  const reach = sh.reach;
  if (_CSS_MASK & 4) {
    for (let i = 0; i < reach.length; i++) res += _emitCssModule(ctx, reach[i]);
  }
  _resolveClientInv(ctx.invOpt);
  const knownStyleInv = _resolveClientInv(ctx.sInvOpt);
  const bisKey = (_CSS_MASK & 2) ? _encTrimInv(ctx.bis) : "";
  let cachedStyles;
  if (knownStyleInv.length > 0) {
    const delta = _collectStyleDelta(sh.styleRoots, knownStyleInv, (_CSS_MASK & 2) ? ctx.bis : null, true);
    let styleInv = "";
    if (_BUILD_ID) {
      const sb = _parseInv(_styleInvHex(delta.resNames));
      _mergeInvBytes(sb, knownStyleInv);
      styleInv = _encTrimInv(sb);
    }
    cachedStyles = { json: delta.json, styleInv };
  } else {
    cachedStyles = sh.stylesByBis[bisKey];
    if (cachedStyles === undefined) {
      const delta = _collectStyleDelta(sh.styleRoots, null, (_CSS_MASK & 2) ? ctx.bis : null, true);
      cachedStyles = { json: delta.json, stylesEsc: _sj(delta.json), styleInv: _styleInvHex(delta.resNames) };
      if (sh.stylesByBisCount < 64) {
        sh.stylesByBis[bisKey] = cachedStyles;
        sh.stylesByBisCount++;
      }
    }
  }
"#,
        );
        emit_converted_inputs(out, analyzed, "sh.");
        out.push_str(
            r#"  const stateJson = _writeSelectedState(s, sh.surf.mode, sh.surf.keys, sh.reads, null, sh.keyPrefixes);
  if (ctx.bw !== null && knownStyleInv.length === 0 && sh.styleSpecsStr === null) {
    if (res.length > 0) _bwStr(ctx.bw, res);
    let pre = '<script type="application/json" id="webui-data"';
    if (ctx.nonce !== null) pre += ' nonce="' + ctx.nonce + '"';
    pre += ">{";
    let w = false;
    if (_BUILD_ID) { pre += '"buildId":' + _jstr(_BUILD_ID) + ',"styleInventory":' + _jstr(cachedStyles.styleInv); w = true; }
    if (ctx.ab !== null) { pre += (w ? ',"assetBase":' : '"assetBase":') + _jstr(ctx.ab); w = true; }
    if (_CSS_MASK & 1) { pre += (w ? ',"documentLinkRoot":' : '"documentLinkRoot":') + _jstr(ctx.entryId); w = true; }
    if (plan.chainStr !== null) { pre += (w ? ',"chain":' : '"chain":') + plan.chainStr; w = true; }
    pre += (w ? ',"componentStyles":' : '"componentStyles":') + cachedStyles.stylesEsc;
    if (sh.cssHrefsStr !== null) pre += ',"css":' + sh.cssHrefsStr;
    if (ctx.nonce !== null) pre += ',"nonce":' + _jstr(ctx.nonce);
    pre += ',"state":';
    _bwStr(ctx.bw, pre);
    _bwStr(ctx.bw, _sj(stateJson));
    _bwBytes(ctx.bw, _getTemplatesSuffixBytes(sh));
    if (ctx.bodyInject !== null) _bwStr(ctx.bw, ctx.bodyInject);
    if (ctx.inj.be !== null) _bwStr(ctx.bw, ctx.inj.be);
    return "";
  }
  const templatesJson = _getTemplatesJson(sh);
  res += '<script type="application/json" id="webui-data"';
  if (ctx.nonce !== null) res += ' nonce="' + ctx.nonce + '"';
  res += ">" + _writeBootstrapJson({
    styleInv: cachedStyles.styleInv,
    ab: ctx.ab,
    docLinkRoot: (_CSS_MASK & 1) ? ctx.entryId : null,
    declId: null,
    enclosingSpan: null,
    chain: plan.chainJson,
    stylesJson: cachedStyles.json,
    cssHrefs: sh.cssHrefs,
    nonce: ctx.nonce,
    stateRef: null,
    stateDelta: null,
    stateJson,
    styleSpecs: sh.styleSpecs,
    templatesJson,
    virtualSeeds: null,
  }) + "</script>\n";
  if (ctx.bodyInject !== null) res += ctx.bodyInject;
  if (ctx.inj.be !== null) res += ctx.inj.be;
  if (ctx.bw !== null) { _bwStr(ctx.bw, res); return ""; }
  return res;
}
"#,
        );
    } else {
        out.push_str(
            r#"  const reach = ctx.reach !== null
    ? ctx.reach
    : _collectReachable(ctx.entryId, _HAS_ROUTES ? ctx.reqPath : null, ctx.activeLazy, false);
  const surf = _collectStateSurface(reach, true);
"#,
        );
        if analyzed.flags.has_hydration_reads {
            out.push_str(
                "  const reads = surf.mode === 1 ? _selectReadPlans(reach, surf.keys, false) : null;\n",
            );
        } else {
            out.push_str("  const reads = null;\n");
        }
        out.push_str(
            r#"  if (_CSS_MASK & 4) {
    for (let i = 0; i < reach.length; i++) res += _emitCssModule(ctx, reach[i]);
  }
  _resolveClientInv(ctx.invOpt);
  const knownStyleInv = _resolveClientInv(ctx.sInvOpt);
  const chainEntries = _ensureChain(ctx).entries;
  const chainJson = new Array(chainEntries.length);
  for (let i = 0; i < chainEntries.length; i++) chainJson[i] = _chainEntryJson(chainEntries[i]);
  const cssHrefs = [];
  const styleSpecs = [];
  if (_CSS_MASK & 5) {
    for (let i = 0; i < reach.length; i++) {
      const c = _COMP[reach[i]];
      if (!c) continue;
      const st = c.cs !== undefined ? c.cs : _CSS_STRAT;
      if (st === 0 && c.href) cssHrefs.push(c.href);
      else if (st === 2 && c.rcss) styleSpecs.push(reach[i]);
    }
  }
  const styleRoots = [ctx.entryId];
  for (let i = 0; i < chainEntries.length; i++) {
    const e = chainEntries[i];
    styleRoots.push(e.comp);
    if (e.pe) styleRoots.push(e.pe);
    if (e.er) styleRoots.push(e.er);
  }
  for (let i = 0; i < reach.length; i++) {
    if (_isStyleRoot(reach[i])) styleRoots.push(reach[i]);
  }
  const styles = _collectStyleDelta(styleRoots, knownStyleInv.length > 0 ? knownStyleInv : null, (_CSS_MASK & 2) ? ctx.bis : null, true);
"#,
        );
        if has_non_style_inlined {
            out.push_str(
                r#"  const defMods = [];
  _addStyleOnlyInlined(ctx, styles.resNames, cssHrefs, styleSpecs, defMods);
  for (let i = 0; i < defMods.length; i++) res += _emitCssModule(ctx, defMods[i][0]);
"#,
            );
        }
        out.push_str(
            r#"  let styleInv = _styleInvHex(styles.resNames);
  if (_BUILD_ID && knownStyleInv.length > 0) {
    const sb = _parseInv(styleInv);
    _mergeInvBytes(sb, knownStyleInv);
    styleInv = _encTrimInv(sb);
  }
  const templatesJson = _buildBootstrapTemplatesJson(reach);
"#,
        );
        emit_converted_inputs(out, analyzed, "");
        out.push_str(
            r#"  const stateJson = _writeSelectedState(s, surf.mode, surf.keys, reads);
  res += '<script type="application/json" id="webui-data"';
  if (ctx.nonce !== null) res += ' nonce="' + ctx.nonce + '"';
  res += ">" + _writeBootstrapJson({
    styleInv,
    ab: ctx.ab,
    docLinkRoot: ((_CSS_MASK & 1) && _HAS_ROUTES) ? ctx.entryId : null,
    declId: null,
    enclosingSpan: null,
    chain: chainJson,
    stylesJson: styles.json,
    cssHrefs,
    nonce: ctx.nonce,
    stateRef: null,
    stateDelta: null,
    stateJson,
    styleSpecs,
    templatesJson,
    virtualSeeds: ctx.vSeeds || null,
  }) + "</script>\n";
  if (ctx.bodyInject !== null) res += ctx.bodyInject;
  if (ctx.inj.be !== null) res += ctx.inj.be;
  if (ctx.bw !== null) { _bwStr(ctx.bw, res); return ""; }
  return res;
}
"#,
        );
    }
}

fn emit_route_render_helpers(out: &mut String, analyzed: &AnalyzedProtocol<'_>) {
    if analyzed.flags.has_boundaries {
        out.push_str(
            r#"function _routeFlush(ctx, s) {
  if (s.length === 0) return;
  if (ctx.bw !== null) _bwStr(ctx.bw, s);
  else _strPut(ctx, s);
}
function _routeCanFlush(ctx) {
  return ctx.bw !== null || (ctx.str !== null && !ctx.str.captureStr && !ctx.str.openActive);
}
"#,
        );
    } else {
        out.push_str(
            r#"function _routeFlush(ctx, s) {
  if (s.length > 0) _bwStr(ctx.bw, s);
}
function _routeCanFlush(ctx) {
  return ctx.bw !== null;
}
"#,
        );
    }
    out.push_str(
        r#"function _renderGeneratedComponent(ctx, s, _so, tag, allowBufferedStyleSource) {
  if (ctx.zstr) {
    throw new Error("component host has no boundary or generated component span that can activate it: " + tag);
  }
  const c = _COMP[tag];
  if (ctx.str !== null) {
    _strConsumeGenRoot(ctx.str, tag);
    _strRecordTag(ctx.str, tag);
  }
  let savedBss = ctx.bss;
  if (ctx.str === null && !allowBufferedStyleSource && (_CSS_MASK & 2) && ctx.bss) ctx.bss = false;
  let savedStrBss = false;
  if (ctx.str !== null && (_CSS_MASK & 2) && ctx.str.styleSrcScope) {
    ctx.str.styleSrcScope = false;
    savedStrBss = true;
  }
  let res = "";
  const idx = _CIDX[tag];
  if (_CSS_MASK & 4) res += _emitCssModule(ctx, tag);
  if (idx !== undefined) ctx.rc[idx >> 3] |= (1 << (idx & 7));
  const owns = _HAS_CLOSURES && !!(c && c.sh);
  if (owns) ctx.ssr.push({ tag, routed: [] });
  const fn = _FNS[tag];
  if (!fn) throw new Error("Missing fragment: " + tag);
  if (_routeCanFlush(ctx)) {
    if (res.length > 0) { _routeFlush(ctx, res); res = ""; }
    const sub = fn(ctx, s, _so, null, null);
    if (sub.length > 0) _routeFlush(ctx, sub);
  } else {
    res += fn(ctx, s, _so, null, null);
  }
  if (owns) ctx.ssr.pop();
  if (savedStrBss) ctx.str.styleSrcScope = true;
  ctx.bss = savedBss;
  return res;
}
function _renderRoute(ctx, s, _so, r, best) {
  const isMatched = best !== null && best.r === r;
  let res = '<webui-route path="' + r.p + '"';
  if (r.f) res += ' component="' + r.f + '"';
  if (r.ex) res += " exact";
  res += _routeNavAttrs(r);
  if (!isMatched) {
    res += ' style="display:none"></webui-route>';
    if (_routeCanFlush(ctx)) { _routeFlush(ctx, res); return ""; }
    return res;
  }
  const ri = ctx.routeChainIdx++;
  res += ' data-ri="' + ri + '" active>';
  const savedBase = ctx.routeBase;
  ctx.routeBase = _computeBase(ctx.reqPath, best.m.consumed);
  const savedChildren = ctx.routeChildren;
  ctx.routeChildren = r.ch;
  const savedBss = ctx.bss;
  ctx.bss = ctx.bss && r.ss;
  if (r.cf) {
    const cfFn = _FNS[r.cf];
    if (!cfFn) throw new Error("Missing fragment: " + r.cf);
    if (_routeCanFlush(ctx)) {
      if (res.length > 0) { _routeFlush(ctx, res); res = ""; }
      const sub = cfFn(ctx, s, _so, null, null);
      if (sub.length > 0) _routeFlush(ctx, sub);
    } else {
      res += cfFn(ctx, s, _so, null, null);
    }
  }
  if (r.f) {
    const comp = _COMP[r.f];
    if (!(_HAS_CLOSURES && comp && comp.sh)) res += _emitStyleClosure(ctx, r.f, 1);
    res += "<" + r.f;
    if (comp && comp.inter) res += " data-webui-interaction";
    if (ctx.str !== null) res += _strPrepGenRootStr(ctx, r.f);
    res += ">";
    if (_routeCanFlush(ctx)) {
      if (res.length > 0) { _routeFlush(ctx, res); res = ""; }
      _renderGeneratedComponent(ctx, s, _so, r.f, r.ss);
    } else {
      res += _renderGeneratedComponent(ctx, s, _so, r.f, r.ss);
    }
    res += "</" + r.f + ">";
  }
  ctx.bss = savedBss;
  ctx.routeBase = savedBase;
  ctx.routeChildren = savedChildren;
  res += "</webui-route>";
  if (_routeCanFlush(ctx)) { _routeFlush(ctx, res); return ""; }
  return res;
}
function _renderOutlet(ctx, s, _so, outletStyleSource) {
  const children = ctx.routeChildren;
  ctx.routeChildren = [];
  if (!children || children.length === 0) return "";
  const best = _bestRoute(children, ctx.reqPath, ctx.routeBase);
  if (best === null) {
    const h = _hiddenRoutes(children, 0, children.length);
    if (_routeCanFlush(ctx)) { if (h.length > 0) _routeFlush(ctx, h); return ""; }
    return h;
  }
  let res = _hiddenRoutes(children, 0, best.idx);
  const mc = best.r;
  if (mc.f) {
    const savedBase = ctx.routeBase;
    if (best.m.consumed > 0) ctx.routeBase = _computeBase(ctx.reqPath, best.m.consumed);
    ctx.routeChildren = mc.ch;
    const ri = ctx.routeChainIdx++;
    res += '<webui-route path="' + mc.p + '" component="' + mc.f + '"';
    if (mc.ex) res += " exact";
    res += _routeNavAttrs(mc) + ' data-ri="' + ri + '" active>';
    const allowBss = outletStyleSource && mc.ss;
    const savedBss = ctx.bss;
    ctx.bss = ctx.bss && allowBss;
    const comp = _COMP[mc.f];
    if (!(_HAS_CLOSURES && comp && comp.sh)) res += _emitStyleClosure(ctx, mc.f, 1);
    if (mc.cf) {
      const cfFn = _FNS[mc.cf];
      if (!cfFn) throw new Error("Missing fragment: " + mc.cf);
      if (_routeCanFlush(ctx)) {
        if (res.length > 0) { _routeFlush(ctx, res); res = ""; }
        const sub = cfFn(ctx, s, _so, null, null);
        if (sub.length > 0) _routeFlush(ctx, sub);
      } else {
        res += cfFn(ctx, s, _so, null, null);
      }
    }
    res += "<" + mc.f;
    if (comp && comp.inter) res += " data-webui-interaction";
    if (ctx.str !== null) res += _strPrepGenRootStr(ctx, mc.f);
    res += ">";
    if (_routeCanFlush(ctx)) {
      if (res.length > 0) { _routeFlush(ctx, res); res = ""; }
      _renderGeneratedComponent(ctx, s, _so, mc.f, allowBss);
    } else {
      res += _renderGeneratedComponent(ctx, s, _so, mc.f, allowBss);
    }
    ctx.bss = savedBss;
    res += "</" + mc.f + "></webui-route>";
    ctx.routeBase = savedBase;
    ctx.routeChildren = [];
  }
  res += _hiddenRoutes(children, best.idx + 1, children.length);
  if (_routeCanFlush(ctx)) { if (res.length > 0) _routeFlush(ctx, res); return ""; }
  return res;
}
"#,
    );
}

enum EmitFrame<'a> {
    Slice {
        frag_id: &'a str,
        fragments: &'a [WebUIFragment],
        index: usize,
        route_counter: usize,
        depth: usize,
        has_routes: bool,
    },
    EndIf {
        if_id: &'a str,
    },
    EndFor {
        for_id: &'a str,
    },
}

struct RenderEmitter<'a, 'b> {
    out: &'b mut String,
    analyzed: &'b AnalyzedProtocol<'a>,
    keys: &'b mut KeyPool,
    chunks: ChunkEmitter,
    temp_id: usize,
    hydration: bool,
    is_flushing: bool,
}

impl<'a, 'b> RenderEmitter<'a, 'b> {
    fn new(
        out: &'b mut String,
        analyzed: &'b AnalyzedProtocol<'a>,
        keys: &'b mut KeyPool,
        hydration: bool,
        is_flushing: bool,
    ) -> Self {
        Self {
            out,
            analyzed,
            keys,
            chunks: ChunkEmitter::new(1),
            temp_id: 0,
            hydration,
            is_flushing,
        }
    }

    fn next_id(&mut self) -> usize {
        let id = self.temp_id;
        self.temp_id += 1;
        id
    }

    fn emit_bw_flush(&mut self) {
        if !self.is_flushing {
            return;
        }
        self.chunks.flush(self.out);
        push_indent(self.out, self.chunks.indent);
        if self.analyzed.flags.has_boundaries {
            self.out.push_str(
                "if (out.length > 0) { if (ctx.bw !== null) { _bwStr(ctx.bw, out); out = \"\"; } else if (_st !== null && !_st.captureStr && !_st.openActive) { _strPut(ctx, out); out = \"\"; } }\n",
            );
        } else {
            self.out.push_str(
                "if (ctx.bw !== null && out.length > 0) { _bwStr(ctx.bw, out); out = \"\"; }\n",
            );
        }
    }

    fn emit_bw_loop_flush(&mut self) {
        push_indent(self.out, self.chunks.indent);
        if self.analyzed.flags.has_boundaries {
            self.out.push_str(
                "if (out.length >= 1024) { if (ctx.bw !== null) { _bwStr(ctx.bw, out); out = \"\"; } else if (_st !== null && !_st.captureStr && !_st.openActive) { _strPut(ctx, out); out = \"\"; } }\n",
            );
        } else {
            self.out.push_str(
                "if (ctx.bw !== null && out.length >= 1024) { _bwStr(ctx.bw, out); out = \"\"; }\n",
            );
        }
    }
}

/// Collect component-local root names accessed via dotted paths (`root.prop`)
/// at least twice in `fragments` (and its inlined sub-fragments) so `_fN` can
/// hoist `const _r0 = _lo ? loc.<root> : undefined;` once at function entry.
fn collect_hoisted_local_roots<'a>(
    analyzed: &AnalyzedProtocol<'a>,
    fragments: &'a [WebUIFragment],
) -> Vec<&'a str> {
    let mut counts: BTreeMap<&'a str, usize> = BTreeMap::new();
    let mut loop_shadowed: HashSet<&'a str> = HashSet::new();
    let mut stack: Vec<(&'a [WebUIFragment], usize)> = vec![(fragments, 0)];

    let record_path = |path: &'a str, counts: &mut BTreeMap<&'a str, usize>| {
        if let Some((first, _rest)) = path.split_once('.') {
            if !first.is_empty() && first != "length" && !is_object_prototype_key(first) {
                *counts.entry(first).or_insert(0) += 1;
            }
        }
    };

    let record_cond = |cond: &'a ConditionExpr, counts: &mut BTreeMap<&'a str, usize>| {
        let mut cstack = vec![cond];
        while let Some(node) = cstack.pop() {
            match node.expr.as_ref() {
                Some(condition_expr::Expr::Identifier(id)) => record_path(&id.value, counts),
                Some(condition_expr::Expr::Predicate(pred)) => {
                    record_path(&pred.left, counts);
                    if let PredicateOperand::Path(p) = PredicateOperand::classify(&pred.right) {
                        record_path(p, counts);
                    }
                }
                Some(condition_expr::Expr::Not(n)) => {
                    if let Some(inner) = n.condition.as_deref() {
                        cstack.push(inner);
                    }
                }
                Some(condition_expr::Expr::Compound(c)) => {
                    if let Some(l) = c.left.as_deref() {
                        cstack.push(l);
                    }
                    if let Some(r) = c.right.as_deref() {
                        cstack.push(r);
                    }
                }
                None => {}
            }
        }
    };

    while let Some((frags, depth)) = stack.pop() {
        for item in frags {
            match item.fragment.as_ref() {
                Some(Fragment::Signal(sig)) if structural_signal_value(sig).is_none() => {
                    record_path(&sig.value, &mut counts);
                }
                Some(Fragment::Message(msg)) => {
                    for path in msg.paths() {
                        record_path(path, &mut counts);
                    }
                }
                Some(Fragment::Attribute(attr)) => {
                    if let Some(cond) = attr.condition_tree.as_ref() {
                        record_cond(cond, &mut counts);
                    } else if !attr.template.is_empty() {
                        if let Some(tlist) = analyzed.protocol.fragments.get(&attr.template) {
                            for tf in &tlist.fragments {
                                match tf.fragment.as_ref() {
                                    Some(Fragment::Signal(sig)) => {
                                        record_path(&sig.value, &mut counts);
                                    }
                                    Some(Fragment::Message(msg)) => {
                                        for path in msg.paths() {
                                            record_path(path, &mut counts);
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                    } else if !attr.raw_value && !attr.value.is_empty() {
                        record_path(&attr.value, &mut counts);
                    }
                }
                Some(Fragment::IfCond(ic)) => {
                    if let Some(cond) = ic.condition.as_ref() {
                        record_cond(cond, &mut counts);
                    }
                    if depth < MAX_INLINE_DEPTH
                        && analyzed.inline_fragments.contains(ic.fragment_id.as_str())
                    {
                        if let Some(body) = analyzed.protocol.fragments.get(&ic.fragment_id) {
                            stack.push((&body.fragments, depth + 1));
                        }
                    }
                }
                Some(Fragment::ForLoop(fl)) => {
                    record_path(&fl.collection, &mut counts);
                    loop_shadowed.insert(fl.item.as_str());
                    if depth < MAX_INLINE_DEPTH
                        && fl.virtual_config.is_none()
                        && analyzed.inline_fragments.contains(fl.fragment_id.as_str())
                    {
                        if let Some(body) = analyzed.protocol.fragments.get(&fl.fragment_id) {
                            stack.push((&body.fragments, depth + 1));
                        }
                    }
                }
                _ => {}
            }
        }
    }

    counts
        .into_iter()
        .filter(|&(k, c)| c >= 2 && !loop_shadowed.contains(k))
        .map(|(k, _)| k)
        .collect()
}

fn emit_fragment_function<'a>(
    out: &mut String,
    analyzed: &AnalyzedProtocol<'a>,
    frag_id: &'a str,
    needed: &mut BTreeSet<&'a str>,
    keys: &mut KeyPool,
) -> Result<(), CodegenError> {
    let Some(list) = analyzed.protocol.fragments.get(frag_id) else {
        return Ok(());
    };
    let Some(&slot) = analyzed.fragment_slots.get(frag_id) else {
        return Ok(());
    };
    let fragments = list.fragments.as_slice();
    let is_component = analyzed.components.contains_key(frag_id);
    let is_entry = frag_id == analyzed.default_entry;
    let has_routes = fragment_list_has_routes(fragments);
    let is_flushing = analyzed.bw_flushing_fragments.contains(frag_id);

    let mut scope = if is_entry && !is_component {
        LexicalScope::entry()
    } else if is_component {
        LexicalScope::component()
    } else {
        LexicalScope::dynamic_fragment()
    };

    let _ = writeln!(out, "function _f{slot}(ctx, s, _so, loc, lp) {{");
    if analyzed.flags.has_boundaries {
        out.push_str("  const _st = ctx.str;\n");
    }
    if scope.has_locals {
        out.push_str("  const _lo = loc !== null;\n");
    }
    if is_component {
        let roots = collect_hoisted_local_roots(analyzed, fragments);
        for (ri, root) in roots.into_iter().enumerate() {
            let val_var = format!("_r{ri}");
            let obj_var = format!("_r{ri}o");
            let _ = write!(out, "  const {val_var} = _lo ? ");
            push_prop_access(out, "loc", root);
            out.push_str(" : undefined;\n");
            let _ = writeln!(
                out,
                "  const {obj_var} = {val_var} !== undefined && {val_var} !== _ABS && {val_var} !== null && typeof {val_var} === \"object\" && !Array.isArray({val_var}) && ((_lv = Object.getPrototypeOf({val_var})) === Object.prototype || _lv === null);"
            );
            scope.hoisted_locals.push((root, val_var, obj_var));
        }
    }
    out.push_str("  let out = \"\";\n");
    if has_routes {
        out.push_str("  const _br = _bestRoute(_FGRAPH[");
        push_js_string(out, frag_id);
        out.push_str("].r, ctx.reqPath, ctx.routeBase);\n");
    }

    let emit_hydration = analyzed.hydration && !analyzed.plain_ssr_fragments.contains(frag_id);
    let mut em = RenderEmitter::new(out, analyzed, keys, emit_hydration, is_flushing);
    let mut open_attr_start = false;
    let mut stack = vec![EmitFrame::Slice {
        frag_id,
        fragments,
        index: 0,
        route_counter: 0,
        depth: 0,
        has_routes,
    }];

    while let Some(frame) = stack.pop() {
        match frame {
            EmitFrame::EndIf { if_id } => {
                em.chunks.flush(em.out);
                em.chunks.indent -= 1;
                push_indent(em.out, em.chunks.indent);
                em.out.push_str("}\n");
                if em.hydration {
                    let _ = if_id;
                    em.chunks.push_static("<!--/wc-->");
                }
            }
            EmitFrame::EndFor { for_id } => {
                em.chunks.flush(em.out);
                if em.is_flushing && analyzed.bw_flush_loops.contains(for_id) {
                    em.emit_bw_loop_flush();
                }
                em.chunks.indent -= 1;
                push_indent(em.out, em.chunks.indent);
                em.out.push_str("}\n");
                scope.pop_loop();
                if em.hydration {
                    em.chunks.push_static("<!--/wr-->");
                }
            }
            EmitFrame::Slice {
                frag_id: cur_id,
                fragments: frags,
                index,
                mut route_counter,
                depth,
                has_routes: cur_has_routes,
            } => {
                let mut i = index;
                while i < frags.len() {
                    let item = &frags[i];
                    match item.fragment.as_ref() {
                        Some(Fragment::Raw(raw)) => {
                            em.chunks.push_static(&raw.value);
                            i += 1;
                        }
                        Some(Fragment::Signal(sig)) => {
                            if analyzed.flags.has_boundaries
                                && !open_attr_start
                                && i + 2 < frags.len()
                            {
                                if let (
                                    Some(tag),
                                    Some(Fragment::Raw(gt)),
                                    Some(Fragment::Component(comp)),
                                ) = (
                                    structural_signal_value(sig)
                                        .and_then(|v| v.strip_prefix("streaming_root:")),
                                    frags[i + 1].fragment.as_ref(),
                                    frags[i + 2].fragment.as_ref(),
                                ) {
                                    if gt.value == ">" && comp.fragment_id == tag {
                                        let bit = analyzed.component_index.get(tag).copied();
                                        let mut expr = String::with_capacity(64);
                                        if let Some(idx) = bit {
                                            expr.push_str("(_st!==null?_strFastRoot(_st,");
                                            push_js_string(&mut expr, tag);
                                            let _ = write!(
                                                expr,
                                                ",{},{})",
                                                idx >> 3,
                                                1u32 << (idx & 7)
                                            );
                                            expr.push_str(":\"\")");
                                        } else {
                                            expr.push_str("(_st!==null?_strFastRootAny(_st,");
                                            push_js_string(&mut expr, tag);
                                            expr.push_str("):\"\")");
                                        }
                                        em.chunks.push_expr(em.out, expr);
                                        em.chunks.push_static(">");
                                        em.emit_component(comp, None, true)?;
                                        i += 3;
                                        continue;
                                    }
                                }
                            }
                            em.emit_signal(sig, &scope);
                            i += 1;
                        }
                        Some(Fragment::Message(msg)) => {
                            em.chunks
                                .push_expr(em.out, emit_message_expr(msg, &scope, em.keys, true));
                            i += 1;
                        }
                        Some(Fragment::Attribute(attr)) => {
                            if attr.attr_start {
                                if let Some(comp_idx) = find_straight_line_component(frags, i) {
                                    em.emit_monomorphic_component_call(
                                        cur_id,
                                        &frags[i..=comp_idx],
                                        &scope,
                                    )?;
                                    i = comp_idx + 1;
                                    continue;
                                }
                                open_attr_start = true;
                            }
                            em.emit_attribute(cur_id, attr, &scope, open_attr_start)?;
                            i += 1;
                        }
                        Some(Fragment::Component(comp)) => {
                            open_attr_start = false;
                            em.emit_component(comp, None, false)?;
                            i += 1;
                        }
                        Some(Fragment::IfCond(if_cond)) => {
                            let cond_expr = emit_if_condition(
                                analyzed.protocol,
                                cur_id,
                                if_cond,
                                &scope,
                                em.keys,
                            )?;
                            if em.hydration {
                                em.chunks.push_static("<!--wc-->");
                            }
                            let inline_body = if depth < MAX_INLINE_DEPTH
                                && analyzed
                                    .inline_fragments
                                    .contains(if_cond.fragment_id.as_str())
                            {
                                analyzed.protocol.fragments.get(&if_cond.fragment_id)
                            } else {
                                None
                            };
                            em.chunks.flush(em.out);
                            push_indent(em.out, em.chunks.indent);
                            let _ = writeln!(em.out, "if ({cond_expr}) {{");
                            em.chunks.indent += 1;
                            if if_cond.lazy {
                                em.chunks.flush(em.out);
                                push_indent(em.out, em.chunks.indent);
                                em.out.push_str("out += _emitStyleClosure(ctx, ");
                                push_js_string(em.out, &if_cond.fragment_id);
                                em.out.push_str(", 2);\n");
                                push_indent(em.out, em.chunks.indent);
                                em.out
                                    .push_str("if (ctx.str !== null) _strRecordTag(ctx.str, ");
                                push_js_string(em.out, &if_cond.fragment_id);
                                em.out.push_str(");\n");
                            }
                            if let Some(body) = inline_body {
                                stack.push(EmitFrame::Slice {
                                    frag_id: cur_id,
                                    fragments: frags,
                                    index: i + 1,
                                    route_counter,
                                    depth,
                                    has_routes: cur_has_routes,
                                });
                                stack.push(EmitFrame::EndIf {
                                    if_id: &if_cond.fragment_id,
                                });
                                stack.push(EmitFrame::Slice {
                                    frag_id: &if_cond.fragment_id,
                                    fragments: &body.fragments,
                                    index: 0,
                                    route_counter: 0,
                                    depth: depth + 1,
                                    has_routes: fragment_list_has_routes(&body.fragments),
                                });
                                break;
                            }
                            let target_slot = analyzed
                                .fragment_slots
                                .get(if_cond.fragment_id.as_str())
                                .copied()
                                .ok_or_else(|| {
                                    CodegenError::InvalidProtocol(format!(
                                        "missing if target fragment `{}`",
                                        if_cond.fragment_id
                                    ))
                                })?;
                            needed.insert(if_cond.fragment_id.as_str());
                            if analyzed
                                .bw_flushing_fragments
                                .contains(if_cond.fragment_id.as_str())
                            {
                                em.emit_bw_flush();
                            }
                            let lp_arg = build_dynamic_loop_arg(&scope);
                            push_indent(em.out, em.chunks.indent);
                            let loc_arg = if scope.has_locals { "loc" } else { "null" };
                            let _ = writeln!(
                                em.out,
                                "out += _f{target_slot}(ctx, s, _so, {loc_arg}, {lp_arg});"
                            );
                            em.chunks.indent -= 1;
                            push_indent(em.out, em.chunks.indent);
                            em.out.push_str("}\n");
                            if em.hydration {
                                em.chunks.push_static("<!--/wc-->");
                            }
                            i += 1;
                        }
                        Some(Fragment::ForLoop(for_loop)) => {
                            let collection_expr = if analyzed.flags.has_message_paths {
                                emit_input_expr(&for_loop.collection, &scope, em.keys)
                            } else {
                                emit_resolve_expr(&for_loop.collection, &scope, em.keys)
                            };
                            if em.hydration {
                                em.chunks.push_static("<!--wr-->");
                            }
                            let inline_body = if depth < MAX_INLINE_DEPTH
                                && for_loop.virtual_config.is_none()
                                && analyzed
                                    .inline_fragments
                                    .contains(for_loop.fragment_id.as_str())
                            {
                                analyzed.protocol.fragments.get(&for_loop.fragment_id)
                            } else {
                                None
                            };
                            em.chunks.flush(em.out);
                            let tid = em.next_id();
                            let arr_var = format!("_a{tid}");
                            let idx_var = format!("_i{tid}");
                            let val_var = format!("_l{tid}");
                            let obj_var = format!("_lo{tid}");

                            push_indent(em.out, em.chunks.indent);
                            let _ = write!(em.out, "const {arr_var} = _arr({collection_expr}, ");
                            push_js_string(em.out, &for_loop.collection);
                            em.out.push_str(");\n");
                            push_indent(em.out, em.chunks.indent);
                            let _ = writeln!(
                                em.out,
                                "if ({arr_var} !== null) for (let {idx_var} = 0; {idx_var} < {arr_var}.length; {idx_var}++) {{"
                            );
                            em.chunks.indent += 1;
                            push_indent(em.out, em.chunks.indent);
                            if analyzed.flags.has_message_paths {
                                let _ = writeln!(em.out, "const {val_var} = _inputValue(ctx,{arr_var},{idx_var},{arr_var}[{idx_var}]);");
                            } else {
                                let _ = writeln!(em.out, "const {val_var} = {arr_var}[{idx_var}];");
                            }
                            if em.hydration {
                                em.chunks.push_static("<!--wi-->");
                            }

                            if let Some(body) = inline_body {
                                push_indent(em.out, em.chunks.indent);
                                let _ = writeln!(
                                    em.out,
                                    "const {obj_var} = {val_var} !== null && typeof {val_var} === \"object\" && !Array.isArray({val_var}) && ((_lv = Object.getPrototypeOf({val_var})) === Object.prototype || _lv === null);"
                                );
                                scope.push_loop(&for_loop.item, val_var, obj_var);
                                stack.push(EmitFrame::Slice {
                                    frag_id: cur_id,
                                    fragments: frags,
                                    index: i + 1,
                                    route_counter,
                                    depth,
                                    has_routes: cur_has_routes,
                                });
                                stack.push(EmitFrame::EndFor {
                                    for_id: &for_loop.fragment_id,
                                });
                                stack.push(EmitFrame::Slice {
                                    frag_id: &for_loop.fragment_id,
                                    fragments: &body.fragments,
                                    index: 0,
                                    route_counter: 0,
                                    depth: depth + 1,
                                    has_routes: fragment_list_has_routes(&body.fragments),
                                });
                                break;
                            }

                            let target_slot = analyzed
                                .fragment_slots
                                .get(for_loop.fragment_id.as_str())
                                .copied()
                                .ok_or_else(|| {
                                    CodegenError::InvalidProtocol(format!(
                                        "missing for target fragment `{}`",
                                        for_loop.fragment_id
                                    ))
                                })?;
                            needed.insert(for_loop.fragment_id.as_str());
                            let outer_lp = build_dynamic_loop_arg(&scope);
                            let loc_arg = if scope.has_locals { "loc" } else { "null" };
                            if analyzed
                                .bw_flushing_fragments
                                .contains(for_loop.fragment_id.as_str())
                            {
                                em.emit_bw_flush();
                            } else {
                                em.chunks.flush(em.out);
                            }
                            push_indent(em.out, em.chunks.indent);
                            let _ = write!(
                                em.out,
                                "out += _f{target_slot}(ctx, s, _so, {loc_arg}, {{n:"
                            );
                            push_js_string(em.out, &for_loop.item);
                            let _ = writeln!(em.out, ",v:{val_var},p:{outer_lp}}});");
                            if em.is_flushing
                                && analyzed
                                    .bw_flush_loops
                                    .contains(for_loop.fragment_id.as_str())
                            {
                                em.emit_bw_loop_flush();
                            }
                            em.chunks.indent -= 1;
                            push_indent(em.out, em.chunks.indent);
                            em.out.push_str("}\n");
                            if em.hydration {
                                em.chunks.push_static("<!--/wr-->");
                            }
                            i += 1;
                        }
                        Some(Fragment::Route(_)) => {
                            let ri = route_counter;
                            route_counter += 1;
                            em.emit_bw_flush();
                            push_indent(em.out, em.chunks.indent);
                            em.out.push_str("out += _renderRoute(ctx, s, _so, _FGRAPH[");
                            push_js_string(em.out, cur_id);
                            let _ = writeln!(em.out, "].r[{ri}], _br);");
                            i += 1;
                        }
                        Some(Fragment::Outlet(outlet)) => {
                            em.emit_bw_flush();
                            push_indent(em.out, em.chunks.indent);
                            let _ = writeln!(
                                em.out,
                                "out += _renderOutlet(ctx, s, _so, {});",
                                outlet.streaming_style_source
                            );
                            i += 1;
                        }
                        Some(Fragment::Plugin(_))
                        | Some(Fragment::Boundary(_))
                        | Some(Fragment::BoundaryEnd(_))
                        | None => {
                            i += 1;
                        }
                    }
                }
            }
        }
    }

    em.chunks.flush(em.out);
    if em.is_flushing {
        if analyzed.flags.has_boundaries {
            em.out.push_str(
                "  if (ctx.bw !== null) { if (out.length > 0) _bwStr(ctx.bw, out); return \"\"; }\n  if (_st !== null && !_st.captureStr && !_st.openActive) { if (out.length > 0) _strPut(ctx, out); return \"\"; }\n",
            );
        } else {
            em.out.push_str(
                "  if (ctx.bw !== null) { if (out.length > 0) _bwStr(ctx.bw, out); return \"\"; }\n",
            );
        }
    }
    em.out.push_str("  return out;\n}\n");
    Ok(())
}

/// Detect a straight-line component callsite starting at `attr_start`:
/// `[Attribute(attr_start), Attribute*, (Signal(streaming_root) | Raw(">") | Raw("/>"))*, Component]`.
fn find_straight_line_component(fragments: &[WebUIFragment], start: usize) -> Option<usize> {
    let mut i = start;
    while i < fragments.len() {
        match fragments[i].fragment.as_ref() {
            Some(Fragment::Attribute(a)) => {
                if i > start && a.attr_start {
                    return None;
                }
                i += 1;
            }
            Some(Fragment::Raw(_)) | Some(Fragment::Plugin(_)) => i += 1,
            Some(Fragment::Signal(s))
                if structural_signal_value(s).is_some_and(|v| v.starts_with("streaming_root:")) =>
            {
                i += 1;
            }
            Some(Fragment::Component(_)) => return Some(i),
            _ => return None,
        }
    }
    None
}

impl RenderEmitter<'_, '_> {
    /// Emit a component callsite with batched variable evaluation, a single
    /// coalesced HTML attribute write, and a monomorphic JS object literal for
    /// its props.
    fn emit_monomorphic_component_call(
        &mut self,
        frag_id: &str,
        slice: &[WebUIFragment],
        scope: &LexicalScope<'_>,
    ) -> Result<(), CodegenError> {
        let Some(Some(Fragment::Component(comp))) = slice.last().map(|f| f.fragment.as_ref())
        else {
            return Err(CodegenError::InvalidProtocol(
                "expected component at end of callsite slice".to_owned(),
            ));
        };

        enum CallHtml {
            Static(String),
            Expr(String),
            StreamingRoot(String),
        }

        // Pass 1: hoist all captured attribute evaluations so Pass 2 emits all
        // HTML chunks in one uninterrupted coalesced `out += ...` expression!
        let mut decls: Vec<String> = Vec::new();
        let mut html_items: Vec<CallHtml> = Vec::new();
        let mut props: Vec<(String, String)> = Vec::new();

        for frag in &slice[..slice.len() - 1] {
            match frag.fragment.as_ref() {
                Some(Fragment::Raw(raw)) => html_items.push(CallHtml::Static(raw.value.clone())),
                Some(Fragment::Signal(sig)) => {
                    if let Some(tag) =
                        structural_signal_value(sig).and_then(|s| s.strip_prefix("streaming_root:"))
                    {
                        if self.analyzed.flags.has_boundaries {
                            html_items.push(CallHtml::StreamingRoot(tag.to_owned()));
                        }
                    }
                }
                Some(Fragment::Attribute(attr)) => {
                    let capture = !attr.attr_skip;
                    if let Some(cond) = attr.condition_tree.as_ref() {
                        let cond_expr = emit_condition_expr(
                            cond,
                            scope,
                            ConditionSite {
                                protocol: self.analyzed.protocol,
                                frag_id,
                                directive: ConditionDirective::BooleanAttr(&attr.name),
                            },
                            self.keys,
                        )?;
                        let mut attr_lit = String::with_capacity(attr.name.len() + 4);
                        push_js_string(&mut attr_lit, &format!(" {}", attr.name));
                        if capture {
                            let bvar = format!("_b{}", self.next_id());
                            decls.push(format!("const {bvar} = {cond_expr};"));
                            html_items.push(CallHtml::Expr(format!("({bvar}?{attr_lit}:\"\")")));
                            upsert_prop(&mut props, component_prop_name(attr), bvar);
                        } else {
                            html_items
                                .push(CallHtml::Expr(format!("(({cond_expr})?{attr_lit}:\"\")")));
                        }
                    } else if !attr.template.is_empty() {
                        let raw_expr = emit_template_attr_expr(
                            self.analyzed,
                            &attr.template,
                            scope,
                            self.keys,
                        )?;
                        if capture {
                            let tvar = format!("_t{}", self.next_id());
                            decls.push(format!("const {tvar} = {raw_expr};"));
                            html_items.push(CallHtml::Static(format!(" {}=\"", attr.name)));
                            html_items.push(CallHtml::Expr(format!("_e({tvar})")));
                            html_items.push(CallHtml::Static("\"".to_owned()));
                            upsert_prop(&mut props, component_prop_name(attr), tvar);
                        } else {
                            html_items.push(CallHtml::Static(format!(" {}=\"", attr.name)));
                            html_items.push(CallHtml::Expr(format!("_e({raw_expr})")));
                            html_items.push(CallHtml::Static("\"".to_owned()));
                        }
                    } else if attr.raw_value {
                        html_items.push(CallHtml::Static(format!(
                            " {}=\"{}\"",
                            attr.name,
                            html_escape(&attr.value)
                        )));
                        if capture {
                            let mut lit = String::with_capacity(attr.value.len() + 2);
                            push_js_string(&mut lit, &attr.value);
                            upsert_prop(&mut props, component_prop_name(attr), lit);
                        }
                    } else if !attr.value.is_empty() {
                        let resolved = if capture && self.analyzed.flags.has_message_paths {
                            emit_input_expr(&attr.value, scope, self.keys)
                        } else {
                            emit_resolve_expr(&attr.value, scope, self.keys)
                        };
                        if attr.complex {
                            if capture {
                                let vvar = format!("_v{}", self.next_id());
                                decls.push(format!("const {vvar} = {resolved};"));
                                upsert_prop(
                                    &mut props,
                                    component_prop_name(attr),
                                    format!("({vvar}===undefined?_ABS:{vvar})"),
                                );
                            }
                        } else if capture {
                            let vvar = format!("_v{}", self.next_id());
                            decls.push(format!("const {vvar} = {resolved};"));
                            html_items
                                .push(CallHtml::Expr(format_dynamic_attr_call(&attr.name, &vvar)));
                            upsert_prop(
                                &mut props,
                                component_prop_name(attr),
                                format!("({vvar}===undefined?_ABS:{vvar})"),
                            );
                        } else {
                            html_items.push(CallHtml::Expr(format_dynamic_attr_call(
                                &attr.name, &resolved,
                            )));
                        }
                    }
                }
                _ => {}
            }
        }

        // Flush any preceding static text before declaring hoisted attribute vars.
        if !decls.is_empty() {
            self.chunks.flush(self.out);
            for decl in &decls {
                push_indent(self.out, self.chunks.indent);
                self.out.push_str(decl);
                self.out.push('\n');
            }
        }

        // Pass 2: emit all HTML opening-tag attributes in one coalesced run.
        let mut root_fused = false;
        let last_root_idx = html_items
            .iter()
            .rposition(|it| matches!(it, CallHtml::StreamingRoot(t) if t == &comp.fragment_id));
        for (hi, item) in html_items.into_iter().enumerate() {
            match item {
                CallHtml::Static(s) => self.chunks.push_static(&s),
                CallHtml::Expr(e) => self.chunks.push_expr(self.out, e),
                CallHtml::StreamingRoot(tag) => {
                    if last_root_idx == Some(hi) {
                        root_fused = true;
                        let bit = self.analyzed.component_index.get(tag.as_str()).copied();
                        let mut expr = String::with_capacity(64);
                        if let Some(idx) = bit {
                            expr.push_str("(_st!==null?_strFastRoot(_st,");
                            push_js_string(&mut expr, &tag);
                            let _ = write!(expr, ",{},{})", idx >> 3, 1u32 << (idx & 7));
                            expr.push_str(":\"\")");
                        } else {
                            expr.push_str("(_st!==null?_strFastRootAny(_st,");
                            push_js_string(&mut expr, &tag);
                            expr.push_str("):\"\")");
                        }
                        self.chunks.push_expr(self.out, expr);
                    } else {
                        self.chunks.flush(self.out);
                        push_indent(self.out, self.chunks.indent);
                        self.out
                            .push_str("if (_st !== null) out += _strRootSignalStr(ctx, ");
                        push_js_string(self.out, &tag);
                        self.out.push_str(");\n");
                    }
                }
            }
        }

        let props_var = if props.is_empty() {
            None
        } else {
            self.chunks.flush(self.out);
            let pvar = format!("_p{}", self.next_id());
            push_indent(self.out, self.chunks.indent);
            let use_null_proto = props.iter().any(|(k, _)| k == "__proto__");
            if use_null_proto {
                let _ = writeln!(self.out, "const {pvar} = Object.create(null);");
                for (k, v) in &props {
                    push_indent(self.out, self.chunks.indent);
                    self.out.push_str(&pvar);
                    self.out.push('[');
                    push_js_string(self.out, k);
                    let _ = writeln!(self.out, "] = {v};");
                }
            } else {
                let _ = write!(self.out, "const {pvar} = {{");
                for (i, (k, v)) in props.iter().enumerate() {
                    if i > 0 {
                        self.out.push(',');
                    }
                    if is_js_ident(k) {
                        self.out.push_str(k);
                    } else {
                        push_js_string(self.out, k);
                    }
                    let _ = write!(self.out, ":{v}");
                }
                self.out.push_str("};\n");
            }
            Some(pvar)
        };

        self.emit_component(comp, props_var.as_deref(), root_fused)
    }

    fn emit_attribute(
        &mut self,
        frag_id: &str,
        attr: &WebUIFragmentAttribute,
        scope: &LexicalScope<'_>,
        can_collect_component_props: bool,
    ) -> Result<(), CodegenError> {
        if attr.attr_start {
            self.chunks.flush(self.out);
            push_indent(self.out, self.chunks.indent);
            self.out
                .push_str("ctx.ca = Object.create(null); ctx.col = true;\n");
        }
        let maybe_collect = can_collect_component_props && !attr.attr_skip;

        if let Some(cond) = attr.condition_tree.as_ref() {
            let cond_expr = emit_condition_expr(
                cond,
                scope,
                ConditionSite {
                    protocol: self.analyzed.protocol,
                    frag_id,
                    directive: ConditionDirective::BooleanAttr(&attr.name),
                },
                self.keys,
            )?;
            let mut attr_lit = String::with_capacity(attr.name.len() + 4);
            push_js_string(&mut attr_lit, &format!(" {}", attr.name));
            if maybe_collect {
                self.chunks.flush(self.out);
                let bvar = format!("_b{}", self.next_id());
                push_indent(self.out, self.chunks.indent);
                let _ = writeln!(self.out, "const {bvar} = {cond_expr};");
                push_indent(self.out, self.chunks.indent);
                self.out.push_str("if (ctx.col) ctx.ca[");
                push_js_string(self.out, &component_prop_name(attr));
                let _ = writeln!(self.out, "] = {bvar};");
                self.chunks
                    .push_expr(self.out, format!("({bvar}?{attr_lit}:\"\")"));
            } else {
                self.chunks
                    .push_expr(self.out, format!("(({cond_expr})?{attr_lit}:\"\")"));
            }
            return Ok(());
        }

        if !attr.template.is_empty() {
            let raw_expr =
                emit_template_attr_expr(self.analyzed, &attr.template, scope, self.keys)?;
            if maybe_collect {
                self.chunks.flush(self.out);
                let tvar = format!("_t{}", self.next_id());
                push_indent(self.out, self.chunks.indent);
                let _ = writeln!(self.out, "const {tvar} = {raw_expr};");
                push_indent(self.out, self.chunks.indent);
                self.out.push_str("if (ctx.col) ctx.ca[");
                push_js_string(self.out, &component_prop_name(attr));
                let _ = writeln!(self.out, "] = {tvar};");
                self.chunks.push_static(" ");
                self.chunks.push_static(&attr.name);
                self.chunks.push_static("=\"");
                self.chunks.push_expr(self.out, format!("_e({tvar})"));
                self.chunks.push_static("\"");
            } else {
                self.chunks.push_static(" ");
                self.chunks.push_static(&attr.name);
                self.chunks.push_static("=\"");
                self.chunks.push_expr(self.out, format!("_e({raw_expr})"));
                self.chunks.push_static("\"");
            }
            return Ok(());
        }

        if attr.raw_value {
            self.chunks.push_static(" ");
            self.chunks.push_static(&attr.name);
            self.chunks.push_static("=\"");
            self.chunks.push_static(&html_escape(&attr.value));
            self.chunks.push_static("\"");
            if maybe_collect {
                self.chunks.flush(self.out);
                push_indent(self.out, self.chunks.indent);
                self.out.push_str("if (ctx.col) ctx.ca[");
                push_js_string(self.out, &component_prop_name(attr));
                self.out.push_str("] = ");
                push_js_string(self.out, &attr.value);
                self.out.push_str(";\n");
            }
            return Ok(());
        }

        if attr.value.is_empty() {
            return Ok(());
        }

        let resolved = if maybe_collect && self.analyzed.flags.has_message_paths {
            emit_input_expr(&attr.value, scope, self.keys)
        } else {
            emit_resolve_expr(&attr.value, scope, self.keys)
        };
        if attr.complex {
            if maybe_collect {
                self.chunks.flush(self.out);
                let vvar = format!("_v{}", self.next_id());
                push_indent(self.out, self.chunks.indent);
                let _ = writeln!(self.out, "const {vvar} = {resolved};");
                push_indent(self.out, self.chunks.indent);
                self.out.push_str("if (ctx.col) ctx.ca[");
                push_js_string(self.out, &component_prop_name(attr));
                let _ = writeln!(self.out, "] = {vvar} === undefined ? _ABS : {vvar};");
            }
            return Ok(());
        }

        if maybe_collect {
            self.chunks.flush(self.out);
            let vvar = format!("_v{}", self.next_id());
            push_indent(self.out, self.chunks.indent);
            let _ = writeln!(self.out, "const {vvar} = {resolved};");
            push_indent(self.out, self.chunks.indent);
            self.out.push_str("if (ctx.col) ctx.ca[");
            push_js_string(self.out, &component_prop_name(attr));
            let _ = writeln!(self.out, "] = {vvar} === undefined ? _ABS : {vvar};");
            emit_dynamic_attr_html(self.out, &attr.name, &vvar, &mut self.chunks);
        } else {
            emit_dynamic_attr_html(self.out, &attr.name, &resolved, &mut self.chunks);
        }
        Ok(())
    }

    fn emit_signal(&mut self, sig: &WebUIFragmentSignal, scope: &LexicalScope<'_>) {
        if let Some(structural) = structural_signal_value(sig) {
            self.emit_structural_signal(structural);
            return;
        }

        let resolved = emit_resolve_expr(&sig.value, scope, self.keys);
        if sig.raw {
            if self.hydration && !sig.raw_text_context {
                self.chunks.flush(self.out);
                let rvar = format!("_ri{}", self.next_id());
                push_indent(self.out, self.chunks.indent);
                let _ = writeln!(self.out, "const {rvar} = ctx.ri++;");
                self.chunks.push_expr(
                    self.out,
                    format!("\"<!--w\"+{rvar}+\"-->\"+_rt({resolved})+\"<!--/w\"+{rvar}+\"-->\""),
                );
            } else {
                self.chunks.push_expr(self.out, format!("_rt({resolved})"));
            }
        } else {
            self.chunks.push_expr(self.out, format!("_et({resolved})"));
        }
    }

    fn emit_structural_signal(&mut self, structural: &str) {
        if let Some(root) = structural.strip_prefix("shadow_styles:") {
            if let Some((prepared_html, res_idx, eligible)) =
                self.analyzed.prepared_shadow_styles.get(root)
            {
                self.chunks.flush(self.out);
                push_indent(self.out, self.chunks.indent);
                self.out.push_str("if (ctx.fastShadow) {\n");
                if *eligible {
                    let byte_idx = res_idx >> 3;
                    let mask = 1u32 << (res_idx & 7);
                    push_indent(self.out, self.chunks.indent + 1);
                    let _ = writeln!(self.out, "if (ctx.bss) ctx.bis[{byte_idx}] |= {mask};");
                }
                push_indent(self.out, self.chunks.indent + 1);
                self.out.push_str("out += ");
                push_js_string(self.out, prepared_html);
                self.out.push_str(";\n");
                push_indent(self.out, self.chunks.indent);
                self.out.push_str("} else {\n");
                push_indent(self.out, self.chunks.indent + 1);
                self.out.push_str("out += _emitStyleClosure(ctx, ");
                push_js_string(self.out, root);
                self.out.push_str(", 0);\n");
                push_indent(self.out, self.chunks.indent);
                self.out.push_str("}\n");
            } else {
                self.chunks.flush(self.out);
                push_indent(self.out, self.chunks.indent);
                self.out.push_str("out += _emitStyleClosure(ctx, ");
                push_js_string(self.out, root);
                self.out.push_str(", 0);\n");
            }
            return;
        }
        if structural == "head_start" {
            if !self.analyzed.flags.has_boundaries {
                self.chunks.flush(self.out);
                push_indent(self.out, self.chunks.indent);
                self.out.push_str("if (ctx.zstr) { if (ctx.zhead) throw new Error(\"duplicate head_start\"); ctx.zhead = true; out += '<meta name=\"webui-streaming\" content=\"1\">'; }\n");
            }
            return;
        }
        if structural == "head_end" {
            self.chunks.flush(self.out);
            push_indent(self.out, self.chunks.indent);
            self.out.push_str("out += _emitHeadEnd(ctx, s);\n");
            return;
        }
        if structural == "body_start" {
            self.chunks.flush(self.out);
            push_indent(self.out, self.chunks.indent);
            self.out.push_str("out += _emitBodyStart(ctx);\n");
            return;
        }
        if structural == "body_end" {
            self.emit_bw_flush();
            push_indent(self.out, self.chunks.indent);
            if !self.analyzed.flags.has_boundaries {
                self.out.push_str("if (ctx.zstr) { if (!ctx.zhead) throw new Error(\"missing head_start before body_end\"); ctx.zbody = true; if (ctx.bodyInject !== null) out += ctx.bodyInject; if (ctx.inj.be !== null) out += ctx.inj.be; out += '<script type=\"application/json\" data-webui-boundary' + (ctx.nonce !== null ? ' nonce=\"' + _e(ctx.nonce) + '\"' : '') + '>[0,4,0,{}]</script><webui-hydrate></webui-hydrate>'; } else out += _emitBodyEnd(ctx, s);\n");
            } else {
                self.out.push_str("out += _emitBodyEnd(ctx, s);\n");
            }
            return;
        }
        if let Some(tag) = structural.strip_prefix("streaming_root:") {
            if self.analyzed.flags.has_boundaries {
                self.chunks.flush(self.out);
                push_indent(self.out, self.chunks.indent);
                self.out
                    .push_str("if (ctx.str !== null) out += _strRootSignalStr(ctx, ");
                push_js_string(self.out, tag);
                self.out.push_str(");\n");
            }
        }
    }

    fn emit_component(
        &mut self,
        comp: &WebUIFragmentComponent,
        inline_props_var: Option<&str>,
        root_fused: bool,
    ) -> Result<(), CodegenError> {
        let tag = comp.fragment_id.as_str();
        let target_slot = self
            .analyzed
            .fragment_slots
            .get(tag)
            .copied()
            .ok_or_else(|| CodegenError::InvalidProtocol(format!("missing component `{tag}`")))?;

        let owns_css_tree = self.analyzed.component_owns_css_tree(tag);
        let bit_index = self.analyzed.component_index.get(tag).copied();
        let suppress_bss = !comp.streaming_style_source && self.analyzed.uses_style;
        let emits_module = self
            .analyzed
            .components
            .get(tag)
            .is_some_and(|c| c.css_strategy == CssStrategy::Module);

        // Fast path: empty Light-DOM component with no CSS/module side effects!
        if self.analyzed.empty_components.contains(tag) {
            if self.analyzed.flags.has_boundaries && !root_fused {
                self.chunks.flush(self.out);
                push_indent(self.out, self.chunks.indent);
                self.out
                    .push_str("if (_st !== null) { _strConsumeParserRoot(_st, ");
                push_js_string(self.out, tag);
                if let Some(idx) = bit_index {
                    self.out.push_str("); _strRecordTagBit(_st, ");
                    push_js_string(self.out, tag);
                    let _ = writeln!(self.out, ", {}, {}); }}", idx >> 3, 1u32 << (idx & 7));
                } else {
                    self.out.push_str("); _strRecordTag(_st, ");
                    push_js_string(self.out, tag);
                    self.out.push_str("); }\n");
                }
            }
            if let Some(idx) = bit_index {
                let byte_idx = idx >> 3;
                let mask = 1u32 << (idx & 7);
                if !root_fused {
                    self.chunks.flush(self.out);
                }
                if self.chunks.terms.is_empty() && self.chunks.pending_static.is_empty() {
                    push_indent(self.out, self.chunks.indent);
                    let _ = writeln!(self.out, "ctx.rc[{byte_idx}] |= {mask};");
                } else {
                    // Emit bitset update inline as comma expression to preserve static chunk coalescing!
                    self.chunks
                        .push_expr(self.out, format!("(ctx.rc[{byte_idx}]|={mask},\"\")"));
                }
            }
            if inline_props_var.is_none() && !root_fused {
                self.chunks.flush(self.out);
                push_indent(self.out, self.chunks.indent);
                self.out.push_str("ctx.col = false;\n");
            }
            return Ok(());
        }

        if emits_module {
            self.chunks.flush(self.out);
            push_indent(self.out, self.chunks.indent);
            self.out.push_str("out += _emitCssModule(ctx, ");
            push_js_string(self.out, tag);
            self.out.push_str(");\n");
        } else if (self.analyzed.flags.has_boundaries && !root_fused)
            || inline_props_var.is_none()
            || owns_css_tree
            || suppress_bss
        {
            self.chunks.flush(self.out);
        }

        if self.analyzed.flags.has_boundaries && !root_fused {
            push_indent(self.out, self.chunks.indent);
            self.out
                .push_str("if (_st !== null) { _strConsumeParserRoot(_st, ");
            push_js_string(self.out, tag);
            if let Some(idx) = bit_index {
                let byte_idx = idx >> 3;
                let mask = 1u32 << (idx & 7);
                self.out.push_str("); _strRecordTagBit(_st, ");
                push_js_string(self.out, tag);
                let _ = writeln!(self.out, ", {byte_idx}, {mask}); }}");
            } else {
                self.out.push_str("); _strRecordTag(_st, ");
                push_js_string(self.out, tag);
                self.out.push_str("); }\n");
            }
        }

        if let Some(idx) = bit_index {
            let byte_idx = idx >> 3;
            let mask = 1u32 << (idx & 7);
            self.chunks.flush(self.out);
            push_indent(self.out, self.chunks.indent);
            let _ = writeln!(self.out, "ctx.rc[{byte_idx}] |= {mask};");
        }

        let target_flushes = self.analyzed.bw_flushing_fragments.contains(tag);
        if target_flushes {
            self.emit_bw_flush();
        }

        if owns_css_tree {
            self.chunks.flush(self.out);
            push_indent(self.out, self.chunks.indent);
            self.out.push_str("ctx.ssr.push({ tag: ");
            push_js_string(self.out, tag);
            self.out.push_str(", routed: [] });\n");
        }

        let sbss_vars = if suppress_bss {
            self.chunks.flush(self.out);
            let bss_var = format!("_sb{}", self.next_id());
            let sss_var = format!("_ss{}", self.next_id());
            push_indent(self.out, self.chunks.indent);
            let _ = writeln!(
                self.out,
                "const {bss_var} = ctx.bss; ctx.bss = false; const {sss_var} = ctx.str !== null ? ctx.str.styleSrcScope : false; if ({sss_var}) ctx.str.styleSrcScope = false;"
            );
            Some((bss_var, sss_var))
        } else {
            None
        };

        let props_expr = inline_props_var.unwrap_or("(ctx.col ? (ctx.col = false, ctx.ca) : null)");

        if owns_css_tree || sbss_vars.is_some() || target_flushes {
            push_indent(self.out, self.chunks.indent);
            let _ = writeln!(
                self.out,
                "out += _f{target_slot}(ctx, s, _so, {props_expr}, null);"
            );
        } else {
            self.chunks.push_expr(
                self.out,
                format!("_f{target_slot}(ctx,s,_so,{props_expr},null)"),
            );
        }

        if let Some((bss_var, sss_var)) = sbss_vars {
            self.chunks.flush(self.out);
            push_indent(self.out, self.chunks.indent);
            let _ = writeln!(
                self.out,
                "if ({sss_var}) ctx.str.styleSrcScope = true; ctx.bss = {bss_var};"
            );
        }
        if owns_css_tree {
            self.chunks.flush(self.out);
            push_indent(self.out, self.chunks.indent);
            self.out.push_str("ctx.ssr.pop();\n");
        }

        Ok(())
    }
}

fn upsert_prop(props: &mut Vec<(String, String)>, name: String, expr: String) {
    if let Some(existing) = props.iter_mut().find(|(k, _)| *k == name) {
        existing.1 = expr;
    } else {
        props.push((name, expr));
    }
}

fn format_dynamic_attr_call(attr_name: &str, val_expr: &str) -> String {
    if attr_name == "value" {
        return format!("_dav({val_expr})");
    }
    let mut pre_lit = String::with_capacity(attr_name.len() + 6);
    push_js_string(&mut pre_lit, &format!(" {attr_name}=\""));
    format!("_a({pre_lit},{val_expr})")
}

fn emit_dynamic_attr_html(
    out: &mut String,
    attr_name: &str,
    val_expr: &str,
    chunks: &mut ChunkEmitter,
) {
    chunks.push_expr(out, format_dynamic_attr_call(attr_name, val_expr));
}

fn emit_template_attr_expr(
    analyzed: &AnalyzedProtocol<'_>,
    template_id: &str,
    scope: &LexicalScope<'_>,
    keys: &mut KeyPool,
) -> Result<String, CodegenError> {
    let list = analyzed
        .protocol
        .fragments
        .get(template_id)
        .ok_or_else(|| {
            CodegenError::InvalidProtocol(format!("missing template attribute `{template_id}`"))
        })?;
    if list.fragments.is_empty() {
        return Ok("\"\"".to_owned());
    }
    let mut parts: Vec<String> = Vec::with_capacity(list.fragments.len());
    for frag in &list.fragments {
        match frag.fragment.as_ref() {
            Some(Fragment::Raw(r)) => {
                let mut lit = String::with_capacity(r.value.len() + 2);
                push_js_string(&mut lit, &r.value);
                parts.push(lit);
            }
            Some(Fragment::Signal(s)) => {
                let resolved = emit_resolve_expr(&s.value, scope, keys);
                parts.push(format!("_rt({resolved})"));
            }
            Some(Fragment::Message(msg)) => {
                parts.push(emit_message_expr(msg, scope, keys, false));
            }
            _ => {}
        }
    }
    if parts.is_empty() {
        return Ok("\"\"".to_owned());
    }
    Ok(format!("({})", parts.join("+")))
}

fn emit_if_condition(
    protocol: &webui_protocol::WebUIProtocol,
    frag_id: &str,
    if_cond: &WebUIFragmentIf,
    scope: &LexicalScope<'_>,
    keys: &mut KeyPool,
) -> Result<String, CodegenError> {
    let cond = if_cond.condition.as_ref().ok_or_else(|| {
        let owner = crate::analyze::describe_fragment_owner(protocol, frag_id);
        CodegenError::InvalidProtocol(format!(
            "if fragment `{}` in {owner} missing condition",
            if_cond.fragment_id
        ))
    })?;
    emit_condition_expr(
        cond,
        scope,
        ConditionSite {
            protocol,
            frag_id,
            directive: ConditionDirective::If,
        },
        keys,
    )
}

pub(crate) fn build_dynamic_loop_arg(scope: &LexicalScope<'_>) -> String {
    if scope.inline_loops.is_empty() {
        return scope.dynamic_loop_var.unwrap_or("null").to_owned();
    }
    let mut out = String::new();
    for (name, val_var, _) in scope.inline_loops.iter().rev() {
        out.push_str("{n:");
        push_js_string(&mut out, name);
        out.push_str(",v:");
        out.push_str(val_var);
        out.push_str(",p:");
    }
    out.push_str(scope.dynamic_loop_var.unwrap_or("null"));
    for _ in &scope.inline_loops {
        out.push('}');
    }
    out
}

/// Emit per-entry precomputed doctype split offsets for entries without `head_end`.
fn emit_entry_doctype_table(out: &mut String, analyzed: &AnalyzedProtocol<'_>) {
    out.push_str("const _ENTRY_META = Object.assign(Object.create(null), {");
    let mut first = true;
    for &frag_id in &analyzed.fragment_ids {
        let Some(list) = analyzed.protocol.fragments.get(frag_id) else {
            continue;
        };
        let owns_css = analyzed.component_owns_css_tree(frag_id);
        let has_head_end = !owns_css
            && analyzed.flags.has_style_closures
            && list.fragments.iter().any(|f| {
                matches!(
                    f.fragment.as_ref(),
                    Some(Fragment::Signal(s)) if structural_signal_value(s) == Some("head_end")
                )
            });
        let doctype_split = (!owns_css && !has_head_end && analyzed.flags.has_style_closures)
            .then(|| {
                let Some(Fragment::Raw(r)) =
                    list.fragments.first().and_then(|f| f.fragment.as_ref())
                else {
                    return None;
                };
                doctype_prefix_end(&r.value).map(|end| (r.value.as_str(), end))
            })
            .flatten();

        if !owns_css && (has_head_end || !analyzed.flags.has_style_closures) {
            continue;
        }
        if !first {
            out.push(',');
        }
        first = false;
        push_js_string(out, frag_id);
        out.push_str(":{owns:");
        out.push_str(if owns_css { "true" } else { "false" });
        out.push_str(",head:");
        out.push_str(if has_head_end { "true" } else { "false" });
        if let Some((raw, end)) = doctype_split {
            out.push_str(",dp:");
            push_js_string(out, &raw[..end]);
            out.push_str(",dl:");
            let _ = write!(out, "{}", raw[..end].encode_utf16().count());
        }
        out.push('}');
    }
    out.push_str("});\n");
}

fn emit_public_render(out: &mut String, analyzed: &AnalyzedProtocol<'_>) {
    let has_lazy = if analyzed.flags.has_lazy_if {
        "true"
    } else {
        "false"
    };
    let fast_shadow_cond = match (analyzed.uses_link, analyzed.uses_style) {
        (true, true) => "inj.ab === null && nonce === null",
        (true, false) => "inj.ab === null",
        (false, true) => "nonce === null",
        (false, false) => "false",
    };

    out.push_str("function _renderInternal(state, options, zstr, toBytes) {\n");
    out.push_str("  const s = _parseState(state);\n");
    out.push_str("  const inj = _resolveInject(s);\n");
    let (locale_arg, locale_param) = if analyzed.flags.has_messages {
        (", _requireLocalePack(options)", ", i18n")
    } else {
        ("", "")
    };
    let _ = writeln!(
        out,
        "  return _renderChecked(s, options, zstr, toBytes, inj{locale_arg});\n}}\nfunction _renderChecked(s, options, zstr, toBytes, inj{locale_param}) {{"
    );
    out.push_str("  const entryId = (options && options.entry) || _DEF_ENTRY;\n");
    out.push_str("  const fn = _FNS[entryId];\n");
    out.push_str("  if (!fn) throw new Error(\"Missing fragment: \" + entryId);\n");
    out.push_str("  const reqPath = (options && options.requestPath) || \"/\";\n");
    out.push_str("  const nonce = (options && options.nonce) ? options.nonce : null;\n");
    out.push_str(
        "  const headInject = (options && options.headInject) ? options.headInject : null;\n",
    );
    out.push_str(
        "  const bodyInject = (options && options.bodyInject) ? options.bodyInject : null;\n",
    );
    out.push_str("  const invOpt = (options && options.inventory) ? options.inventory : null;\n");
    out.push_str(
        "  const sInvOpt = (options && options.styleInventory) ? options.styleInventory : null;\n",
    );
    out.push_str("  const ab = _effBase(inj);\n");
    out.push_str("  const _so = _isObj(s);\n");
    out.push_str("  const meta = _ENTRY_META[entryId];\n");
    out.push_str("  const useBw = toBytes && !(meta && !meta.head && _HAS_CLOSURES && meta.dp !== undefined);\n");
    out.push_str("  const bw = useBw ? _bwNew(_bwHint) : null;\n");
    let i18n_ctx = if analyzed.flags.has_message_paths {
        ", i18n, converted: null"
    } else {
        locale_param
    };
    let _ = writeln!(
        out,
        "  const ctx = {{ out: \"\", bw, entryId, reqPath, routeBase: \"/\", routeChildren: [], routeChainIdx: 0, nonce, headInject, bodyInject, invOpt, sInvOpt, inj, ab, fastShadow: {fast_shadow_cond}, rc: new Uint8Array(_RC_BYTES), bis: new Uint8Array(_BIS_BYTES), bss: _HYDRATION && !zstr, ssr: [], dsr: new Set(), ca: null, col: false, ri: 0, headEndEmitted: false, bodyStartEmitted: false, bodyEndEmitted: false, casEmitted: false, chainPlan: null, routePlan: null, reach: null, hasLazy: {has_lazy}, activeLazy: null, str: null, zstr, zhead: false, zbody: false{i18n_ctx} }};"
    );
    out.push_str(
        r#"  let html;
  if (meta && meta.owns) {
    ctx.ssr.push({ tag: entryId, routed: [] });
    html = fn(ctx, s, _so, null, null);
    ctx.ssr.pop();
  } else if (meta && !meta.head && _HAS_CLOSURES) {
    if (meta.dp !== undefined) {
      let head = meta.dp + _emitStyleClosure(ctx, entryId, 0) + _emitActiveRouteStyles(ctx, new Set());
      html = head + fn(ctx, s, _so, null, null).slice(meta.dl);
    } else {
      let head = _emitStyleClosure(ctx, entryId, 0) + _emitActiveRouteStyles(ctx, new Set());
      if (bw !== null) {
        if (head.length > 0) _bwStr(bw, head);
        html = fn(ctx, s, _so, null, null);
      } else {
        html = head + fn(ctx, s, _so, null, null);
      }
    }
  } else {
    html = fn(ctx, s, _so, null, null);
  }
  if (zstr) {
    for (let i = 0; i < ctx.rc.length; i++) {
      if (ctx.rc[i] !== 0) {
        throw new Error("component host has no boundary or generated component span that can activate it");
      }
    }
    if (!ctx.zhead) throw new Error("streaming protocol is missing the required `head_start` signal before `terminal`");
    if (!ctx.zbody) throw new Error("streaming render ended before `body_end`; no terminal boundary record was emitted");
  }
  if (toBytes) {
    if (bw !== null) {
      if (html.length > 0) _bwStr(bw, html);
      return _bwFinish(bw);
    }
    return _enc(html);
  }
  return html;
}
export function render(state, options) {
  return _renderInternal(state, options, false, false);
}
export function renderToBytes(state, options) {
  return _renderInternal(state, options, false, true);
}
"#,
    );
}
