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

use std::collections::{BTreeSet, HashSet};
use std::fmt::Write as _;

use webui_protocol::{
    web_ui_fragment::Fragment, CssStrategy, WebUIFragment, WebUIFragmentAttribute,
    WebUIFragmentComponent, WebUIFragmentIf, WebUIFragmentSignal,
};

use crate::analyze::{
    component_prop_name, doctype_prefix_end, fragment_list_has_routes, structural_signal_value,
    AnalyzedProtocol,
};
use crate::expr::{
    emit_condition_expr, emit_resolve_expr, ConditionDirective, ConditionSite, LexicalScope,
};
use crate::js_str::{html_escape, is_js_ident, push_js_string};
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
) -> Result<HashSet<&'a str>, CodegenError> {
    if analyzed.flags.has_entry_if {
        emit_entry_if_selector(out, analyzed)?;
    }
    emit_shared_render_helpers(out, analyzed);

    let mut emitted: HashSet<&'a str> = HashSet::with_capacity(analyzed.fragment_ids.len());
    let mut needed: BTreeSet<&'a str> = BTreeSet::new();

    // Emit one JS function per non-inlined, non-template-attr-only fragment list.
    for (slot, &frag_id) in analyzed.fragment_ids.iter().enumerate() {
        if analyzed.inline_fragments.contains(frag_id)
            || analyzed.template_attr_fragments.contains(frag_id)
        {
            continue;
        }
        if !analyzed.protocol.fragments.contains_key(frag_id) {
            continue;
        }
        emitted.insert(frag_id);
        emit_fragment_function(out, analyzed, frag_id, slot, &mut needed)?;
    }

    // Drain any single-use targets reached through a non-inlined depth-cap edge.
    emit_extra_standalone_fragments(out, analyzed, &mut emitted, &mut needed)?;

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
) -> Result<(), CodegenError> {
    while let Some(frag_id) = needed.pop_first() {
        if emitted.contains(frag_id) {
            continue;
        }
        let slot = analyzed
            .fragment_slots
            .get(frag_id)
            .copied()
            .ok_or_else(|| {
                CodegenError::InvalidProtocol(format!("missing fragment `{frag_id}`"))
            })?;
        emitted.insert(frag_id);
        emit_fragment_function(out, analyzed, frag_id, slot, needed)?;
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
function _ensureChain(ctx) {
  if (ctx.chainPlan === null) {
    let eif = ctx.activeEntryIfs;
    if (ctx.str !== null && ctx.hasEntryIf) {
      if (eif === null) eif = { list: ctx.str.resolvedEntryIfs, set: new Set(ctx.str.resolvedEntryIfs) };
    }
    ctx.chainPlan = _collectChainPlan(ctx.entryId, ctx.reqPath, eif);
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
function _ensureEntryIfs(ctx, s) {
  if (!ctx.hasEntryIf || ctx.entryIfResolved) return ctx.activeEntryIfs;
  ctx.entryIfResolved = true;
  ctx.activeEntryIfs = _selectEntryIfs(ctx.entryId, s, ctx.str !== null);
  return ctx.activeEntryIfs;
}
function _emitEntryDocStyles(ctx, s) {
  const eif = _ensureEntryIfs(ctx, s);
  const eplan = _EPLAN[ctx.entryId];
  if (eplan === undefined || eif === null) return _emitStyleClosure(ctx, ctx.entryId, 0);
  let res = "", pc = 0;
  while (pc < eplan.length) {
    const op = eplan[pc];
    if (op[0] === 0) {
      res += _emitStyleClosureRange(ctx, op[1], op[2], op[3], 0);
      pc++;
    } else {
      const id = op[1];
      if (eif.set.has(id)) {
        if (ctx.str !== null) {
          if (ctx.str.shellEntryIfs.indexOf(id) === -1) ctx.str.shellEntryIfs.push(id);
        }
        pc++;
      } else {
        pc = op[2];
      }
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
    res += _emitEntryDocStyles(ctx, s);
    const preloaded = new Set();
    res += _emitActiveRouteStyles(ctx, preloaded);
    if (_CSS_MASK & 1) {
      if (ctx.reach === null) {
        if (ctx.hasEntryIf) _ensureEntryIfs(ctx, s);
        ctx.reach = (!_HAS_ROUTES && !ctx.hasLazy && !ctx.hasEntryIf && _HYDRATION)
          ? _getStaticPlan(ctx.entryId).reach
          : _collectReachable(ctx.entryId, _HAS_ROUTES ? ctx.reqPath : null, ctx.activeLazy, false, ctx.activeEntryIfs);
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
    let static_eligible = !analyzed.flags.has_routes
        && !analyzed.flags.has_lazy_if
        && !analyzed.flags.has_virtual
        && !has_non_style_inlined;

    if static_eligible {
        if analyzed.flags.has_entry_if {
            out.push_str("  if (!ctx.hasEntryIf) {\n");
        }
        out.push_str(
            r#"  const plan = _getStaticPlan(ctx.entryId);
  const reach = plan.reach;
  if (_CSS_MASK & 4) {
    for (let i = 0; i < reach.length; i++) res += _emitCssModule(ctx, reach[i]);
  }
  const knownInv = _resolveClientInv(ctx.invOpt);
  const knownStyleInv = _resolveClientInv(ctx.sInvOpt);
  let inv;
  if (knownInv.length > 0) {
    const invArr = Array.from(ctx.rc);
    _mergeInvBytes(invArr, knownInv);
    inv = _encTrimInv(invArr);
  } else {
    inv = _encTrimInv(ctx.rc);
  }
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
      cachedStyles = { json: delta.json, styleInv: _styleInvHex(delta.resNames) };
      if (plan.stylesByBisCount < 64) {
        plan.stylesByBis[bisKey] = cachedStyles;
        plan.stylesByBisCount++;
      }
    }
  }
  const templatesJson = knownInv.length > 0 ? _buildBootstrapTemplatesJson(reach, knownInv) : plan.templatesJson;
  const stateJson = _writeSelectedState(s, plan.surf.mode, plan.surf.keys, plan.reads, null, plan.keyPrefixes);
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
    inv,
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
  return res;
"#,
        );
        if analyzed.flags.has_entry_if {
            out.push_str("  }\n");
        } else {
            out.push_str("}\n");
        }
    }
    if !static_eligible || analyzed.flags.has_entry_if {
        out.push_str(
            r#"  if (ctx.hasEntryIf) _ensureEntryIfs(ctx, s);
  const reach = ctx.reach !== null
    ? ctx.reach
    : _collectReachable(ctx.entryId, _HAS_ROUTES ? ctx.reqPath : null, ctx.activeLazy, false, ctx.activeEntryIfs);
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
  let invArr = Array.from(ctx.rc);
  if (Object.keys(_CFRAG).length > 0) {
    for (let i = 0; i < reach.length; i++) {
      if (_h(_CFRAG, reach[i])) {
        const idx = _CIDX[reach[i]];
        if (idx !== undefined) _setBit(invArr, idx);
      }
    }
  }
  const knownInv = _resolveClientInv(ctx.invOpt);
  const knownStyleInv = _resolveClientInv(ctx.sInvOpt);
  if (knownInv.length > 0) _mergeInvBytes(invArr, knownInv);
  const inv = _encTrimInv(invArr);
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
  const entryMerge = (ctx.activeEntryIfs !== null && ctx.activeEntryIfs.list.length > 0)
    ? { entry: ctx.entryId, ifs: ctx.activeEntryIfs.list, set: ctx.activeEntryIfs.set }
    : null;
  const styles = _collectStyleDelta(styleRoots, knownStyleInv.length > 0 ? knownStyleInv : null, (_CSS_MASK & 2) ? ctx.bis : null, true, entryMerge);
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
  const templatesJson = _buildBootstrapTemplatesJson(reach, knownInv);
  const stateJson = _writeSelectedState(s, surf.mode, surf.keys, reads);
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
    inv,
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
  return res;
}
"#,
        );
    }
}

fn emit_route_render_helpers(out: &mut String, _analyzed: &AnalyzedProtocol<'_>) {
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
  const savedInE = ctx.inE; ctx.inE = false;
  const fn = _FNS[tag];
  if (!fn) throw new Error("Missing fragment: " + tag);
  res += fn(ctx, s, _so, null, null);
  ctx.inE = savedInE;
  if (owns) ctx.ssr.pop();
  if (savedStrBss) ctx.str.styleSrcScope = true;
  ctx.bss = savedBss;
  return res;
}
function _renderRoute(ctx, s, _so, r, best) {
  const isMatched = best !== null && best.r.f === r.f;
  let res = '<webui-route path="' + r.p + '"';
  if (r.f) res += ' component="' + r.f + '"';
  if (r.ex) res += " exact";
  res += _routeNavAttrs(r);
  if (!isMatched) return res + ' style="display:none"></webui-route>';
  const ri = ctx.routeChainIdx++;
  res += ' data-ri="' + ri + '" active>';
  const savedBase = ctx.routeBase;
  ctx.routeBase = _computeBase(ctx.reqPath, best.m.consumed);
  const savedChildren = ctx.routeChildren;
  ctx.routeChildren = r.ch;
  const savedBss = ctx.bss;
  ctx.bss = ctx.bss && r.ss;
  const savedInE = ctx.inE;
  ctx.inE = false;
  if (r.cf) {
    const cfFn = _FNS[r.cf];
    if (!cfFn) throw new Error("Missing fragment: " + r.cf);
    res += cfFn(ctx, s, _so, null, null);
  }
  if (r.f) {
    const comp = _COMP[r.f];
    if (!(_HAS_CLOSURES && comp && comp.sh)) res += _emitStyleClosure(ctx, r.f, 1);
    res += "<" + r.f;
    if (comp && comp.inter) res += " data-webui-interaction";
    if (ctx.str !== null) res += _strPrepGenRootStr(ctx, r.f);
    res += ">";
    res += _renderGeneratedComponent(ctx, s, _so, r.f, r.ss);
    res += "</" + r.f + ">";
  }
  ctx.inE = savedInE;
  ctx.bss = savedBss;
  ctx.routeBase = savedBase;
  ctx.routeChildren = savedChildren;
  return res + "</webui-route>";
}
function _renderOutlet(ctx, s, _so, outletStyleSource) {
  const children = ctx.routeChildren;
  ctx.routeChildren = [];
  if (!children || children.length === 0) return "";
  const best = _bestRoute(children, ctx.reqPath, ctx.routeBase);
  if (best === null) return _hiddenRoutes(children, 0, children.length);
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
    const savedInE = ctx.inE;
    ctx.inE = false;
    const comp = _COMP[mc.f];
    if (!(_HAS_CLOSURES && comp && comp.sh)) res += _emitStyleClosure(ctx, mc.f, 1);
    if (mc.cf) {
      const cfFn = _FNS[mc.cf];
      if (!cfFn) throw new Error("Missing fragment: " + mc.cf);
      res += cfFn(ctx, s, _so, null, null);
    }
    res += "<" + mc.f;
    if (comp && comp.inter) res += " data-webui-interaction";
    if (ctx.str !== null) res += _strPrepGenRootStr(ctx, mc.f);
    res += ">";
    res += _renderGeneratedComponent(ctx, s, _so, mc.f, allowBss);
    ctx.inE = savedInE;
    ctx.bss = savedBss;
    res += "</" + mc.f + "></webui-route>";
    ctx.routeBase = savedBase;
    ctx.routeChildren = [];
  }
  return res + _hiddenRoutes(children, best.idx + 1, children.length);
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

struct RenderEmitter<'a> {
    out: &'a mut String,
    analyzed: &'a AnalyzedProtocol<'a>,
    chunks: ChunkEmitter,
    temp_id: usize,
    hydration: bool,
}

impl<'a> RenderEmitter<'a> {
    fn new(
        out: &'a mut String,
        analyzed: &'a AnalyzedProtocol<'a>,
        indent: usize,
        hydration: bool,
    ) -> Self {
        Self {
            out,
            analyzed,
            chunks: ChunkEmitter::new(indent),
            temp_id: 0,
            hydration,
        }
    }

    fn next_id(&mut self) -> usize {
        let id = self.temp_id;
        self.temp_id += 1;
        id
    }
}

fn emit_fragment_function<'a>(
    out: &mut String,
    analyzed: &AnalyzedProtocol<'a>,
    frag_id: &'a str,
    slot: usize,
    needed: &mut BTreeSet<&'a str>,
) -> Result<(), CodegenError> {
    let Some(list) = analyzed.protocol.fragments.get(frag_id) else {
        return Ok(());
    };
    let fragments = list.fragments.as_slice();
    let is_component = analyzed.components.contains_key(frag_id);
    let is_entry = frag_id == analyzed.default_entry;
    let has_routes = fragment_list_has_routes(fragments);

    let mut scope = if is_entry && !is_component {
        LexicalScope::entry()
    } else if is_component {
        LexicalScope::component()
    } else {
        LexicalScope::dynamic_fragment()
    };

    let _ = writeln!(out, "function _f{slot}(ctx, s, _so, loc, lp) {{");
    if scope.has_locals {
        out.push_str("  const _lo = loc !== null;\n");
    }
    out.push_str("  let out = \"\";\n");
    if has_routes {
        out.push_str("  const _br = _bestRoute(_FGRAPH[");
        push_js_string(out, frag_id);
        out.push_str("].r, ctx.reqPath, ctx.routeBase);\n");
    }

    let emit_hydration = analyzed.hydration && !analyzed.plain_ssr_fragments.contains(frag_id);
    let mut em = RenderEmitter::new(out, analyzed, 1, emit_hydration);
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
                em.chunks.indent -= 1;
                push_indent(em.out, em.chunks.indent);
                em.out.push_str("}\n");
                scope.pop_loop();
                if em.hydration {
                    let _ = for_id;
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
                            em.emit_signal(sig, &scope);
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
                            em.emit_component(comp, None)?;
                            i += 1;
                        }
                        Some(Fragment::IfCond(if_cond)) => {
                            let cond_expr =
                                emit_if_condition(analyzed.protocol, cur_id, if_cond, &scope)?;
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
                            } else if analyzed.flags.has_boundaries
                                && analyzed
                                    .entry_if_fragments
                                    .contains(if_cond.fragment_id.as_str())
                            {
                                em.chunks.flush(em.out);
                                push_indent(em.out, em.chunks.indent);
                                em.out.push_str(
                                    "if (ctx.inE && ctx.str !== null && ctx.str.resolvedEntryIfs.indexOf(",
                                );
                                push_js_string(em.out, &if_cond.fragment_id);
                                em.out
                                    .push_str(") === -1) { ctx.str.resolvedEntryIfs.push(");
                                push_js_string(em.out, &if_cond.fragment_id);
                                em.out.push_str(
                                    "); if (ctx.activeEntryIfs !== null) ctx.activeEntryIfs.set.add(",
                                );
                                push_js_string(em.out, &if_cond.fragment_id);
                                em.out.push_str(
                                    "); ctx.chainPlan = null; ctx.str.chainDirty = true; if (ctx.str.capEntryIfs.indexOf(",
                                );
                                push_js_string(em.out, &if_cond.fragment_id);
                                em.out.push_str(") === -1) ctx.str.capEntryIfs.push(");
                                push_js_string(em.out, &if_cond.fragment_id);
                                em.out.push_str(");");
                                if analyzed
                                    .protocol
                                    .style_closures
                                    .get(&if_cond.fragment_id)
                                    .is_some_and(|c| {
                                        !c.component_tags.is_empty() || !c.style_chunks.is_empty()
                                    })
                                {
                                    em.out.push_str(" out += _emitStyleClosure(ctx, ");
                                    push_js_string(em.out, &if_cond.fragment_id);
                                    em.out.push_str(", 0);");
                                }
                                em.out.push_str(" }\n");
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
                            let collection_expr = emit_resolve_expr(&for_loop.collection, &scope);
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
                            let _ = writeln!(em.out, "const {val_var} = {arr_var}[{idx_var}];");
                            if em.hydration {
                                em.chunks.push_static("<!--wi-->");
                            }

                            if let Some(body) = inline_body {
                                push_indent(em.out, em.chunks.indent);
                                let _ = writeln!(
                                    em.out,
                                    "const {obj_var} = {val_var} !== null && typeof {val_var} === \"object\" && !Array.isArray({val_var});"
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
                            em.chunks.flush(em.out);
                            push_indent(em.out, em.chunks.indent);
                            let _ = write!(
                                em.out,
                                "out += _f{target_slot}(ctx, s, _so, {loc_arg}, {{n:"
                            );
                            push_js_string(em.out, &for_loop.item);
                            let _ = writeln!(em.out, ",v:{val_var},p:{outer_lp}}});");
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
                            em.chunks.flush(em.out);
                            push_indent(em.out, em.chunks.indent);
                            em.out.push_str("out += _renderRoute(ctx, s, _so, _FGRAPH[");
                            push_js_string(em.out, cur_id);
                            let _ = writeln!(em.out, "].r[{ri}], _br);");
                            i += 1;
                        }
                        Some(Fragment::Outlet(outlet)) => {
                            em.chunks.flush(em.out);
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

impl RenderEmitter<'_> {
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
                        let raw_expr =
                            emit_template_attr_expr(self.analyzed, &attr.template, scope)?;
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
                        let resolved = emit_resolve_expr(&attr.value, scope);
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
        for item in html_items {
            match item {
                CallHtml::Static(s) => self.chunks.push_static(&s),
                CallHtml::Expr(e) => self.chunks.push_expr(self.out, e),
                CallHtml::StreamingRoot(tag) => {
                    self.chunks.flush(self.out);
                    push_indent(self.out, self.chunks.indent);
                    self.out
                        .push_str("if (ctx.str !== null) out += _strRootSignalStr(ctx, ");
                    push_js_string(self.out, &tag);
                    self.out.push_str(");\n");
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

        self.emit_component(comp, props_var.as_deref())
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
            let raw_expr = emit_template_attr_expr(self.analyzed, &attr.template, scope)?;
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

        let resolved = emit_resolve_expr(&attr.value, scope);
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

        let resolved = emit_resolve_expr(&sig.value, scope);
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
            self.chunks.flush(self.out);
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

        if emits_module {
            self.chunks.flush(self.out);
            push_indent(self.out, self.chunks.indent);
            self.out.push_str("out += _emitCssModule(ctx, ");
            push_js_string(self.out, tag);
            self.out.push_str(");\n");
        } else if self.analyzed.flags.has_boundaries
            || inline_props_var.is_none()
            || owns_css_tree
            || suppress_bss
        {
            self.chunks.flush(self.out);
        }

        if self.analyzed.flags.has_boundaries {
            push_indent(self.out, self.chunks.indent);
            self.out
                .push_str("if (ctx.str !== null) { _strConsumeParserRoot(ctx.str, ");
            push_js_string(self.out, tag);
            self.out.push_str("); _strRecordTag(ctx.str, ");
            push_js_string(self.out, tag);
            self.out.push_str("); }\n");
        }

        if let Some(idx) = bit_index {
            let byte_idx = idx >> 3;
            let mask = 1u32 << (idx & 7);
            self.chunks.flush(self.out);
            push_indent(self.out, self.chunks.indent);
            let _ = writeln!(self.out, "ctx.rc[{byte_idx}] |= {mask};");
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

        let track_entry_scope =
            self.analyzed.flags.has_boundaries && self.analyzed.flags.has_entry_if;
        let ine_var = if track_entry_scope {
            self.chunks.flush(self.out);
            let v = format!("_ie{}", self.next_id());
            push_indent(self.out, self.chunks.indent);
            let _ = writeln!(self.out, "const {v} = ctx.inE; ctx.inE = false;");
            Some(v)
        } else {
            None
        };

        let props_expr = inline_props_var.unwrap_or("(ctx.col ? (ctx.col = false, ctx.ca) : null)");

        if owns_css_tree || sbss_vars.is_some() || ine_var.is_some() {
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

        if let Some(v) = ine_var {
            self.chunks.flush(self.out);
            push_indent(self.out, self.chunks.indent);
            let _ = writeln!(self.out, "ctx.inE = {v};");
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
                let resolved = emit_resolve_expr(&s.value, scope);
                parts.push(format!("_rt({resolved})"));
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

        let has_entry_if = analyzed.entry_if_containers.contains(frag_id);
        if !owns_css && !has_entry_if && (has_head_end || !analyzed.flags.has_style_closures) {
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
        if has_entry_if {
            out.push_str(",eif:true");
        }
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
    let has_entry_if = if analyzed.flags.has_entry_if {
        "!!(meta && meta.eif)"
    } else {
        "false"
    };
    let fast_shadow_cond = match (analyzed.uses_link, analyzed.uses_style) {
        (true, true) => "inj.ab === null && nonce === null",
        (true, false) => "inj.ab === null",
        (false, true) => "nonce === null",
        (false, false) => "false",
    };

    out.push_str("function _renderInternal(state, options, zstr) {\n");
    out.push_str("  const s = _parseState(state);\n");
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
    out.push_str("  const inj = _resolveInject(s);\n");
    out.push_str("  const ab = _effBase(inj);\n");
    out.push_str("  const _so = _isObj(s);\n");
    out.push_str("  const meta = _ENTRY_META[entryId];\n");
    let _ = writeln!(
        out,
        "  const ctx = {{ out: \"\", entryId, reqPath, routeBase: \"/\", routeChildren: [], routeChainIdx: 0, nonce, headInject, bodyInject, invOpt, sInvOpt, inj, ab, fastShadow: {fast_shadow_cond}, rc: new Uint8Array(_RC_BYTES), bis: new Uint8Array(_BIS_BYTES), bss: _HYDRATION && !zstr, ssr: [], dsr: new Set(), ca: null, col: false, ri: 0, headEndEmitted: false, bodyStartEmitted: false, bodyEndEmitted: false, casEmitted: false, chainPlan: null, reach: null, hasLazy: {has_lazy}, activeLazy: null, hasEntryIf: {has_entry_if}, inE: {has_entry_if}, entryIfResolved: false, activeEntryIfs: null, str: null, zstr, zhead: false, zbody: false }};"
    );
    out.push_str(
        r#"  let html;
  if (meta && meta.owns) {
    ctx.ssr.push({ tag: entryId, routed: [] });
    html = fn(ctx, s, _so, null, null);
    ctx.ssr.pop();
  } else if (meta && !meta.head && _HAS_CLOSURES) {
    if (meta.dp !== undefined) {
      let head = meta.dp + _emitEntryDocStyles(ctx, s) + _emitActiveRouteStyles(ctx, new Set());
      html = head + fn(ctx, s, _so, null, null).slice(meta.dl);
    } else {
      let head = _emitEntryDocStyles(ctx, s) + _emitActiveRouteStyles(ctx, new Set());
      html = head + fn(ctx, s, _so, null, null);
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
  return html;
}
export function render(state, options) {
  return _renderInternal(state, options, false);
}
export function renderToBytes(state, options) {
  return _enc(_renderInternal(state, options, false));
}
"#,
    );
}

/// Emit compiled entry-scope `<if>` selectors (`_selectEntryIfs`) only when the
/// protocol has entry-document `<if>` directives.
fn emit_entry_if_selector(
    out: &mut String,
    analyzed: &AnalyzedProtocol<'_>,
) -> Result<(), CodegenError> {
    let mut tid = 0usize;
    for (slot, &frag_id) in analyzed.fragment_ids.iter().enumerate() {
        if !analyzed.entry_if_containers.contains(frag_id) {
            continue;
        }
        let Some(list) = analyzed.protocol.fragments.get(frag_id) else {
            continue;
        };
        let scope = LexicalScope {
            has_locals: false,
            dynamic_loop_var: Some("lp"),
            inline_loops: Vec::new(),
        };
        let _ = writeln!(
            out,
            "function _selIf{slot}(s, _so, lp, skipB, outL, outS, lim) {{"
        );
        out.push_str(
            "  if (++lim.s > 1000000 || ++lim.d > 256) { lim.hit = true; lim.d--; return; }\n",
        );
        let mut bdepth = 0usize;
        for frag in &list.fragments {
            match frag.fragment.as_ref() {
                Some(Fragment::Boundary(_)) => {
                    if bdepth == 0 {
                        out.push_str("  if (skipB) { lim.stop = true; lim.d--; return; }\n");
                    }
                    bdepth += 1;
                }
                Some(Fragment::BoundaryEnd(_)) => {
                    bdepth = bdepth.saturating_sub(1);
                }
                Some(Fragment::Component(comp))
                    if bdepth == 0
                        && analyzed
                            .protocol
                            .fragments
                            .get(&comp.fragment_id)
                            .is_some_and(|l| l.contains_boundary) =>
                {
                    out.push_str("  if (skipB) { lim.stop = true; lim.d--; return; }\n");
                }
                Some(Fragment::Route(route))
                    if bdepth == 0 && analyzed.protocol.route_subtree_contains_boundary(route) =>
                {
                    out.push_str("  if (skipB) { lim.stop = true; lim.d--; return; }\n");
                }
                Some(Fragment::IfCond(if_cond)) => {
                    let cond_expr = emit_if_condition(analyzed.protocol, frag_id, if_cond, &scope)?;
                    let indent = if bdepth > 0 { "    " } else { "  " };
                    if bdepth > 0 {
                        out.push_str("  if (!skipB) {\n");
                    }
                    let _ = writeln!(
                        out,
                        "{indent}if (!lim.hit && !lim.stop && ({cond_expr})) {{"
                    );
                    if !if_cond.lazy
                        && analyzed
                            .entry_if_fragments
                            .contains(if_cond.fragment_id.as_str())
                    {
                        out.push_str(indent);
                        out.push_str("  if (!outS.has(");
                        push_js_string(out, &if_cond.fragment_id);
                        out.push_str(")) { outS.add(");
                        push_js_string(out, &if_cond.fragment_id);
                        out.push_str("); outL.push(");
                        push_js_string(out, &if_cond.fragment_id);
                        out.push_str("); }\n");
                    }
                    if analyzed
                        .entry_if_containers
                        .contains(if_cond.fragment_id.as_str())
                    {
                        if let Some(&child_slot) =
                            analyzed.fragment_slots.get(if_cond.fragment_id.as_str())
                        {
                            let _ = writeln!(
                                out,
                                "{indent}  _selIf{child_slot}(s, _so, lp, skipB, outL, outS, lim);"
                            );
                        }
                    } else if analyzed
                        .protocol
                        .fragments
                        .get(&if_cond.fragment_id)
                        .is_some_and(|l| l.contains_boundary)
                    {
                        let _ = writeln!(
                            out,
                            "{indent}  if (skipB) {{ lim.stop = true; lim.d--; return; }}"
                        );
                    }
                    let _ = writeln!(out, "{indent}}}");
                    if bdepth > 0 {
                        out.push_str("  }\n");
                    }
                }
                Some(Fragment::ForLoop(for_loop))
                    if !analyzed
                        .entry_if_containers
                        .contains(for_loop.fragment_id.as_str())
                        && bdepth == 0
                        && analyzed
                            .protocol
                            .fragments
                            .get(&for_loop.fragment_id)
                            .is_some_and(|l| l.contains_boundary) =>
                {
                    let col_expr = emit_resolve_expr(&for_loop.collection, &scope);
                    let id = tid;
                    tid += 1;
                    out.push_str("  if (skipB && !lim.hit && !lim.stop) {\n");
                    let _ = write!(out, "    const _ea{id} = _arr({col_expr}, ");
                    push_js_string(out, &for_loop.collection);
                    out.push_str(");\n");
                    let _ = writeln!(
                        out,
                        "    if (_ea{id} !== null && _ea{id}.length > 0) {{ lim.stop = true; lim.d--; return; }}"
                    );
                    out.push_str("  }\n");
                }
                Some(Fragment::ForLoop(for_loop))
                    if analyzed
                        .entry_if_containers
                        .contains(for_loop.fragment_id.as_str()) =>
                {
                    if let Some(&child_slot) =
                        analyzed.fragment_slots.get(for_loop.fragment_id.as_str())
                    {
                        let col_expr = emit_resolve_expr(&for_loop.collection, &scope);
                        let id = tid;
                        tid += 1;
                        let indent = if bdepth > 0 { "    " } else { "  " };
                        if bdepth > 0 {
                            out.push_str("  if (!skipB) {\n");
                        }
                        let _ = writeln!(out, "{indent}if (!lim.hit && !lim.stop) {{");
                        out.push_str(indent);
                        let _ = write!(out, "  const _ea{id} = _arr({col_expr}, ");
                        push_js_string(out, &for_loop.collection);
                        out.push_str(");\n");
                        let _ = writeln!(
                            out,
                            "{indent}  if (_ea{id} !== null) for (let _ei{id} = 0; _ei{id} < _ea{id}.length && !lim.hit && !lim.stop; _ei{id}++) {{"
                        );
                        out.push_str(indent);
                        let _ = write!(out, "    _selIf{child_slot}(s, _so, {{n:");
                        push_js_string(out, &for_loop.item);
                        let _ =
                            writeln!(out, ",v:_ea{id}[_ei{id}],p:lp}}, skipB, outL, outS, lim);");
                        let _ = writeln!(out, "{indent}  }}");
                        let _ = writeln!(out, "{indent}}}");
                        if bdepth > 0 {
                            out.push_str("  }\n");
                        }
                    }
                }
                _ => {}
            }
        }
        out.push_str("  lim.d--;\n}\n");
    }

    out.push_str("const _ALL_EIFS = Object.assign(Object.create(null), {");
    let mut first_all = true;
    for &entry_id in &analyzed.fragment_ids {
        if !analyzed.entries_with_entry_if.contains(entry_id) {
            continue;
        }
        if !first_all {
            out.push(',');
        }
        first_all = false;
        push_js_string(out, entry_id);
        out.push_str(":[");
        let all_ids = analyzed.protocol.prunable_entry_if_fragments(&[entry_id]);
        for (i, id) in all_ids.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            push_js_string(out, id);
        }
        out.push(']');
    }
    out.push_str("});\n");

    out.push_str("function _selectEntryIfs(entryId, s, skipB) {\n");
    out.push_str("  const _so = _isObj(s);\n");
    out.push_str(
        "  const list = [], set = new Set(), lim = { s: 0, d: 0, hit: false, stop: false };\n",
    );
    out.push_str("  switch (entryId) {\n");
    for &entry_id in &analyzed.fragment_ids {
        if !analyzed.entries_with_entry_if.contains(entry_id) {
            continue;
        }
        if let Some(&slot) = analyzed.fragment_slots.get(entry_id) {
            out.push_str("    case ");
            push_js_string(out, entry_id);
            let _ = writeln!(
                out,
                ": _selIf{slot}(s, _so, null, skipB, list, set, lim); break;"
            );
        }
    }
    out.push_str("    default: return null;\n");
    out.push_str("  }\n");
    out.push_str("  if (lim.hit) {\n");
    out.push_str("    const all = _ALL_EIFS[entryId] || [];\n");
    out.push_str("    list.length = 0; set.clear();\n");
    out.push_str(
        "    for (let i = 0; i < all.length; i++) { list.push(all[i]); set.add(all[i]); }\n",
    );
    out.push_str("  }\n");
    out.push_str("  return { list, set };\n");
    out.push_str("}\n");
    Ok(())
}
