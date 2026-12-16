// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Generator-based AOT progressive streaming SSR emitter (`streamResponse`).
//!
//! Emits native ES2015 generator functions (`function*`) for boundary-bearing
//! fragment records while delegating boundary-free subtrees straight to the
//! fast non-generator AOT render functions (`_fN`).

use std::collections::BTreeSet;
use std::fmt::Write as _;

use webui_protocol::{
    web_ui_fragment::Fragment, CssStrategy, WebUIFragment, WebUIFragmentAttribute,
    WebUIFragmentBoundary, WebUIFragmentComponent, WebUIFragmentFor, WebUIFragmentIf,
    WebUIFragmentSignal,
};

use crate::analyze::{
    component_prop_name, fragment_list_has_routes, structural_signal_value, AnalyzedProtocol,
};
use crate::emit_render::{build_dynamic_loop_arg, MAX_INLINE_DEPTH};
use crate::expr::{emit_condition_expr, emit_resolve_expr, LexicalScope};
use crate::js_str::{html_escape, push_js_string};
use crate::CodegenError;

/// Shared mutable state while emitting a streaming generator function.
struct StreamGen<'a, 'b> {
    out: &'b mut String,
    analyzed: &'b AnalyzedProtocol<'a>,
    needed: &'b mut BTreeSet<&'a str>,
    temp_id: usize,
}

/// Emit the streaming runtime, per-fragment generators, and public `streamResponse`.
///
/// Protocols without any `<boundary>` declarations emit a compact 0-boundary
/// `streamResponse` wrapper (~30 lines) instead of the full continuation/span
/// engine, cutting generated ESM bundle size significantly.
pub(crate) fn emit_streaming<'a>(
    out: &mut String,
    analyzed: &AnalyzedProtocol<'a>,
    needed: &mut BTreeSet<&'a str>,
) -> Result<(), CodegenError> {
    if !analyzed.flags.has_boundaries {
        emit_zero_boundary_streaming(out);
        return Ok(());
    }
    emit_streaming_helpers(out, analyzed);

    // Emit streaming generators for every non-inlined fragment that may suspend,
    // emit `head_start`/`body_end`, or host a route/outlet.
    let mut streamed_slots: Vec<(&str, usize)> = Vec::new();
    for (slot, &frag_id) in analyzed.fragment_ids.iter().enumerate() {
        if analyzed.inline_fragments.contains(frag_id)
            || analyzed.template_attr_fragments.contains(frag_id)
        {
            continue;
        }
        let Some(list) = analyzed.protocol.fragments.get(frag_id) else {
            continue;
        };
        let needs_gen = list.contains_boundary
            || frag_id == analyzed.default_entry
            || has_streaming_signals(&list.fragments)
            || fragment_list_has_routes(&list.fragments)
            || has_outlet(&list.fragments);
        if needs_gen {
            emit_streaming_generator(out, analyzed, frag_id, slot, needed)?;
            streamed_slots.push((frag_id, slot));
        }
    }

    out.push_str("const _SFNS = Object.assign(Object.create(null), {");
    for (i, &(frag_id, slot)) in streamed_slots.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        push_js_string(out, frag_id);
        let _ = write!(out, ":_sf{slot}");
    }
    out.push_str("});\n");

    emit_streaming_session_class(out, analyzed);
    Ok(())
}

fn emit_zero_boundary_streaming(out: &mut String) {
    out.push_str(
        r#"function _strRecordStyleSource() { return false; }
function _strRecordTag() {}
export function streamResponse(options) {
  const entryId = (options && options.entry) || _DEF_ENTRY;
  if (!_FNS[entryId]) throw new Error("Missing fragment: " + entryId);
  let started = false, done = false, failed = false;
  return {
    start(state) {
      if (failed) throw new Error("the session is poisoned by a previous failure");
      if (started) throw new Error("the streaming response has already started");
      started = true;
      try {
        const html = _renderInternal(state, options, true);
        done = true;
        return { bytes: _enc(html), done: true };
      } catch (err) {
        failed = true;
        throw err;
      }
    },
    resume() {
      if (failed) throw new Error("the session is poisoned by a previous failure");
      throw new Error("resume called out of order: there is no pending boundary occurrence");
    },
    resumeCurrent() {
      if (failed) throw new Error("the session is poisoned by a previous failure");
      throw new Error("resumeCurrent called out of order: there is no pending boundary occurrence");
    },
    advance() {
      if (failed) throw new Error("the session is poisoned by a previous failure");
      throw new Error(done ? "the streaming response has already completed" : "advance called out of order");
    },
    update() {
      if (failed) throw new Error("the session is poisoned by a previous failure");
      throw new Error("update called outside active streaming response");
    },
  };
}
"#,
    );
}

fn has_streaming_signals(fragments: &[WebUIFragment]) -> bool {
    fragments.iter().any(|f| {
        matches!(
            f.fragment.as_ref(),
            Some(Fragment::Signal(s))
                if matches!(
                    structural_signal_value(s),
                    Some("head_start" | "body_end")
                ) || structural_signal_value(s)
                    .is_some_and(|v| v.starts_with("streaming_span_"))
        )
    })
}

fn has_outlet(fragments: &[WebUIFragment]) -> bool {
    fragments
        .iter()
        .any(|f| matches!(f.fragment.as_ref(), Some(Fragment::Outlet(_))))
}

fn emit_streaming_helpers(out: &mut String, analyzed: &AnalyzedProtocol<'_>) {
    out.push_str(
        r#"const _MAX_BOUNDARIES = 512;
const _MAX_UPDATABLE = 128;
const _MAX_SPANS = 32;
const _MAX_KEYED = 512;
function _strWrite(ctx, chunk) {
  if (ctx.str !== null && ctx.str.openActive) {
    ctx.str.openBuf += chunk;
  } else {
    ctx.out += chunk;
  }
}
function _strRecordStyleSource(st, name, inelig) {
  if ((st.activeBoundary === null && st.currentSpan === null) || !st.styleSrcScope || inelig) return false;
  const si = _SIDX[name];
  if (si === undefined) return false;
  if (_hasBit(st.sentStyles, si) || _hasBit(st.emittedStyleSrcs, si)) return false;
  _setBit(st.emittedStyleSrcs, si);
  _setBit(st.inlineStyleSrcs, si);
  return true;
}
function _strRecordTag(st, tag) {
  if (st.activeBoundary !== null) {
    if (!st.capSeen.has(tag)) {
      st.capSeen.add(tag);
      st.capTags.push(tag);
    }
    return;
  }
  if (st.openSpans.length > 0) {
    const sp = st.openSpans[st.openSpans.length - 1];
    if (!sp.capSeen.has(tag)) {
      sp.capSeen.add(tag);
      sp.capTags.push(tag);
    }
    return;
  }
  throw new Error("streaming root outside boundary: " + tag);
}
function _strRequireHead(st, before) {
  if (!st.headMarker) {
    throw new Error("streaming protocol is missing the required `head_start` signal before `" + before + "`");
  }
}
function _strRootSignalStr(ctx, tag) {
  const st = ctx.str;
  if (st.pendingSpanTag !== null) {
    if (st.pendingSpanTag !== tag) throw new Error("component root does not match pending span host: " + tag);
    st.openRootOff = st.openBuf.length;
    return "";
  }
  _strRequireHead(st, "component host");
  if (st.activeBoundary === null && st.currentSpan === null && st.pendingSpanHost === null) {
    throw new Error("streaming root outside boundary: " + tag);
  }
  let m = " data-ws";
  if (st.pendingSpanHost !== null) m += ' data-ws-span="' + st.pendingSpanHost + '"';
  if (st.activeBoundary !== null && st.currentSpan !== null) m += ' data-ws-enclosing="' + st.currentSpan + '"';
  st.pendingRoot = tag;
  return m;
}
function _strRootSignal(ctx, tag) {
  const m = _strRootSignalStr(ctx, tag);
  if (m) _strWrite(ctx, m);
}
function _strConsumeParserRoot(st, tag) {
  if (st.pendingRoot !== tag) throw new Error("mismatched streaming root for " + tag);
  st.pendingRoot = null;
}
function _strPrepGenRootStr(ctx, tag) {
  const st = ctx.str;
  _strRequireHead(st, "route component host");
  if (st.activeBoundary === null && st.currentSpan === null && st.pendingSpanHost === null) {
    throw new Error("streaming root outside boundary: " + tag);
  }
  let m = " data-ws";
  if (st.pendingSpanHost !== null) m += ' data-ws-span="' + st.pendingSpanHost + '"';
  if (st.activeBoundary !== null && st.currentSpan !== null) m += ' data-ws-enclosing="' + st.currentSpan + '"';
  st.genRootReady = true;
  return m;
}
function _strPrepGenRoot(ctx, tag) {
  ctx.out += _strPrepGenRootStr(ctx, tag);
}
function _strConsumeGenRoot(st, tag) {
  if (!st.genRootReady) throw new Error("generated streaming root missing for " + tag);
  st.genRootReady = false;
}
function _strRunBoundaryFree(ctx, fn) {
  const st = ctx.str;
  const swapSpan = st.activeBoundary === null && st.openSpans.length > 0;
  let savedTags, savedSeen, savedIss;
  if (swapSpan) {
    const sp = st.openSpans[st.openSpans.length - 1];
    savedTags = st.capTags; savedSeen = st.capSeen; savedIss = st.inlineStyleSrcs;
    st.capTags = sp.capTags; st.capSeen = sp.capSeen; st.inlineStyleSrcs = sp.inlineStyleSrcs;
  }
  try {
    return fn();
  } finally {
    if (swapSpan) {
      const sp = st.openSpans[st.openSpans.length - 1];
      sp.capTags = st.capTags; sp.capSeen = st.capSeen; sp.inlineStyleSrcs = st.inlineStyleSrcs;
      st.capTags = savedTags; st.capSeen = savedSeen; st.inlineStyleSrcs = savedIss;
    }
  }
}
function _strExpandTags(roots, reqPath) {
  const seen = new Set();
  const out = [];
  for (let i = 0; i < roots.length; i++) {
    const r = roots[i];
    const reached = _collectReachable(r, _HAS_ROUTES ? reqPath : null, null, true);
    for (let j = 0; j < reached.length; j++) {
      if (!seen.has(reached[j])) { seen.add(reached[j]); out.push(reached[j]); }
    }
  }
  return out;
}
function _binHas(arr, key) {
  let lo = 0, hi = arr.length - 1;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    const cmp = _cmpKey(arr[mid], key);
    if (cmp === 0) return true;
    if (cmp < 0) lo = mid + 1;
    else hi = mid - 1;
  }
  return false;
}
function _rsRecord(rs, k) {
  if (rs.chgAll) return;
  if (rs.chgKeys.indexOf(k) !== -1) return;
  if (rs.chgKeys.length >= 32) { rs.chgAll = true; rs.chgKeys = []; return; }
  rs.chgKeys.push(k);
}
function _rsChanged(rs, k) {
  return rs.chgAll || rs.chgKeys.indexOf(k) !== -1;
}
function _walkValBytes(root, maxVisits, reqComplete) {
  let total = 0, visits = 0;
  const stack = [root];
  while (stack.length > 0) {
    const v = stack.pop();
    visits++;
    if (visits > maxVisits) return reqComplete ? null : total;
    if (v === null || v === undefined) { total += 4; continue; }
    const t = typeof v;
    if (t === "boolean") { total += v ? 4 : 5; continue; }
    if (t === "number" || t === "bigint") { total += reqComplete ? 24 : 1; continue; }
    if (t === "string") { total += _enc(v).length + 2; continue; }
    if (Array.isArray(v)) {
      const len = v.length;
      total += 2 + (len > 0 ? len - 1 : 0);
      const rem = Math.max(0, maxVisits - (visits + stack.length));
      if (reqComplete && len > rem) return null;
      const lim = reqComplete ? len : Math.min(len, rem);
      for (let i = 0; i < lim; i++) stack.push(v[i]);
    } else if (t === "object") {
      const ks = Object.keys(v);
      let len = 0;
      for (let i = 0; i < ks.length; i++) if (v[ks[i]] !== undefined) len++;
      total += 2 + (len > 0 ? len - 1 : 0);
      const rem = Math.max(0, maxVisits - (visits + stack.length));
      if (reqComplete && len > rem) return null;
      const lim = reqComplete ? len : Math.min(len, rem);
      let pushed = 0;
      for (let i = 0; i < ks.length && pushed < lim; i++) {
        const k = ks[i];
        if (v[k] === undefined) continue;
        total += _enc(k).length + 3;
        stack.push(v[k]);
        pushed++;
      }
    }
  }
  return total;
}
function _estSavedBytes(k, v) {
  const w = _walkValBytes(v, 4096, false);
  return _enc(k).length + 4 + (w === null ? 0 : w);
}
function _boundExtraBytes(k, v) {
  const w = _walkValBytes(v, 1024, true);
  return w === null ? null : _enc(k).length + 4 + w;
}
function _ownerForTag(name) {
  const cf = _CFRAG[name];
  return cf ? cf.o : name;
}
function _ownersSubset(lhsTags, rhsTags, key) {
  let needsLazy = false;
  for (let i = 0; i < lhsTags.length; i++) {
    const owner = _ownerForTag(lhsTags[i]);
    const plan = _READS[owner];
    if (!plan) continue;
    let readsKey = false;
    for (let j = 0; j < plan.r.length; j++) {
      if (plan.r[j].k === key) { readsKey = true; break; }
    }
    if (!readsKey) continue;
    if (plan.hl) needsLazy = true;
    let found = false;
    for (let j = 0; j < rhsTags.length; j++) {
      if (_ownerForTag(rhsTags[j]) === owner) { found = true; break; }
    }
    if (!found) return null;
  }
  return needsLazy;
}
function _narrowShapeMatches(prevTags, curTags, key) {
  if (prevTags.length === curTags.length && prevTags.every((t, i) => t === curTags[i])) return true;
  const lp = _ownersSubset(prevTags, curTags, key);
  if (lp === null) return false;
  const lc = _ownersSubset(curTags, prevTags, key);
  if (lc === null) return false;
  if (!(lp || lc)) return true;
  const prevLazy = prevTags.filter((t) => _CFRAG[t] && _CFRAG[t].e);
  const curLazy = curTags.filter((t) => _CFRAG[t] && _CFRAG[t].e);
  return prevLazy.length === curLazy.length && prevLazy.every((t, i) => t === curLazy[i]);
}
function _canReuseNarrow(rs, curNarrowTags, key) {
  return _binHas(rs.narrow, key) && !_rsChanged(rs, key) && _narrowShapeMatches(rs.narrowTags, curNarrowTags, key);
}
function _planRangeStateRef(rs, s, curWhole, reqFull, reads, curNarrowKeys, curNarrowTags) {
  if (rs.seq === null || !_isObj(s) || rs.chgAll) return null;
  let objNonEmpty = false;
  const sKeys = Object.keys(s);
  for (let i = 0; i < sKeys.length; i++) { if (s[sKeys[i]] !== undefined) { objNonEmpty = true; break; } }
  if (!objNonEmpty) return null;
  if (!rs.full && rs.whole.length === 0 && rs.narrow.length === 0) return null;
  if (reqFull) {
    if (rs.full) {
      if (rs.chgKeys.length === 0) return { seq: rs.seq, delta: null, resultFull: true, nextWhole: [] };
      let hasUnchanged = false;
      for (let i = 0; i < sKeys.length; i++) {
        const k = sKeys[i];
        if (k !== "$webui" && s[k] !== undefined && !_rsChanged(rs, k)) { hasUnchanged = true; break; }
      }
      if (!hasUnchanged) return null;
      _sortKeys(rs.chgKeys);
      return { seq: rs.seq, delta: _writeSelectedState(s, 1, rs.chgKeys, null), resultFull: true, nextWhole: [] };
    }
    const retained = [];
    for (let i = 0; i < rs.whole.length; i++) {
      const k = rs.whole[i];
      if (k !== "$webui" && !_rsChanged(rs, k) && _h(s, k) && s[k] !== undefined) retained.push(k);
    }
    if (retained.length === 0) return null;
    return { seq: rs.seq, delta: _writeSelectedState(s, 2, retained, null), resultFull: true, nextWhole: [] };
  }
  if (rs.full) {
    if (reads !== null) return null;
    for (let i = 0; i < rs.chgKeys.length; i++) {
      if (!_binHas(curWhole, rs.chgKeys[i])) return null;
    }
    let savedBytes = 0, extraBytes = 0;
    for (let i = 0; i < sKeys.length; i++) {
      const k = sKeys[i];
      if (k === "$webui" || s[k] === undefined) continue;
      if (_binHas(curWhole, k)) {
        if (!_rsChanged(rs, k)) savedBytes += _estSavedBytes(k, s[k]);
      } else {
        const eb = _boundExtraBytes(k, s[k]);
        if (eb === null) return null;
        extraBytes += eb;
      }
    }
    if (savedBytes < 256 || savedBytes < extraBytes) return null;
    const dk = [];
    for (let i = 0; i < curWhole.length; i++) if (_rsChanged(rs, curWhole[i])) dk.push(curWhole[i]);
    return { seq: rs.seq, delta: dk.length === 0 ? null : _writeSelectedState(s, 1, dk, null), resultFull: true, nextWhole: [] };
  }
  for (let i = 0; i < rs.narrow.length; i++) {
    const nk = rs.narrow[i];
    if (!_binHas(curWhole, nk) && !_binHas(curNarrowKeys, nk)) return null;
  }
  const prev = rs.whole, deltaKeys = [], nextWhole = [];
  let pi = 0, ci = 0, reusedPresent = 0, extraBytes = 0, hasExtra = false;
  while (pi < prev.length || ci < curWhole.length) {
    const cmp = pi < prev.length ? (ci < curWhole.length ? _cmpKey(prev[pi], curWhole[ci]) : -1) : 1;
    if (cmp < 0) {
      const k = prev[pi++];
      if (_rsChanged(rs, k) || _binHas(curNarrowKeys, k)) return null;
      nextWhole.push(k);
      if (_h(s, k) && s[k] !== undefined) {
        hasExtra = true;
        const eb = _boundExtraBytes(k, s[k]);
        if (eb === null) return null;
        extraBytes += eb;
      }
    } else if (cmp > 0) {
      const k = curWhole[ci++];
      deltaKeys.push(k);
      nextWhole.push(k);
    } else {
      const k = curWhole[ci++];
      pi++;
      nextWhole.push(k);
      if (_rsChanged(rs, k)) deltaKeys.push(k);
      else if (_h(s, k) && s[k] !== undefined) reusedPresent++;
    }
  }
  let savedBytes = 0;
  if (hasExtra && reusedPresent > 0) {
    const target = extraBytes > 256 ? extraBytes : 256;
    let p2 = 0, c2 = 0;
    while (p2 < prev.length && c2 < curWhole.length) {
      const cmp = _cmpKey(prev[p2], curWhole[c2]);
      if (cmp < 0) p2++;
      else if (cmp > 0) c2++;
      else {
        const k = curWhole[c2++];
        p2++;
        if (_rsChanged(rs, k) || !_h(s, k) || s[k] === undefined) continue;
        savedBytes += _estSavedBytes(k, s[k]);
        if (savedBytes >= target) break;
      }
    }
  }
  let reusedNarrow = 0, remNarrow = 0;
  for (let i = 0; i < curNarrowKeys.length; i++) {
    const nk = curNarrowKeys[i];
    if (_canReuseNarrow(rs, curNarrowTags, nk)) {
      if (_h(s, nk) && s[nk] !== undefined) reusedNarrow++;
    } else {
      remNarrow++;
    }
  }
  if (reusedPresent === 0 && reusedNarrow === 0) return null;
  if (hasExtra && (savedBytes < 256 || savedBytes < extraBytes)) return null;
  if (reads !== null && reusedNarrow > 0) {
    const kept = [];
    for (let i = 0; i < reads.keys.length; i++) {
      const rk = reads.keys[i];
      if (_canReuseNarrow(rs, curNarrowTags, rk)) delete reads.roots[rk];
      else kept.push(rk);
    }
    reads.keys = kept;
  }
  const hasNarrowDelta = remNarrow > 0 && reads !== null && reads.keys.length > 0;
  let delta = null;
  if (hasNarrowDelta) delta = _writeSelectedState(s, 1, deltaKeys, reads);
  else if (deltaKeys.length > 0) delta = _writeSelectedState(s, 1, deltaKeys, null);
  return { seq: rs.seq, delta, resultFull: false, nextWhole };
}
function _strScriptOpen(ctx) {
  let s = '<script type="application/json" data-webui-boundary';
  if (ctx.nonce !== null) s += ' nonce="' + _e(ctx.nonce) + '"';
  return s;
}
function _strEmitRangeRecord(ctx, kind, target, declId, enclosingSpan, updatable) {
  const st = ctx.str;
  const firstCheckpoint = !st.bootstrapSent;
  // Commit captured rendered tags into cumulative streaming inventory and encode only this checkpoint's delta.
  const invDelta = [];
  for (let i = 0; i < st.capTags.length; i++) {
    const idx = _CIDX[st.capTags[i]];
    if (idx !== undefined && !_hasBit(st.inventory, idx)) {
      _setBit(st.inventory, idx);
      _setBit(invDelta, idx);
    }
  }
  const allTags = _strExpandTags(st.capTags, ctx.reqPath);
  const newTmplTags = [];
  for (let i = 0; i < allTags.length; i++) {
    const tag = allTags[i], idx = _CIDX[tag];
    if (idx !== undefined) {
      if (!_hasBit(st.sentTmpl, idx)) { _setBit(st.sentTmpl, idx); newTmplTags.push(tag); }
    } else {
      newTmplTags.push(tag);
    }
  }
  const surf = _collectStateSurface(allTags, true);
  const reqFull = surf.mode === 0;
"#,
    );

    if analyzed.flags.has_hydration_reads {
        out.push_str(
            "  const reads = reqFull ? null : _selectReadPlans(allTags, surf.keys, false);\n",
        );
    } else {
        out.push_str("  const reads = null;\n");
    }

    out.push_str(
        r#"  const hasNarrow = reads !== null;
  const curNarrowKeys = hasNarrow ? reads.keys.slice() : [];
  const curNarrowTags = [];
  if (hasNarrow) {
    for (let i = 0; i < allTags.length; i++) {
      const nm = allTags[i], cf = _CFRAG[nm];
      const rel = cf ? (cf.e || _h(_READS, cf.o)) : _h(_READS, nm);
      if (rel) curNarrowTags.push(nm);
    }
    _sortKeys(curNarrowTags);
    let w = 0;
    for (let i = 0; i < curNarrowTags.length; i++) {
      if (i === 0 || curNarrowTags[i] !== curNarrowTags[i - 1]) curNarrowTags[w++] = curNarrowTags[i];
    }
    curNarrowTags.length = w;
  }
  const seq = st.nextSeq;
  const planned = _planRangeStateRef(st.rs, ctx.s, surf.keys, reqFull, reads, curNarrowKeys, curNarrowTags);
  let stateRef = null, stateDelta = null, stateJson = null;
  if (planned !== null) {
    stateRef = planned.seq;
    stateDelta = planned.delta;
  } else {
    stateJson = _writeSelectedState(ctx.s, surf.mode, surf.keys, reads);
  }
  let chainJson = [];
  if (firstCheckpoint && _HAS_ROUTES) {
    const entries = _ensureChain(ctx).entries;
    chainJson = new Array(entries.length);
    for (let i = 0; i < entries.length; i++) chainJson[i] = _chainEntryJson(entries[i]);
  }
  const cssHrefs = [], styleSpecs = [], deferredMods = [];
  if (_CSS_MASK & 5) {
    for (let i = 0; i < newTmplTags.length; i++) {
      const name = newTmplTags[i], c = _COMP[name];
      if (!c) continue;
      const st = c.cs !== undefined ? c.cs : _CSS_STRAT;
      if (st === 0 && c.href) {
        cssHrefs.push(c.href);
      } else if (st === 2 && c.muri) {
        styleSpecs.push(name);
        const idx = _CIDX[name];
        if (idx === undefined || !_hasBit(ctx.rc, idx)) deferredMods.push([name, c.muri]);
      }
    }
  }
  const styleRoots = firstCheckpoint ? [ctx.entryId].concat(newTmplTags) : newTmplTags;
  const styles = _collectStyleDelta(styleRoots, st.sentStyles, st.inlineStyleSrcs, true);
  st.inlineStyleSrcs = [];
"#,
    );

    if analyzed.flags.has_style_only_inlined && (analyzed.uses_link || analyzed.uses_module) {
        out.push_str(
            "  _addStyleOnlyInlined(ctx, styles.resNames, cssHrefs, styleSpecs, deferredMods);\n",
        );
    }

    out.push_str(
        r#"  for (let i = 0; i < styles.resNames.length; i++) {
    const si = _SIDX[styles.resNames[i]];
    if (si !== undefined) _setBit(st.sentStyles, si);
  }
  const styleInv = _styleInvHex(styles.resNames);
  const templatesJson = _HYDRATION ? _buildBootstrapTemplatesJson(newTmplTags) : null;
  const invHex = _encTrimInv(invDelta);
  ctx.out += _strScriptOpen(ctx) + ">[" + seq + "," + kind + "," + target + "," + _writeBootstrapJson({
    styleInv,
    ab: firstCheckpoint ? ctx.ab : null,
    docLinkRoot: (firstCheckpoint && _HAS_ROUTES && (_CSS_MASK & 1)) ? ctx.entryId : null,
    declId,
    enclosingSpan,
    chain: chainJson,
    stylesJson: styles.json,
    cssHrefs,
    inv: invHex,
    nonce: ctx.nonce,
    stateRef,
    stateDelta,
    stateJson,
    styleSpecs,
    templatesJson,
    virtualSeeds: null,
  }) + "]</script>";
  if (deferredMods.length > 0) ctx.out += _emitBatchImportmap(deferredMods, ctx.nonce);
  ctx.out += "<webui-hydrate></webui-hydrate>";

  if (updatable) {
    // Update plan = authored hydration keys + navigation/template keys.
    let uFull = reqFull;
    const uKeys = reqFull ? [] : surf.keys.slice();
    if (!uFull) {
      const keySet = new Set(uKeys);
      for (let i = 0; i < allTags.length; i++) {
        const name = allTags[i], cf = _CFRAG[name], c = _COMP[cf ? cf.o : name];
        if (!c) { uFull = true; break; }
        const nm = cf ? cf.sm : c.nm;
        const nk = cf ? cf.sk : c.nk;
        if (nm === 2) { uFull = true; break; }
        if (nm === 1 || (nm === null && nk.length > 0)) {
          for (let j = 0; j < nk.length; j++) keySet.add(nk[j]);
        }
      }
      if (!uFull) {
        const sorted = _sortKeys(Array.from(keySet));
        uKeys.length = 0;
        for (let i = 0; i < sorted.length; i++) uKeys.push(sorted[i]);
      } else {
        uKeys.length = 0;
      }
    }
    st.updatePlans[target] = { full: uFull, keys: uKeys, tags: allTags.slice() };
  }

  const rs = st.rs;
  rs.seq = seq;
  rs.chgAll = false;
  rs.chgKeys = [];
  if (planned !== null && planned.resultFull) {
    rs.full = true;
    rs.whole = [];
    rs.narrow = [];
    rs.narrowTags = [];
  } else if (planned !== null) {
    rs.full = false;
    rs.whole = planned.nextWhole;
    rs.narrow = hasNarrow ? curNarrowKeys : [];
    rs.narrowTags = hasNarrow ? curNarrowTags : [];
  } else {
    rs.full = reqFull;
    rs.whole = reqFull ? [] : surf.keys.slice();
    rs.narrow = (!reqFull && hasNarrow) ? curNarrowKeys : [];
    rs.narrowTags = (!reqFull && hasNarrow) ? curNarrowTags : [];
  }
  st.capTags = [];
  st.capSeen = new Set();
  st.bootstrapSent = true;
  st.nextSeq++;
}
function _strEmitTerminal(ctx) {
  const st = ctx.str;
  ctx.out += _strScriptOpen(ctx) + ">[" + st.nextSeq + ",4,0,{}]</script><webui-hydrate></webui-hydrate>";
  st.nextSeq++;
  st.bodyEnded = true;
}
"#,
    );
}

fn emit_streaming_generator<'a>(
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

    let scope = if is_entry && !is_component {
        LexicalScope::entry()
    } else if is_component {
        LexicalScope::component()
    } else {
        LexicalScope::dynamic_fragment()
    };

    let _ = writeln!(out, "function* _sf{slot}(ctx, loc, lp) {{");
    if scope.has_locals {
        out.push_str("  const _lo = loc !== null;\n");
    }
    out.push_str("  let s = ctx.s, _so = ctx._so;\n");
    if has_routes {
        out.push_str("  const _br = _bestRoute(_FGRAPH[");
        push_js_string(out, frag_id);
        out.push_str("].r, ctx.reqPath, ctx.routeBase);\n");
    }

    let mut g = StreamGen {
        out,
        analyzed,
        needed,
        temp_id: 0,
    };
    let mut route_counter = 0usize;

    for item in fragments {
        match item.fragment.as_ref() {
            Some(Fragment::Raw(raw)) => {
                g.out.push_str("  _strWrite(ctx, ");
                push_js_string(g.out, &raw.value);
                g.out.push_str(");\n");
            }
            Some(Fragment::Signal(sig)) => {
                emit_streaming_signal(g.out, g.analyzed, sig, &scope, &mut g.temp_id);
            }
            Some(Fragment::Attribute(attr)) => {
                emit_streaming_attribute(g.out, g.analyzed, attr, &scope, &mut g.temp_id)?;
            }
            Some(Fragment::Component(comp)) => {
                emit_streaming_component(g.out, g.analyzed, comp, &mut g.temp_id)?;
            }
            Some(Fragment::IfCond(if_cond)) => {
                emit_streaming_if(&mut g, if_cond, &scope)?;
            }
            Some(Fragment::ForLoop(for_loop)) => {
                emit_streaming_for(&mut g, for_loop, &scope)?;
            }
            Some(Fragment::Boundary(boundary)) => {
                emit_streaming_boundary(g.out, boundary, &scope, &mut g.temp_id)?;
            }
            Some(Fragment::BoundaryEnd(declaration_id)) => {
                emit_streaming_boundary_end(g.out, *declaration_id);
            }
            Some(Fragment::Route(_)) => {
                let ri = route_counter;
                route_counter += 1;
                g.out.push_str("  yield* _strRenderRoute(ctx, _FGRAPH[");
                push_js_string(g.out, frag_id);
                let _ = writeln!(g.out, "].r[{ri}], _br); s = ctx.s; _so = ctx._so;");
            }
            Some(Fragment::Outlet(outlet)) => {
                let _ = writeln!(
                    g.out,
                    "  yield* _strRenderOutlet(ctx, {}); s = ctx.s; _so = ctx._so;",
                    outlet.streaming_style_source
                );
            }
            Some(Fragment::Plugin(_)) | None => {}
        }
    }

    g.out.push_str("}\n");
    Ok(())
}

fn emit_streaming_signal(
    out: &mut String,
    analyzed: &AnalyzedProtocol<'_>,
    sig: &WebUIFragmentSignal,
    scope: &LexicalScope<'_>,
    temp_id: &mut usize,
) {
    if let Some(structural) = structural_signal_value(sig) {
        if structural == "head_start" {
            out.push_str("  if (ctx.str.headMarker) throw new Error(\"duplicate head_start\");\n");
            out.push_str("  ctx.out += '<meta name=\"webui-streaming\" content=\"1\">';\n");
            out.push_str("  ctx.str.headMarker = true;\n");
            return;
        }
        if structural == "head_end" {
            out.push_str("  _strRequireHead(ctx.str, \"head_end\");\n");
            out.push_str("  _strWrite(ctx, _emitHeadEnd(ctx, s));\n");
            return;
        }
        if structural == "body_start" {
            out.push_str("  _strRequireHead(ctx.str, \"body_start\");\n");
            out.push_str("  _strWrite(ctx, _emitBodyStart(ctx));\n");
            return;
        }
        if structural == "body_end" {
            out.push_str("  _strRequireHead(ctx.str, \"body_end\");\n");
            out.push_str("  if (ctx.str.activeBoundary !== null) throw new Error(\"body_end while boundary active\");\n");
            out.push_str("  if (ctx.bodyInject !== null) ctx.out += ctx.bodyInject;\n");
            out.push_str("  if (ctx.inj.be !== null) ctx.out += ctx.inj.be;\n");
            out.push_str("  _strEmitTerminal(ctx);\n");
            out.push_str("  ctx.bodyEndEmitted = true;\n");
            return;
        }
        if let Some(root) = structural.strip_prefix("shadow_styles:") {
            out.push_str(
                "  _strRunBoundaryFree(ctx, () => { _strWrite(ctx, _emitStyleClosure(ctx, ",
            );
            push_js_string(out, root);
            out.push_str(", 0)); });\n");
            return;
        }
        if let Some(tag) = structural.strip_prefix("streaming_span_start:") {
            out.push_str("  if (ctx.str.pendingSpanTag !== null) throw new Error(\"nested component opening\");\n");
            out.push_str("  ctx.str.openBuf = \"\"; ctx.str.openActive = true; ctx.str.openRootOff = -1; ctx.str.pendingSpanTag = ");
            push_js_string(out, tag);
            out.push_str(";\n");
            return;
        }
        if let Some(tag) = structural.strip_prefix("streaming_span_end:") {
            out.push_str("  _strFinishSpan(ctx, ");
            push_js_string(out, tag);
            out.push_str(");\n");
            return;
        }
        if let Some(tag) = structural.strip_prefix("streaming_root:") {
            out.push_str("  _strRootSignal(ctx, ");
            push_js_string(out, tag);
            out.push_str(");\n");
            return;
        }
        return;
    }

    let resolved = emit_resolve_expr(&sig.value, scope);
    if sig.raw {
        if analyzed.hydration && !sig.raw_text_context {
            let rvar = format!("_sri{}", *temp_id);
            *temp_id += 1;
            let _ = writeln!(out, "  const {rvar} = ctx.ri++;");
            let _ = writeln!(
                out,
                "  _strWrite(ctx, \"<!--w\" + {rvar} + \"-->\" + _rt({resolved}) + \"<!--/w\" + {rvar} + \"-->\");"
            );
        } else {
            let _ = writeln!(out, "  _strWrite(ctx, _rt({resolved}));");
        }
    } else {
        let _ = writeln!(out, "  _strWrite(ctx, _et({resolved}));");
    }
}

fn emit_streaming_attribute(
    out: &mut String,
    analyzed: &AnalyzedProtocol<'_>,
    attr: &WebUIFragmentAttribute,
    scope: &LexicalScope<'_>,
    temp_id: &mut usize,
) -> Result<(), CodegenError> {
    if attr.attr_start {
        out.push_str("  ctx.ca = Object.create(null); ctx.col = true;\n");
    }

    if let Some(cond) = attr.condition_tree.as_ref() {
        let cond_expr = emit_condition_expr(cond, scope)?;
        let bvar = format!("_sb{}", *temp_id);
        *temp_id += 1;
        let _ = writeln!(out, "  const {bvar} = {cond_expr};");
        if !attr.attr_skip {
            out.push_str("  if (ctx.col) ctx.ca[");
            push_js_string(out, &component_prop_name(attr));
            let _ = writeln!(out, "] = {bvar};");
        }
        out.push_str(&format!("  if ({bvar}) _strWrite(ctx, "));
        push_js_string(out, &format!(" {}", attr.name));
        out.push_str(");\n");
        return Ok(());
    }

    if !attr.template.is_empty() {
        let list = analyzed
            .protocol
            .fragments
            .get(&attr.template)
            .ok_or_else(|| {
                CodegenError::InvalidProtocol(format!(
                    "missing template attribute `{}`",
                    attr.template
                ))
            })?;
        let mut parts = Vec::new();
        for f in &list.fragments {
            match f.fragment.as_ref() {
                Some(Fragment::Raw(r)) => {
                    let mut lit = String::new();
                    push_js_string(&mut lit, &r.value);
                    parts.push(lit);
                }
                Some(Fragment::Signal(s)) => {
                    parts.push(format!("_rt({})", emit_resolve_expr(&s.value, scope)));
                }
                _ => {}
            }
        }
        let raw_expr = if parts.is_empty() {
            "\"\"".to_owned()
        } else {
            format!("({})", parts.join("+"))
        };
        let tvar = format!("_st{}", *temp_id);
        *temp_id += 1;
        let _ = writeln!(out, "  const {tvar} = {raw_expr};");
        if !attr.attr_skip {
            out.push_str("  if (ctx.col) ctx.ca[");
            push_js_string(out, &component_prop_name(attr));
            let _ = writeln!(out, "] = {tvar};");
        }
        out.push_str("  _strWrite(ctx, ");
        push_js_string(out, &format!(" {}=\"", attr.name));
        let _ = writeln!(out, " + _e({tvar}) + '\"');");
        return Ok(());
    }

    if attr.raw_value {
        if !attr.attr_skip {
            out.push_str("  if (ctx.col) ctx.ca[");
            push_js_string(out, &component_prop_name(attr));
            out.push_str("] = ");
            push_js_string(out, &attr.value);
            out.push_str(";\n");
        }
        out.push_str("  _strWrite(ctx, ");
        push_js_string(
            out,
            &format!(" {}=\"{}\"", attr.name, html_escape(&attr.value)),
        );
        out.push_str(");\n");
        return Ok(());
    }

    if attr.value.is_empty() {
        return Ok(());
    }

    let resolved = emit_resolve_expr(&attr.value, scope);
    let vvar = format!("_sv{}", *temp_id);
    *temp_id += 1;
    let _ = writeln!(out, "  const {vvar} = {resolved};");
    if !attr.attr_skip {
        out.push_str("  if (ctx.col) ctx.ca[");
        push_js_string(out, &component_prop_name(attr));
        let _ = writeln!(out, "] = {vvar} === undefined ? _ABS : {vvar};");
    }
    if !attr.complex {
        if attr.name == "value" {
            let _ = writeln!(out, "  _strWrite(ctx, _dav({vvar}));");
        } else {
            out.push_str("  _strWrite(ctx, _a(");
            push_js_string(out, &format!(" {}=\"", attr.name));
            let _ = writeln!(out, ", {vvar}));");
        }
    }
    Ok(())
}

fn emit_streaming_component(
    out: &mut String,
    analyzed: &AnalyzedProtocol<'_>,
    comp: &WebUIFragmentComponent,
    temp_id: &mut usize,
) -> Result<(), CodegenError> {
    let tag = comp.fragment_id.as_str();
    let target_slot = analyzed
        .fragment_slots
        .get(tag)
        .copied()
        .ok_or_else(|| CodegenError::InvalidProtocol(format!("missing component `{tag}`")))?;
    let target_list = analyzed
        .protocol
        .fragments
        .get(tag)
        .ok_or_else(|| CodegenError::InvalidProtocol(format!("missing component `{tag}`")))?;

    if !target_list.contains_boundary {
        // Delegate boundary-free component straight to fast AOT `_fN`!
        let pvar = format!("_sp{}", *temp_id);
        let ssvar = format!("_sss{}", *temp_id);
        *temp_id += 1;
        let _ = writeln!(
            out,
            "  const {pvar} = ctx.col ? (ctx.col = false, ctx.ca) : null;"
        );
        let owns = analyzed.component_owns_css_tree(tag);
        let bit_idx = analyzed.component_index.get(tag).copied();
        let _ = writeln!(out, "  _strRunBoundaryFree(ctx, () => {{");
        out.push_str("    _strConsumeParserRoot(ctx.str, ");
        push_js_string(out, tag);
        out.push_str("); _strRecordTag(ctx.str, ");
        push_js_string(out, tag);
        out.push_str(");\n");
        let suppress = !comp.streaming_style_source && analyzed.uses_style;
        if suppress {
            let _ = writeln!(
                out,
                "    const {ssvar} = ctx.str.styleSrcScope; ctx.str.styleSrcScope = false;"
            );
        }
        if analyzed
            .components
            .get(tag)
            .is_some_and(|c| c.css_strategy == CssStrategy::Module)
        {
            out.push_str("    _strWrite(ctx, _emitCssModule(ctx, ");
            push_js_string(out, tag);
            out.push_str("));\n");
        }
        if let Some(idx) = bit_idx {
            let _ = writeln!(out, "    ctx.rc[{}] |= {};", idx >> 3, 1u32 << (idx & 7));
        }
        if owns {
            out.push_str("    ctx.ssr.push({ tag: ");
            push_js_string(out, tag);
            out.push_str(", routed: [] });\n");
        }
        let _ = writeln!(
            out,
            "    _strWrite(ctx, _f{target_slot}(ctx, s, _so, {pvar}, null));"
        );
        if owns {
            out.push_str("    ctx.ssr.pop();\n");
        }
        if suppress {
            let _ = writeln!(out, "    ctx.str.styleSrcScope = {ssvar};");
        }
        out.push_str("  });\n");
        return Ok(());
    }

    // Boundary-bearing component: handle span commit & yield* into `_sf{slot}`.
    let pvar = format!("_sp{}", *temp_id);
    let ssvar = format!("_sss{}", *temp_id);
    *temp_id += 1;
    let owns = analyzed.component_owns_css_tree(tag);
    let bit_idx = analyzed.component_index.get(tag).copied();
    let _ = writeln!(
        out,
        "  const {pvar} = ctx.col ? (ctx.col = false, ctx.ca) : null;"
    );
    out.push_str("  _strBeginComponent(ctx, ");
    push_js_string(out, tag);
    out.push_str(");\n");
    if analyzed
        .components
        .get(tag)
        .is_some_and(|c| c.css_strategy == CssStrategy::Module)
    {
        out.push_str("  _strWrite(ctx, _emitCssModule(ctx, ");
        push_js_string(out, tag);
        out.push_str("));\n");
    }
    if let Some(idx) = bit_idx {
        let _ = writeln!(out, "  ctx.rc[{}] |= {};", idx >> 3, 1u32 << (idx & 7));
    }
    if owns {
        out.push_str("  ctx.ssr.push({ tag: ");
        push_js_string(out, tag);
        out.push_str(", routed: [] });\n");
    }
    let _ = writeln!(
        out,
        "  const {ssvar} = ctx.str.styleSrcScope; ctx.str.styleSrcScope = {ssvar} && {};",
        comp.streaming_style_source
    );
    let _ = writeln!(
        out,
        "  yield* _sf{target_slot}(ctx, {pvar}, null); s = ctx.s; _so = ctx._so;"
    );
    let _ = writeln!(out, "  ctx.str.styleSrcScope = {ssvar};");
    if owns {
        out.push_str("  ctx.ssr.pop();\n");
    }
    Ok(())
}

fn emit_streaming_if<'a>(
    g: &mut StreamGen<'a, '_>,
    if_cond: &'a WebUIFragmentIf,
    scope: &LexicalScope<'a>,
) -> Result<(), CodegenError> {
    let analyzed = g.analyzed;
    let cond = if_cond.condition.as_ref().ok_or_else(|| {
        CodegenError::InvalidProtocol(format!(
            "if fragment `{}` missing condition",
            if_cond.fragment_id
        ))
    })?;
    let cond_expr = emit_condition_expr(cond, scope)?;
    let target_list = analyzed
        .protocol
        .fragments
        .get(&if_cond.fragment_id)
        .ok_or_else(|| {
            CodegenError::InvalidProtocol(format!("missing if target `{}`", if_cond.fragment_id))
        })?;

    if analyzed.hydration {
        g.out.push_str("  _strWrite(ctx, \"<!--wc-->\");\n");
    }
    let _ = writeln!(g.out, "  if ({cond_expr}) {{");
    if if_cond.lazy {
        g.out.push_str("    _strRecordTag(ctx.str, ");
        push_js_string(g.out, &if_cond.fragment_id);
        g.out
            .push_str(");\n    _strWrite(ctx, _emitStyleClosure(ctx, ");
        push_js_string(g.out, &if_cond.fragment_id);
        g.out.push_str(", 2));\n");
    }
    if target_list.contains_boundary {
        let slot = analyzed
            .fragment_slots
            .get(if_cond.fragment_id.as_str())
            .copied()
            .ok_or_else(|| {
                CodegenError::InvalidProtocol(format!("missing slot `{}`", if_cond.fragment_id))
            })?;
        let loc_arg = if scope.has_locals { "loc" } else { "null" };
        let lp_arg = scope.dynamic_loop_var.unwrap_or("null");
        let _ = writeln!(
            g.out,
            "    yield* _sf{slot}(ctx, {loc_arg}, {lp_arg}); s = ctx.s; _so = ctx._so;"
        );
    } else if analyzed
        .inline_fragments
        .contains(if_cond.fragment_id.as_str())
    {
        // Inline non-boundary sub-fragment inside streaming generator.
        let inner_slot_body =
            emit_inline_streaming_non_boundary(analyzed, &target_list.fragments, scope, g.needed)?;
        g.out.push_str("    _strRunBoundaryFree(ctx, () => {\n");
        g.out.push_str(&inner_slot_body);
        g.out.push_str("    });\n");
    } else {
        let slot = analyzed
            .fragment_slots
            .get(if_cond.fragment_id.as_str())
            .copied()
            .ok_or_else(|| {
                CodegenError::InvalidProtocol(format!("missing slot `{}`", if_cond.fragment_id))
            })?;
        g.needed.insert(if_cond.fragment_id.as_str());
        let loc_arg = if scope.has_locals { "loc" } else { "null" };
        let lp_arg = scope.dynamic_loop_var.unwrap_or("null");
        let _ = writeln!(
            g.out,
            "    _strRunBoundaryFree(ctx, () => {{ _strWrite(ctx, _f{slot}(ctx, s, _so, {loc_arg}, {lp_arg})); }});"
        );
    }
    g.out.push_str("  }\n");
    if analyzed.hydration {
        g.out.push_str("  _strWrite(ctx, \"<!--/wc-->\");\n");
    }
    Ok(())
}

fn emit_streaming_for<'a>(
    g: &mut StreamGen<'a, '_>,
    for_loop: &'a WebUIFragmentFor,
    scope: &LexicalScope<'a>,
) -> Result<(), CodegenError> {
    let analyzed = g.analyzed;
    let collection_expr = emit_resolve_expr(&for_loop.collection, scope);
    let target_list = analyzed
        .protocol
        .fragments
        .get(&for_loop.fragment_id)
        .ok_or_else(|| {
            CodegenError::InvalidProtocol(format!("missing for target `{}`", for_loop.fragment_id))
        })?;
    let arr_var = format!("_sa{}", g.temp_id);
    let idx_var = format!("_si{}", g.temp_id);
    let val_var = format!("_sl{}", g.temp_id);
    g.temp_id += 1;

    if analyzed.hydration {
        g.out.push_str("  _strWrite(ctx, \"<!--wr-->\");\n");
    }
    let _ = write!(g.out, "  const {arr_var} = _arr({collection_expr}, ");
    push_js_string(g.out, &for_loop.collection);
    g.out.push_str(");\n");
    let _ = writeln!(
        g.out,
        "  if ({arr_var} !== null) {{ ctx.str.openRepeats++; try {{ for (let {idx_var} = 0; {idx_var} < {arr_var}.length; {idx_var}++) {{"
    );
    let _ = writeln!(g.out, "    const {val_var} = {arr_var}[{idx_var}];");
    if analyzed.hydration {
        g.out.push_str("    _strWrite(ctx, \"<!--wi-->\");\n");
    }
    let loc_arg = if scope.has_locals { "loc" } else { "null" };
    let lp_outer = scope.dynamic_loop_var.unwrap_or("null");
    if target_list.contains_boundary {
        return Err(CodegenError::InvalidProtocol(format!(
            "boundary cannot execute inside repeat `{}`",
            for_loop.fragment_id
        )));
    } else if analyzed
        .inline_fragments
        .contains(for_loop.fragment_id.as_str())
    {
        let mut inner_scope = scope.clone();
        let obj_var = format!("_slo{}", g.temp_id);
        g.temp_id += 1;
        let _ = writeln!(
            g.out,
            "    const {obj_var} = {val_var} !== null && typeof {val_var} === \"object\" && !Array.isArray({val_var});"
        );
        inner_scope.push_loop(&for_loop.item, val_var, obj_var);
        let body = emit_inline_streaming_non_boundary(
            analyzed,
            &target_list.fragments,
            &inner_scope,
            g.needed,
        )?;
        g.out.push_str("    _strRunBoundaryFree(ctx, () => {\n");
        g.out.push_str(&body);
        g.out.push_str("    });\n");
    } else {
        let slot = analyzed
            .fragment_slots
            .get(for_loop.fragment_id.as_str())
            .copied()
            .ok_or_else(|| {
                CodegenError::InvalidProtocol(format!("missing slot `{}`", for_loop.fragment_id))
            })?;
        g.needed.insert(for_loop.fragment_id.as_str());
        g.out
            .push_str("    _strRunBoundaryFree(ctx, () => { _strWrite(ctx, _f");
        let _ = write!(g.out, "{slot}(ctx, s, _so, {loc_arg}, {{n:");
        push_js_string(g.out, &for_loop.item);
        let _ = writeln!(g.out, ",v:{val_var},p:{lp_outer}}})); }});");
    }
    g.out
        .push_str("  } } finally { ctx.str.openRepeats--; } }\n");
    if analyzed.hydration {
        g.out.push_str("  _strWrite(ctx, \"<!--/wr-->\");\n");
    }
    Ok(())
}

/// Emit an inline non-boundary fragment body inside a streaming generator
/// iteratively (handles arbitrary nested inlined `<if>`/`<for>` without recursion,
/// stopping inlining at cyclic, shared, or depth-capped edges).
fn emit_inline_streaming_non_boundary<'a>(
    analyzed: &AnalyzedProtocol<'a>,
    fragments: &'a [WebUIFragment],
    scope: &LexicalScope<'a>,
    needed: &mut BTreeSet<&'a str>,
) -> Result<String, CodegenError> {
    let mut buf = String::new();
    let mut temp_id = 1000usize;
    enum Step<'a> {
        Slice(&'a [WebUIFragment], usize, LexicalScope<'a>, usize),
        CloseIf,
        CloseFor,
    }
    let mut stack = vec![Step::Slice(fragments, 0, scope.clone(), 1)];
    while let Some(step) = stack.pop() {
        match step {
            Step::CloseIf => {
                buf.push_str("    }\n");
                if analyzed.hydration {
                    buf.push_str("    _strWrite(ctx, \"<!--/wc-->\");\n");
                }
            }
            Step::CloseFor => {
                buf.push_str("    }\n");
                if analyzed.hydration {
                    buf.push_str("    _strWrite(ctx, \"<!--/wr-->\");\n");
                }
            }
            Step::Slice(frags, idx, cur_scope, depth) => {
                let mut i = idx;
                while i < frags.len() {
                    match frags[i].fragment.as_ref() {
                        Some(Fragment::Raw(r)) => {
                            buf.push_str("      _strWrite(ctx, ");
                            push_js_string(&mut buf, &r.value);
                            buf.push_str(");\n");
                            i += 1;
                        }
                        Some(Fragment::Signal(s)) => {
                            emit_streaming_signal(&mut buf, analyzed, s, &cur_scope, &mut temp_id);
                            i += 1;
                        }
                        Some(Fragment::Attribute(a)) => {
                            emit_streaming_attribute(
                                &mut buf,
                                analyzed,
                                a,
                                &cur_scope,
                                &mut temp_id,
                            )?;
                            i += 1;
                        }
                        Some(Fragment::Component(c)) => {
                            emit_streaming_component(&mut buf, analyzed, c, &mut temp_id)?;
                            i += 1;
                        }
                        Some(Fragment::IfCond(ic)) => {
                            let cond = ic.condition.as_ref().ok_or_else(|| {
                                CodegenError::InvalidProtocol("if missing condition".to_owned())
                            })?;
                            let ce = emit_condition_expr(cond, &cur_scope)?;
                            if analyzed.hydration {
                                buf.push_str("      _strWrite(ctx, \"<!--wc-->\");\n");
                            }
                            let _ = writeln!(buf, "      if ({ce}) {{");
                            let inline_body = if depth < MAX_INLINE_DEPTH
                                && analyzed.inline_fragments.contains(ic.fragment_id.as_str())
                            {
                                analyzed.protocol.fragments.get(&ic.fragment_id)
                            } else {
                                None
                            };
                            if let Some(body) = inline_body {
                                stack.push(Step::Slice(frags, i + 1, cur_scope.clone(), depth));
                                stack.push(Step::CloseIf);
                                stack.push(Step::Slice(&body.fragments, 0, cur_scope, depth + 1));
                                break;
                            }
                            let slot = analyzed
                                .fragment_slots
                                .get(ic.fragment_id.as_str())
                                .copied()
                                .ok_or_else(|| {
                                    CodegenError::InvalidProtocol(format!(
                                        "missing if target `{}`",
                                        ic.fragment_id
                                    ))
                                })?;
                            needed.insert(ic.fragment_id.as_str());
                            let loc_arg = if cur_scope.has_locals { "loc" } else { "null" };
                            let lp_arg = build_dynamic_loop_arg(&cur_scope);
                            let _ = writeln!(
                                buf,
                                "        _strWrite(ctx, _f{slot}(ctx, s, _so, {loc_arg}, {lp_arg}));"
                            );
                            buf.push_str("      }\n");
                            if analyzed.hydration {
                                buf.push_str("      _strWrite(ctx, \"<!--/wc-->\");\n");
                            }
                            i += 1;
                        }
                        Some(Fragment::ForLoop(fl)) => {
                            let col = emit_resolve_expr(&fl.collection, &cur_scope);
                            let av = format!("_ia{temp_id}");
                            let iv = format!("_ii{temp_id}");
                            let vv = format!("_il{temp_id}");
                            let ov = format!("_ilo{temp_id}");
                            temp_id += 1;
                            if analyzed.hydration {
                                buf.push_str("      _strWrite(ctx, \"<!--wr-->\");\n");
                            }
                            let _ = write!(buf, "      const {av} = _arr({col}, ");
                            push_js_string(&mut buf, &fl.collection);
                            let _ = writeln!(
                                buf,
                                ");\n      if ({av} !== null) for (let {iv} = 0; {iv} < {av}.length; {iv}++) {{"
                            );
                            let _ = writeln!(buf, "        const {vv} = {av}[{iv}];");
                            if analyzed.hydration {
                                buf.push_str("        _strWrite(ctx, \"<!--wi-->\");\n");
                            }
                            let inline_body = if depth < MAX_INLINE_DEPTH
                                && analyzed.inline_fragments.contains(fl.fragment_id.as_str())
                            {
                                analyzed.protocol.fragments.get(&fl.fragment_id)
                            } else {
                                None
                            };
                            if let Some(body) = inline_body {
                                let _ = writeln!(
                                    buf,
                                    "        const {ov} = {vv} !== null && typeof {vv} === \"object\" && !Array.isArray({vv});"
                                );
                                let mut next_scope = cur_scope.clone();
                                next_scope.push_loop(&fl.item, vv, ov);
                                stack.push(Step::Slice(frags, i + 1, cur_scope, depth));
                                stack.push(Step::CloseFor);
                                stack.push(Step::Slice(&body.fragments, 0, next_scope, depth + 1));
                                break;
                            }
                            let slot = analyzed
                                .fragment_slots
                                .get(fl.fragment_id.as_str())
                                .copied()
                                .ok_or_else(|| {
                                    CodegenError::InvalidProtocol(format!(
                                        "missing for target `{}`",
                                        fl.fragment_id
                                    ))
                                })?;
                            needed.insert(fl.fragment_id.as_str());
                            let loc_arg = if cur_scope.has_locals { "loc" } else { "null" };
                            let lp_outer = build_dynamic_loop_arg(&cur_scope);
                            let _ = write!(
                                buf,
                                "        _strWrite(ctx, _f{slot}(ctx, s, _so, {loc_arg}, {{n:"
                            );
                            push_js_string(&mut buf, &fl.item);
                            let _ = writeln!(buf, ",v:{vv},p:{lp_outer}}}));");
                            buf.push_str("      }\n");
                            if analyzed.hydration {
                                buf.push_str("      _strWrite(ctx, \"<!--/wr-->\");\n");
                            }
                            i += 1;
                        }
                        _ => {
                            i += 1;
                        }
                    }
                }
            }
        }
    }
    Ok(buf)
}

fn emit_streaming_boundary_end(out: &mut String, declaration_id: u32) {
    let _ = writeln!(out, "  _strFinishBoundary(ctx, {declaration_id});");
    out.push_str("  yield { type: \"committed\" };\n");
    out.push_str("  s = ctx.s; _so = ctx._so;\n");
}

fn emit_streaming_boundary(
    out: &mut String,
    boundary: &WebUIFragmentBoundary,
    scope: &LexicalScope<'_>,
    temp_id: &mut usize,
) -> Result<(), CodegenError> {
    let key_expr = match boundary.key.as_deref() {
        Some(raw) => {
            let trimmed = raw
                .trim()
                .strip_prefix("{{")
                .and_then(|s| s.strip_suffix("}}"))
                .unwrap_or(raw)
                .trim();
            emit_resolve_expr(trimmed, scope)
        }
        None => "undefined".to_owned(),
    };
    let dvar = format!("_bd{}", *temp_id);
    *temp_id += 1;
    let _ = write!(
        out,
        "  const {dvar} = _strDiscoverBoundary(ctx, {}, ",
        boundary.declaration_id
    );
    push_js_string(out, &boundary.owner_fragment_id);
    out.push(',');
    push_js_string(out, &boundary.name);
    let _ = writeln!(
        out,
        ", {}, {}, {key_expr});",
        boundary.key.is_some(),
        boundary.may_repeat
    );
    let _ = writeln!(out, "  yield {{ type: \"boundary\", boundary: {dvar} }};");
    out.push_str("  s = ctx.s; _so = ctx._so;\n");
    Ok(())
}

fn emit_streaming_session_class(out: &mut String, analyzed: &AnalyzedProtocol<'_>) {
    out.push_str(
        r#"function _strDiscoverBoundary(ctx, declId, owner, name, hasKey, mayRepeat, keyVal) {
  const st = ctx.str;
  if (st.pending !== null || st.activeBoundary !== null) {
    throw new Error("nested boundary occurrence is not valid");
  }
  if (st.openRepeats !== 0) {
    throw new Error("boundary `" + name + "` cannot execute inside a repeat");
  }
  if (st.nextBoundaryId >= _MAX_BOUNDARIES) {
    throw new Error("boundary occurrence limit exceeded (" + _MAX_BOUNDARIES + ")");
  }
  const instanceId = st.nextBoundaryId++;
  let key, ktag;
  if (hasKey) {
    if (keyVal === undefined) throw new Error("boundary key for `" + name + "` did not resolve");
    if (typeof keyVal === "bigint") {
      ktag = "n:" + keyVal;
      key = Number(keyVal);
    } else if (typeof keyVal === "string") {
      ktag = "s:" + keyVal;
      key = keyVal;
    } else if (typeof keyVal === "number" && Number.isFinite(keyVal)) {
      ktag = "n:" + keyVal;
      key = keyVal;
    } else {
      throw new Error("boundary key for `" + name + "` must be a string or finite number");
    }
  }
  if (mayRepeat) {
    if (key === undefined) throw new Error("repeated boundary `" + name + "` requires a key");
    if (st.keyedCount >= _MAX_KEYED) throw new Error("keyed boundary instance limit exceeded");
    let set = st.keyed[declId];
    if (!set) { set = new Set(); st.keyed[declId] = set; }
    if (set.has(ktag)) throw new Error("duplicate boundary key for `" + name + "`: " + key);
    set.add(ktag);
    st.keyedCount++;
  }
  const desc = { instanceId, declarationId: declId, owner, name };
  if (key !== undefined) desc.key = key;
  st.pending = { instanceId, declarationId: declId };
  return desc;
}
function _strFinishBoundary(ctx, declId) {
  const st = ctx.str;
  if (st.activeBoundary === null || st.activeDeclId !== declId) {
    throw new Error("boundary end marker has no matching active occurrence");
  }
  const id = st.activeBoundary;
  const updatable = st.activeMode === "updatable";
  ctx.out += "<!--/wb:" + id + "-->";
  _strEmitRangeRecord(ctx, updatable ? 1 : 0, id, declId, st.currentSpan, updatable);
  st.activeBoundary = null;
  st.activeDeclId = null;
  if (updatable) st.updatableCount++;
  st.committedModes[id] = st.activeMode;
}
function _strBeginComponent(ctx, tag) {
  const st = ctx.str;
  if (st.pendingSpanTag !== null) {
    if (st.pendingSpanTag !== tag) throw new Error("component does not match buffered span opening: " + tag);
    st.pendingSpanTag = null;
    st.openActive = false;
    if (st.openRootOff < 0) throw new Error("buffered component opening has no root marker: " + tag);
    if (st.openSpans.length >= _MAX_SPANS) throw new Error("span nesting limit exceeded");
    const spanId = st.nextSpanId++;
    const activeB = st.activeBoundary !== null;
    const encSpan = st.currentSpan;
    st.openSpans.push({ id: spanId, tag, capTags: [], capSeen: new Set(), inlineStyleSrcs: [] });
    let marker = ' data-ws data-ws-span="' + spanId + '"';
    if (activeB && encSpan !== null) marker += ' data-ws-enclosing="' + encSpan + '"';
    ctx.out += "<!--ws:" + spanId + "-->" + st.openBuf.slice(0, st.openRootOff) + marker + st.openBuf.slice(st.openRootOff);
    st.openBuf = ""; st.openRootOff = -1;
    st.currentSpan = spanId;
    _strRecordTag(st, tag);
  } else {
    _strConsumeParserRoot(st, tag);
    if (st.pendingSpanHost !== null) {
      st.currentSpan = st.pendingSpanHost;
      st.pendingSpanHost = null;
    }
    _strRecordTag(st, tag);
  }
}
function _strFinishSpan(ctx, tag) {
  const st = ctx.str;
  if (st.openSpans.length === 0) throw new Error("component span end has no matching start: " + tag);
  const sp = st.openSpans.pop();
  if (sp.tag !== tag) throw new Error("component span end mismatch: " + tag);
  if (st.activeBoundary !== null) throw new Error("component host closed before boundary committed");
  ctx.out += "<!--/ws:" + sp.id + "-->";
  const savedTags = st.capTags, savedSeen = st.capSeen, savedIss = st.inlineStyleSrcs;
  st.capTags = sp.capTags; st.capSeen = sp.capSeen; st.inlineStyleSrcs = sp.inlineStyleSrcs;
  try {
    _strEmitRangeRecord(ctx, 3, sp.id, null, null, false);
  } finally {
    st.capTags = savedTags; st.capSeen = savedSeen; st.inlineStyleSrcs = savedIss;
  }
  st.currentSpan = st.openSpans.length > 0 ? st.openSpans[st.openSpans.length - 1].id : null;
  st.pendingSpanHost = null;
}
"#,
    );

    if analyzed.flags.has_routes {
        out.push_str(
            r#"function* _strRenderGenComponent(ctx, tag) {
  const st = ctx.str;
  const sfn = _SFNS[tag];
  const spanning = !!sfn;
  if (spanning) {
    if (st.openSpans.length >= _MAX_SPANS) throw new Error("span nesting limit exceeded");
    const spanId = st.nextSpanId++;
    ctx.out += "<!--ws:" + spanId + "-->";
    st.openSpans.push({ id: spanId, tag, capTags: [], capSeen: new Set(), inlineStyleSrcs: [] });
    st.pendingSpanHost = spanId;
  }
  const comp = _COMP[tag];
  ctx.out += "<" + tag;
  if (comp && comp.inter) ctx.out += " data-webui-interaction";
  _strPrepGenRoot(ctx, tag);
  ctx.out += ">";
  _strConsumeGenRoot(st, tag);
  if (st.pendingSpanHost !== null) { st.currentSpan = st.pendingSpanHost; st.pendingSpanHost = null; }
  _strRecordTag(st, tag);
  if (_CSS_MASK & 4) ctx.out += _emitCssModule(ctx, tag);
  const idx = _CIDX[tag];
  if (idx !== undefined) ctx.rc[idx >> 3] |= (1 << (idx & 7));
  const owns = _HAS_CLOSURES && !!(comp && comp.sh);
  if (owns) ctx.ssr.push({ tag, routed: [] });
  const savedSs = st.styleSrcScope;
  st.styleSrcScope = false;
  if (spanning) {
    yield* sfn(ctx, null, null);
  } else {
    _strRunBoundaryFree(ctx, () => {
      const fn = _FNS[tag];
      if (!fn) throw new Error("Missing fragment: " + tag);
      ctx.out += fn(ctx, ctx.s, ctx._so, null, null);
    });
  }
  st.styleSrcScope = savedSs;
  if (owns) ctx.ssr.pop();
  ctx.out += "</" + tag + ">";
  if (spanning) _strFinishSpan(ctx, tag);
}
function* _strRenderRoute(ctx, r, best) {
  const isMatched = best !== null && best.r.f === r.f;
  let h = '<webui-route path="' + r.p + '"';
  if (r.f) h += ' component="' + r.f + '"';
  if (r.ex) h += " exact";
  h += _routeNavAttrs(r);
  if (!isMatched) { ctx.out += h + ' style="display:none"></webui-route>'; return; }
  const ri = ctx.routeChainIdx++;
  ctx.out += h + ' data-ri="' + ri + '" active>';
  const savedBase = ctx.routeBase;
  ctx.routeBase = _computeBase(ctx.reqPath, best.m.consumed);
  const savedCh = ctx.routeChildren;
  ctx.routeChildren = r.ch;
  if (r.cf) {
    const cfGen = _SFNS[r.cf];
    if (cfGen) yield* cfGen(ctx, null, null);
    else { const cfFn = _FNS[r.cf]; if (cfFn) ctx.out += cfFn(ctx, ctx.s, ctx._so, null, null); }
  }
  if (r.f) {
    const comp = _COMP[r.f];
    if (!(_HAS_CLOSURES && comp && comp.sh)) ctx.out += _emitStyleClosure(ctx, r.f, 1);
    yield* _strRenderGenComponent(ctx, r.f);
  }
  ctx.routeBase = savedBase;
  ctx.routeChildren = savedCh;
  ctx.out += "</webui-route>";
}
function* _strRenderOutlet(ctx) {
  const children = ctx.routeChildren;
  ctx.routeChildren = [];
  if (!children || children.length === 0) return;
  const best = _bestRoute(children, ctx.reqPath, ctx.routeBase);
  if (best === null) { ctx.out += _hiddenRoutes(children, 0, children.length); return; }
  ctx.out += _hiddenRoutes(children, 0, best.idx);
  const mc = best.r;
  if (mc.f) {
    const savedBase = ctx.routeBase;
    if (best.m.consumed > 0) ctx.routeBase = _computeBase(ctx.reqPath, best.m.consumed);
    ctx.routeChildren = mc.ch;
    const ri = ctx.routeChainIdx++;
    let h = '<webui-route path="' + mc.p + '" component="' + mc.f + '"';
    if (mc.ex) h += " exact";
    h += _routeNavAttrs(mc) + ' data-ri="' + ri + '" active>';
    ctx.out += h;
    const comp = _COMP[mc.f];
    if (!(_HAS_CLOSURES && comp && comp.sh)) ctx.out += _emitStyleClosure(ctx, mc.f, 1);
    if (mc.cf) {
      const cfGen = _SFNS[mc.cf];
      if (cfGen) yield* cfGen(ctx, null, null);
      else { const cfFn = _FNS[mc.cf]; if (cfFn) ctx.out += cfFn(ctx, ctx.s, ctx._so, null, null); }
    }
    yield* _strRenderGenComponent(ctx, mc.f);
    ctx.out += "</webui-route>";
    ctx.routeBase = savedBase;
    ctx.routeChildren = [];
  }
  ctx.out += _hiddenRoutes(children, best.idx + 1, children.length);
}
"#,
        );
    }

    let has_lazy = if analyzed.flags.has_lazy_if {
        "true"
    } else {
        "false"
    };
    out.push_str(&format!(
        r#"function _copyOwnObj(obj) {{
  const out = {{}}, ks = Object.keys(obj);
  for (let i = 0; i < ks.length; i++) _setOwn(out, ks[i], obj[ks[i]]);
  return out;
}}
function _cloneJson(root) {{
  if (root === null || typeof root !== "object") return root;
  const out = Array.isArray(root) ? new Array(root.length) : {{}};
  const anc = new Set();
  const stack = [{{ src: root, dst: out, exit: false }}];
  while (stack.length > 0) {{
    const frame = stack.pop();
    if (frame.exit) {{ anc.delete(frame.src); continue; }}
    const src = frame.src, dst = frame.dst;
    if (anc.has(src)) throw new TypeError("Converting circular structure to JSON");
    anc.add(src);
    stack.push({{ src, dst: null, exit: true }});
    if (Array.isArray(src)) {{
      for (let i = 0; i < src.length; i++) {{
        const v = src[i];
        if (v === null || typeof v !== "object") {{
          dst[i] = v === undefined ? null : v;
        }} else {{
          if (anc.has(v)) throw new TypeError("Converting circular structure to JSON");
          const c = Array.isArray(v) ? new Array(v.length) : {{}};
          dst[i] = c;
          stack.push({{ src: v, dst: c, exit: false }});
        }}
      }}
    }} else {{
      const ks = Object.keys(src);
      for (let i = 0; i < ks.length; i++) {{
        const k = ks[i], v = src[k];
        if (v === undefined) continue;
        if (v === null || typeof v !== "object") {{
          _setOwn(dst, k, v);
        }} else {{
          if (anc.has(v)) throw new TypeError("Converting circular structure to JSON");
          const c = Array.isArray(v) ? new Array(v.length) : {{}};
          _setOwn(dst, k, c);
          stack.push({{ src: v, dst: c, exit: false }});
        }}
      }}
    }}
  }}
  return out;
}}
function _jeq(a, b) {{
  if (a === b) return true;
  if (a === null || b === null || typeof a !== "object" || typeof b !== "object") return false;
  const stack = [[a, b]];
  while (stack.length > 0) {{
    const pair = stack.pop(), x = pair[0], y = pair[1];
    if (x === y) continue;
    if (x === null || y === null || typeof x !== "object" || typeof y !== "object") return false;
    const xa = Array.isArray(x);
    if (xa !== Array.isArray(y)) return false;
    if (xa) {{
      if (x.length !== y.length) return false;
      for (let i = 0; i < x.length; i++) {{
        const xv = x[i] === undefined ? null : x[i];
        const yv = y[i] === undefined ? null : y[i];
        if (xv !== yv) stack.push([xv, yv]);
      }}
    }} else {{
      const xk = Object.keys(x), yk = Object.keys(y);
      let xc = 0, yc = 0;
      for (let i = 0; i < yk.length; i++) if (y[yk[i]] !== undefined) yc++;
      for (let i = 0; i < xk.length; i++) {{
        const k = xk[i], xv = x[k];
        if (xv === undefined) continue;
        xc++;
        if (!_h(y, k) || y[k] === undefined) return false;
        if (xv !== y[k]) stack.push([xv, y[k]]);
      }}
      if (xc !== yc) return false;
    }}
  }}
  return true;
}}
function _overlayState(cur, next, clone) {{
  if (!_isObj(next)) return {{ state: clone ? _cloneJson(next) : next, changed: true, chgAll: true, chgKeys: [] }};
  if (!_isObj(cur)) return {{ state: clone ? _cloneJson(next) : _copyOwnObj(next), changed: true, chgAll: true, chgKeys: [] }};
  const keys = Object.keys(next);
  let changed = false;
  const merged = _copyOwnObj(cur);
  const chgKeys = [];
  let chgAll = false;
  for (let i = 0; i < keys.length; i++) {{
    const k = keys[i], nv = next[k];
    if (nv === undefined) continue;
    if (!_h(cur, k) || !_jeq(cur[k], nv)) {{
      changed = true;
      _setOwn(merged, k, clone ? _cloneJson(nv) : nv);
      if (!chgAll) {{
        if (chgKeys.length >= 32) {{ chgAll = true; chgKeys.length = 0; }}
        else chgKeys.push(k);
      }}
    }}
  }}
  return {{ state: merged, changed, chgAll, chgKeys }};
}}
export function streamResponse(options) {{
  const entryId = (options && options.entry) || _DEF_ENTRY;
  if (!_FNS[entryId] && !_SFNS[entryId]) throw new Error("Missing fragment: " + entryId);
  const reqPath = (options && options.requestPath) || "/";
  const nonce = (options && options.nonce) ? options.nonce : null;
  const headInject = (options && options.headInject) ? options.headInject : null;
  const bodyInject = (options && options.bodyInject) ? options.bodyInject : null;
  let started = false, done = false, failed = false, awaitingAdvance = false, gen = null;
  const st = {{
    headMarker: false,
    activeBoundary: null,
    activeDeclId: null,
    activeMode: "final",
    currentSpan: null,
    pendingSpanHost: null,
    pendingSpanTag: null,
    pendingRoot: null,
    genRootReady: false,
    openBuf: "",
    openActive: false,
    openRootOff: -1,
    openSpans: [],
    openRepeats: 0,
    pending: null,
    nextBoundaryId: 0,
    nextSpanId: 0,
    nextSeq: 0,
    stateRev: 0,
    rs: {{ seq: null, full: false, whole: [], narrow: [], narrowTags: [], chgAll: false, chgKeys: [] }},
    bootstrapSent: false,
    bodyEnded: false,
    inventory: [],
    sentTmpl: [],
    sentStyles: [],
    styleSrcScope: true,
    emittedStyleSrcs: [],
    inlineStyleSrcs: [],
    capTags: [],
    capSeen: new Set(),
    keyed: Object.create(null),
    keyedCount: 0,
    committedModes: [],
    updatableCount: 0,
    updatePlans: [],
  }};
  const ctx = {{
    out: "", s: null, _so: false, entryId, reqPath, routeBase: "/", routeChildren: [],
    routeChainIdx: 0, nonce, headInject, bodyInject, inj: {{ he: null, bs: null, be: null, ab: null }},
    ab: _DEF_BASE || null, fastShadow: false, rc: new Uint8Array(_RC_BYTES),
    bis: new Uint8Array(_BIS_BYTES), bss: false, ssr: [], dsr: new Set(),
    ca: null, col: false, ri: 0, headEndEmitted: false, bodyStartEmitted: false,
    bodyEndEmitted: false, casEmitted: false, chainPlan: null, reach: null,
    hasLazy: {has_lazy}, activeLazy: null, str: st,
  }};
  function stepGen() {{
    try {{
      const res = gen.next();
      const bytes = _enc(ctx.out);
      ctx.out = "";
      if (res.done) {{
        if (!st.headMarker) throw new Error("streaming protocol is missing the required `head_start` signal before `terminal`");
        if (!st.bodyEnded) throw new Error("streaming render ended before `body_end`; no terminal boundary record was emitted");
        done = true;
        gen = null;
        ctx.s = null;
        ctx._so = false;
        return {{ bytes, done: true }};
      }}
      if (res.value.type === "boundary") {{
        return {{ bytes, done: false, boundary: res.value.boundary }};
      }}
      awaitingAdvance = true;
      return {{ bytes, done: false }};
    }} catch (err) {{
      failed = true;
      gen = null;
      ctx.s = null;
      ctx._so = false;
      ctx.out = "";
      throw err;
    }}
  }}
  function parseMode(mode) {{
    const m = mode === undefined ? "final" : mode;
    if (m !== "final" && m !== "updatable") throw new Error("Invalid boundary mode: " + m);
    return m;
  }}
  return {{
    start(state) {{
      if (failed) throw new Error("the session is poisoned by a previous failure");
      if (started) throw new Error("the streaming response has already started");
      const parsed = _parseState(state);
      const owned = (typeof state === "string" || state instanceof Uint8Array) ? parsed : _cloneJson(parsed);
      const inj = _resolveInject(owned);
      const ab = _effBase(inj);
      ctx.s = owned;
      ctx._so = _isObj(ctx.s);
      ctx.inj = inj;
      ctx.ab = ab;
      started = true;
      const entryGen = _SFNS[entryId];
      gen = entryGen ? entryGen(ctx, null, null) : (function*() {{ ctx.out += _FNS[entryId](ctx, ctx.s, ctx._so, null, null); }})();
      return stepGen();
    }},
    resume(instanceId, state, mode) {{
      if (failed) throw new Error("the session is poisoned by a previous failure");
      if (!started || done || awaitingAdvance) throw new Error("resume called out of order");
      if (st.pending === null || st.pending.instanceId !== instanceId) throw new Error("stale or unexpected boundary instanceId: " + instanceId);
      const m = parseMode(mode);
      if (m === "updatable" && st.updatableCount >= _MAX_UPDATABLE) throw new Error("updatable boundary limit exceeded (" + _MAX_UPDATABLE + ")");
      const parsed = _parseState(state);
      const ov = _overlayState(ctx.s, parsed, typeof state !== "string" && !(state instanceof Uint8Array));
      const inj = _resolveInject(ov.state);
      const ab = _effBase(inj);
      ctx.s = ov.state;
      ctx._so = _isObj(ctx.s);
      ctx.inj = inj;
      ctx.ab = ab;
      if (ov.changed) {{
        st.stateRev++;
        if (ov.chgAll) {{ st.rs.chgAll = true; st.rs.chgKeys = []; }}
        else for (let i = 0; i < ov.chgKeys.length; i++) _rsRecord(st.rs, ov.chgKeys[i]);
      }}
      const p = st.pending;
      st.pending = null;
      st.activeBoundary = p.instanceId;
      st.activeDeclId = p.declarationId;
      st.activeMode = m;
      st.capTags = [];
      st.capSeen = new Set();
      ctx.out += "<!--wb:" + p.instanceId + "-->";
      return stepGen();
    }},
    resumeCurrent(instanceId, mode) {{
      if (failed) throw new Error("the session is poisoned by a previous failure");
      if (!started || done || awaitingAdvance) throw new Error("resumeCurrent called out of order");
      if (st.pending === null || st.pending.instanceId !== instanceId) throw new Error("stale or unexpected boundary instanceId: " + instanceId);
      const m = parseMode(mode);
      if (m === "updatable" && st.updatableCount >= _MAX_UPDATABLE) throw new Error("updatable boundary limit exceeded (" + _MAX_UPDATABLE + ")");
      const p = st.pending;
      st.pending = null;
      st.activeBoundary = p.instanceId;
      st.activeDeclId = p.declarationId;
      st.activeMode = m;
      st.capTags = [];
      st.capSeen = new Set();
      ctx.out += "<!--wb:" + p.instanceId + "-->";
      return stepGen();
    }},
    advance() {{
      if (failed) throw new Error("the session is poisoned by a previous failure");
      if (!started || done || !awaitingAdvance) throw new Error("advance called out of order");
      awaitingAdvance = false;
      return stepGen();
    }},
    update(instanceId, patch) {{
      if (failed) throw new Error("the session is poisoned by a previous failure");
      if (!started || done) throw new Error("update called outside active streaming response");
      const parsed = _parseState(patch);
      if (!_isObj(parsed)) throw new Error("state update payload must be a JSON object");
      if (st.committedModes[instanceId] !== "updatable") throw new Error("boundary " + instanceId + " is not updatable");
      const plan = st.updatePlans[instanceId];
      if (!plan) throw new Error("boundary " + instanceId + " has no update plan");
      const seq = st.nextSeq;
      let body;
      if (plan.full) {{
        body = _writeSelectedState(parsed, 0, [], null);
      }} else {{
        const reads = {_update_reads};
        body = _writeSelectedState(parsed, 1, plan.keys, reads);
      }}
      const out = _strScriptOpen(ctx) + ">[" + seq + ",2," + instanceId + "," + _sj(body) + "]</script><webui-hydrate></webui-hydrate>";
      st.nextSeq++;
      return _enc(out);
    }},
  }};
}}
"#,
        _update_reads = if analyzed.flags.has_hydration_reads {
            "_selectReadPlans(plan.tags, plan.keys, true)"
        } else {
            "null"
        }
    ));
}
