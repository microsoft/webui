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
use crate::expr::{
    emit_condition_expr, emit_resolve_expr, ConditionDirective, ConditionSite, KeyPool,
    LexicalScope,
};
use crate::i18n::emit_message_expr;
use crate::js_str::{html_escape, push_js_string};
use crate::CodegenError;

/// Shared mutable state while emitting a streaming generator function.
struct StreamGen<'a, 'b> {
    out: &'b mut String,
    deferred_helpers: &'b mut String,
    analyzed: &'b AnalyzedProtocol<'a>,
    needed: &'b mut BTreeSet<&'a str>,
    keys: &'b mut KeyPool,
    temp_id: &'b mut usize,
    has_routes: bool,
    route_counter: &'b mut usize,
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
    keys: &mut KeyPool,
) -> Result<(), CodegenError> {
    if !analyzed.flags.has_boundaries {
        if analyzed.flags.has_message_paths && analyzed.hydration {
            emit_clone_unwrapped(out);
        }
        emit_zero_boundary_streaming(out, analyzed.flags.has_messages);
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
            emit_streaming_generator(out, analyzed, frag_id, needed, keys)?;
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

fn emit_zero_boundary_streaming(out: &mut String, has_messages: bool) {
    out.push_str(
        r#"function _strRecordStyleSource() { return false; }
function _strRecordTag() {}
export function renderStreaming(state, onChunk, options) {
  if (typeof onChunk !== "function") throw new TypeError("renderStreaming requires an onChunk callback");
  const entryId = (options && options.entry) || _DEF_ENTRY;
  if (!_FNS[entryId]) throw new Error("Missing fragment: " + entryId);
  if (options && options.inventory) _resolveClientInv(options.inventory);
  if (options && options.styleInventory) _resolveClientInv(options.styleInventory);
  const bytes = _renderInternal(state, options, true, true);
  if (bytes.byteLength > 0) onChunk(bytes);
}
export function streamResponse(options) {
  const entryId = (options && options.entry) || _DEF_ENTRY;
  if (!_FNS[entryId]) throw new Error("Missing fragment: " + entryId);
  if (options && options.inventory) _resolveClientInv(options.inventory);
  if (options && options.styleInventory) _resolveClientInv(options.styleInventory);
"#,
    );
    // The compact session doesn't create a render context until start().
    if has_messages {
        out.push_str("  let pinned = _requireLocalePack(options);\n");
    }
    out.push_str(
        r#"  let started = false, done = false, failed = false;
  return {
    start(state) {
      if (failed) throw new Error("the session is poisoned by a previous failure");
      if (started) throw new Error("the streaming response has already started");
      const s = _parseState(state);
      const inj = _resolveInject(s);
"#,
    );
    let pinned = if has_messages { ", pinned" } else { "" };
    out.push_str("      started = true;\n      try {\n");
    let _ = writeln!(
        out,
        "        const bytes = _renderChecked(s, options, true, true, inj{pinned});"
    );
    out.push_str(
        r#"        done = true;
        return { bytes, done: true };
      } catch (err) {
        failed = true;
        throw err;
      }"#,
    );
    if has_messages {
        out.push_str(" finally { pinned = options = null; }");
    }
    out.push_str(
        r#"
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
    deferredCount() {
      return 0;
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
function _strPromoteBw(ctx, extraLen) {
  const est = ctx.out.length + extraLen;
  const cap = est > _bwStreamHint ? ((est + 8191) & ~4095) : _bwStreamHint;
  const w = _bwNew(cap);
  if (ctx.out.length > 0) {
    _bwStr(w, ctx.out);
    ctx.out = "";
  }
  ctx.bw = w;
  return w;
}
function _strPut(ctx, chunk) {
  const n = chunk.length;
  if (n === 0) return;
  if (ctx.bw !== null) {
    _bwStr(ctx.bw, chunk);
  } else if (ctx.str !== null && !ctx.str.captureStr && (ctx.out.length + n >= 4096)) {
    _bwStr(_strPromoteBw(ctx, n), chunk);
  } else {
    ctx.out += chunk;
  }
}
function _strWrite(ctx, chunk) {
  const n = chunk.length;
  if (n === 0) return;
  if (ctx.str !== null && ctx.str.openActive) {
    ctx.str.openBuf += chunk;
  } else if (ctx.bw !== null) {
    _bwStr(ctx.bw, chunk);
  } else if (ctx.str !== null && !ctx.str.captureStr && (ctx.out.length + n >= 4096)) {
    _bwStr(_strPromoteBw(ctx, n), chunk);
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
function _strRecordTagBit(st, tag, b, m) {
  if (st.activeBoundary !== null) {
    if ((st.capBits[b] & m) === 0) {
      st.capBits[b] |= m;
      st.capTags.push(tag);
    }
    return;
  }
  if (st.openSpans.length > 0) {
    const sp = st.openSpans[st.openSpans.length - 1];
    if ((sp.capBits[b] & m) === 0) {
      sp.capBits[b] |= m;
      sp.capTags.push(tag);
    }
    return;
  }
  throw new Error("streaming root outside boundary: " + tag);
}
function _strRecordTag(st, tag) {
  const idx = _CIDX[tag];
  if (idx !== undefined) { _strRecordTagBit(st, tag, idx >> 3, 1 << (idx & 7)); return; }
  if (st.activeBoundary !== null) {
    if (st.capSeen === null) st.capSeen = new Set();
    if (!st.capSeen.has(tag)) {
      st.capSeen.add(tag);
      st.capTags.push(tag);
    }
    return;
  }
  if (st.openSpans.length > 0) {
    const sp = st.openSpans[st.openSpans.length - 1];
    if (sp.capSeen === null) sp.capSeen = new Set();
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
function _strFastRoot(st, tag, b, m) {
  if (st.pendingSpanTag !== null) throw new Error("mismatched streaming root for " + tag);
  if (!st.headMarker) throw new Error("streaming protocol is missing the required `head_start` signal before `component host`");
  if (st.activeBoundary !== null) {
    if ((st.capBits[b] & m) === 0) { st.capBits[b] |= m; st.capTags.push(tag); }
    let r = " data-ws";
    if (st.pendingSpanHost !== null) r += ' data-ws-span="' + st.pendingSpanHost + '"';
    if (st.currentSpan !== null) r += ' data-ws-enclosing="' + st.currentSpan + '"';
    return r;
  }
  if (st.currentSpan === null && st.pendingSpanHost === null) {
    throw new Error("streaming root outside boundary: " + tag);
  }
  if (st.openSpans.length === 0) throw new Error("streaming root outside boundary: " + tag);
  const sp = st.openSpans[st.openSpans.length - 1];
  if ((sp.capBits[b] & m) === 0) { sp.capBits[b] |= m; sp.capTags.push(tag); }
  return st.pendingSpanHost !== null ? ' data-ws data-ws-span="' + st.pendingSpanHost + '"' : " data-ws";
}
function _strFastRootAny(st, tag) {
  if (st.pendingSpanTag !== null) throw new Error("mismatched streaming root for " + tag);
  if (!st.headMarker) throw new Error("streaming protocol is missing the required `head_start` signal before `component host`");
  if (st.activeBoundary === null && st.currentSpan === null && st.pendingSpanHost === null) {
    throw new Error("streaming root outside boundary: " + tag);
  }
  let r = " data-ws";
  if (st.pendingSpanHost !== null) r += ' data-ws-span="' + st.pendingSpanHost + '"';
  if (st.activeBoundary !== null && st.currentSpan !== null) r += ' data-ws-enclosing="' + st.currentSpan + '"';
  _strRecordTag(st, tag);
  return r;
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
  _strPut(ctx, _strPrepGenRootStr(ctx, tag));
}
function _strConsumeGenRoot(st, tag) {
  if (!st.genRootReady) throw new Error("generated streaming root missing for " + tag);
  st.genRootReady = false;
}
function _strRunBoundaryFree(ctx, fn) {
  const st = ctx.str;
  const swapSpan = st.activeBoundary === null && st.openSpans.length > 0;
  let savedTags, savedBits, savedSeen, savedIss;
  if (swapSpan) {
    const sp = st.openSpans[st.openSpans.length - 1];
    savedTags = st.capTags; savedBits = st.capBits; savedSeen = st.capSeen; savedIss = st.inlineStyleSrcs;
    st.capTags = sp.capTags; st.capBits = sp.capBits; st.capSeen = sp.capSeen; st.inlineStyleSrcs = sp.inlineStyleSrcs;
  }
  try {
    return fn();
  } finally {
    if (swapSpan) {
      const sp = st.openSpans[st.openSpans.length - 1];
      sp.capTags = st.capTags; sp.capBits = st.capBits; sp.capSeen = st.capSeen; sp.inlineStyleSrcs = st.inlineStyleSrcs;
      st.capTags = savedTags; st.capBits = savedBits; st.capSeen = savedSeen; st.inlineStyleSrcs = savedIss;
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
    if (t === "string") { total += _byteLen(v) + 2; continue; }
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
        total += _byteLen(k) + 3;
        stack.push(v[k]);
        pushed++;
      }
    }
  }
  return total;
}
function _estSavedBytes(k, v, keyJson) {
  if (keyJson !== null && keyJson[k] !== undefined) return _byteLen(k) + 4 + _byteLen(keyJson[k]);
  const w = _walkValBytes(v, 4096, false);
  return _byteLen(k) + 4 + (w === null ? 0 : w);
}
function _boundExtraBytes(k, v, keyJson) {
  if (keyJson !== null && keyJson[k] !== undefined) return _byteLen(k) + 4 + _byteLen(keyJson[k]);
  const w = _walkValBytes(v, 1024, true);
  return w === null ? null : _byteLen(k) + 4 + w;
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
function _planRangeStateRef(rs, s, curWhole, reqFull, reads, curNarrowKeys, curNarrowTags, keyJson) {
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
      return { seq: rs.seq, delta: _writeSelectedState(s, 1, rs.chgKeys, null, keyJson), resultFull: true, nextWhole: [] };
    }
    const retained = [];
    for (let i = 0; i < rs.whole.length; i++) {
      const k = rs.whole[i];
      if (k !== "$webui" && !_rsChanged(rs, k) && _h(s, k) && s[k] !== undefined) retained.push(k);
    }
    if (retained.length === 0) return null;
    return { seq: rs.seq, delta: _writeSelectedState(s, 2, retained, null, keyJson), resultFull: true, nextWhole: [] };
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
        if (!_rsChanged(rs, k)) savedBytes += _estSavedBytes(k, s[k], keyJson);
      } else {
        const eb = _boundExtraBytes(k, s[k], keyJson);
        if (eb === null) return null;
        extraBytes += eb;
      }
    }
    if (savedBytes < 256 || savedBytes < extraBytes) return null;
    const dk = [];
    for (let i = 0; i < curWhole.length; i++) if (_rsChanged(rs, curWhole[i])) dk.push(curWhole[i]);
    return { seq: rs.seq, delta: dk.length === 0 ? null : _writeSelectedState(s, 1, dk, null, keyJson), resultFull: true, nextWhole: [] };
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
        const eb = _boundExtraBytes(k, s[k], keyJson);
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
        savedBytes += _estSavedBytes(k, s[k], keyJson);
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
  if (hasNarrowDelta) delta = _writeSelectedState(s, 1, deltaKeys, reads, keyJson);
  else if (deltaKeys.length > 0) delta = _writeSelectedState(s, 1, deltaKeys, null, keyJson);
  return { seq: rs.seq, delta, resultFull: false, nextWhole };
}
function _strScriptOpen(ctx) {
  let s = '<script type="application/json" data-webui-boundary';
  if (ctx.nonce !== null) s += ' nonce="' + _e(ctx.nonce) + '"';
  return s;
}
function _strEmitRangeRecord(ctx, kind, target, declId, enclosingSpan, updatable, pendingDeferred, deferredOwnerTag) {
  const st = ctx.str;
  const firstCheckpoint = !st.bootstrapSent;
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
  if (deferredOwnerTag && _CIDX[deferredOwnerTag] !== undefined && allTags.indexOf(deferredOwnerTag) === -1) {
    allTags.push(deferredOwnerTag);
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
  const planned = _planRangeStateRef(st.rs, ctx.s, surf.keys, reqFull, reads, curNarrowKeys, curNarrowTags, st.keyJson);
  let stateRef = null, stateDelta = null, stateJson = null;
  if (planned !== null) {
    stateRef = planned.seq;
    stateDelta = planned.delta;
  } else {
    stateJson = _writeSelectedState(ctx.s, surf.mode, surf.keys, reads, st.keyJson);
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
  const ksi = firstCheckpoint ? st.knownStyle : null;
  if (ksi && ksi.length > 0) _mergeInvBytes(st.sentStyles, ksi);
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
  const styleInv = (firstCheckpoint || styles.resNames.length > 0) ? _styleInvHex(styles.resNames, ksi) : "";
  const templatesJson = _HYDRATION ? _buildBootstrapTemplatesJson(newTmplTags) : null;
  _strPut(ctx, _strScriptOpen(ctx) + ">[" + seq + "," + kind + "," + target + "," + _writeBootstrapJson({
    sendBuildId: firstCheckpoint,
    styleInv,
    ab: firstCheckpoint ? ctx.ab : null,
    docLinkRoot: (firstCheckpoint && _HAS_ROUTES && (_CSS_MASK & 1)) ? ctx.entryId : null,
    declId,
    enclosingSpan,
    pendingDeferred: pendingDeferred || 0,
    chain: chainJson,
    stylesJson: styles.json,
    cssHrefs,
    nonce: ctx.nonce,
    stateRef,
    stateDelta,
    stateJson,
    styleSpecs,
    templatesJson,
    virtualSeeds: null,
  }) + "]</script>");
  if (deferredMods.length > 0) _strPut(ctx, _emitBatchImportmap(deferredMods, ctx.nonce));
  _strPut(ctx, "<webui-hydrate></webui-hydrate>");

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
  let presentNarrow = [];
  if (hasNarrow && _isObj(ctx.s)) {
    for (let i = 0; i < curNarrowKeys.length; i++) {
      const k = curNarrowKeys[i];
      if (k !== "$webui" && _h(ctx.s, k) && ctx.s[k] !== undefined) presentNarrow.push(k);
    }
  }
  let emptyRecord = false;
  if (planned === null && presentNarrow.length === 0) {
    emptyRecord = true;
    if (_isObj(ctx.s)) {
      if (reqFull) {
        const ks = Object.keys(ctx.s);
        for (let i = 0; i < ks.length; i++) {
          const k = ks[i];
          if (k !== "$webui" && ctx.s[k] !== undefined) { emptyRecord = false; break; }
        }
      } else {
        for (let i = 0; i < surf.keys.length; i++) {
          const k = surf.keys[i];
          if (k !== "$webui" && _h(ctx.s, k) && ctx.s[k] !== undefined) { emptyRecord = false; break; }
        }
      }
    }
  }
  if (!emptyRecord) {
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
      rs.narrow = presentNarrow;
      rs.narrowTags = presentNarrow.length > 0 ? curNarrowTags : [];
    } else {
      rs.full = reqFull;
      rs.whole = reqFull ? [] : surf.keys.slice();
      rs.narrow = (!reqFull && presentNarrow.length > 0) ? presentNarrow : [];
      rs.narrowTags = (!reqFull && presentNarrow.length > 0) ? curNarrowTags : [];
    }
  }
  st.capTags = [];
  st.capBits.fill(0);
  st.capSeen = null;
  st.bootstrapSent = true;
  st.nextSeq++;
}
function _strEmitTerminal(ctx) {
  const st = ctx.str;
  _strPut(ctx, _strScriptOpen(ctx) + ">[" + st.nextSeq + ",4,0,{}]</script><webui-hydrate></webui-hydrate>");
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

    let scope = if is_entry && !is_component {
        LexicalScope::entry()
    } else if is_component {
        LexicalScope::component()
    } else {
        LexicalScope::dynamic_fragment()
    };

    let mut deferred_helpers = String::new();
    let mut fn_body = String::new();
    let _ = writeln!(fn_body, "function* _sf{slot}(ctx, loc, lp) {{");
    if scope.has_locals {
        fn_body.push_str("  const _lo = loc !== null;\n");
    }
    fn_body.push_str("  let s = ctx.s, _so = ctx._so;\n");
    if has_routes {
        fn_body.push_str("  const _br = _bestRoute(_FGRAPH[");
        push_js_string(&mut fn_body, frag_id);
        fn_body.push_str("].r, ctx.reqPath, ctx.routeBase);\n");
    }

    let mut temp_id = 0usize;
    let mut route_counter = 0usize;
    emit_streaming_slice(
        &mut StreamGen {
            out: &mut fn_body,
            deferred_helpers: &mut deferred_helpers,
            analyzed,
            needed,
            keys,
            temp_id: &mut temp_id,
            has_routes,
            route_counter: &mut route_counter,
        },
        frag_id,
        fragments,
        &scope,
    )?;

    fn_body.push_str("}\n");
    if !deferred_helpers.is_empty() {
        out.push_str(&deferred_helpers);
    }
    out.push_str(&fn_body);
    Ok(())
}

/// Emit one or more consecutive `Fragment::Raw` ops starting at `start` as a
/// single `_strWrite(ctx, "...");` call, returning the next unconsumed index.
/// Stops before any non-`Raw` op (including structural signals) so flush and
/// marker positions stay exact.
fn emit_coalesced_streaming_raw(
    out: &mut String,
    indent: &str,
    fragments: &[WebUIFragment],
    start: usize,
) -> usize {
    let mut end = start + 1;
    while end < fragments.len()
        && matches!(fragments[end].fragment.as_ref(), Some(Fragment::Raw(_)))
    {
        end += 1;
    }
    out.push_str(indent);
    out.push_str("_strWrite(ctx, ");
    if end == start + 1 {
        if let Some(Fragment::Raw(raw)) = fragments[start].fragment.as_ref() {
            push_js_string(out, &raw.value);
        }
    } else {
        let total_len: usize = fragments[start..end]
            .iter()
            .filter_map(|f| match f.fragment.as_ref() {
                Some(Fragment::Raw(r)) => Some(r.value.len()),
                _ => None,
            })
            .sum();
        let mut combined = String::with_capacity(total_len);
        for f in &fragments[start..end] {
            if let Some(Fragment::Raw(r)) = f.fragment.as_ref() {
                combined.push_str(&r.value);
            }
        }
        push_js_string(out, &combined);
    }
    out.push_str(");\n");
    end
}

fn emit_streaming_slice<'a>(
    g: &mut StreamGen<'a, '_>,
    frag_id: &'a str,
    fragments: &'a [WebUIFragment],
    scope: &LexicalScope<'a>,
) -> Result<(), CodegenError> {
    let mut idx = 0usize;
    while idx < fragments.len() {
        let item = &fragments[idx];
        match item.fragment.as_ref() {
            Some(Fragment::Raw(_)) => {
                idx = emit_coalesced_streaming_raw(g.out, "  ", fragments, idx);
            }
            Some(Fragment::Signal(sig)) => {
                emit_streaming_signal(g, sig, scope);
                idx += 1;
            }
            Some(Fragment::Message(msg)) => {
                let expr = emit_message_expr(msg, scope, g.keys, true);
                let _ = writeln!(g.out, "  _strWrite(ctx, {expr});");
                idx += 1;
            }
            Some(Fragment::Attribute(attr)) => {
                emit_streaming_attribute(g, frag_id, attr, scope)?;
                idx += 1;
            }
            Some(Fragment::Component(comp)) => {
                emit_streaming_component(g.out, g.analyzed, comp, g.temp_id)?;
                idx += 1;
            }
            Some(Fragment::IfCond(if_cond)) => {
                emit_streaming_if(g, frag_id, if_cond, scope)?;
                idx += 1;
            }
            Some(Fragment::ForLoop(for_loop)) => {
                emit_streaming_for(g, frag_id, for_loop, scope)?;
                idx += 1;
            }
            Some(Fragment::Boundary(boundary)) if boundary.deferrable => {
                let end_offset = fragments[idx + 1..]
                    .iter()
                    .position(|f| {
                        matches!(
                            f.fragment.as_ref(),
                            Some(Fragment::BoundaryEnd(id)) if *id == boundary.declaration_id
                        )
                    })
                    .ok_or_else(|| {
                        CodegenError::InvalidProtocol(format!(
                            "deferrable boundary `{}` in `{frag_id}` is missing its matching end marker",
                            boundary.name
                        ))
                    })?;
                let end_idx = idx + 1 + end_offset;
                emit_deferrable_streaming_boundary(
                    g,
                    frag_id,
                    boundary,
                    &fragments[idx + 1..end_idx],
                    scope,
                )?;
                idx = end_idx + 1;
            }
            Some(Fragment::Boundary(boundary)) => {
                emit_streaming_boundary(g.out, boundary, scope, g.keys, g.temp_id)?;
                idx += 1;
            }
            Some(Fragment::BoundaryEnd(declaration_id)) => {
                emit_streaming_boundary_end(g.out, *declaration_id);
                idx += 1;
            }
            Some(Fragment::Route(_)) => {
                let ri = *g.route_counter;
                *g.route_counter += 1;
                g.out.push_str("  yield* _strRenderRoute(ctx, _FGRAPH[");
                push_js_string(g.out, frag_id);
                let _ = writeln!(g.out, "].r[{ri}], _br); s = ctx.s; _so = ctx._so;");
                idx += 1;
            }
            Some(Fragment::Outlet(outlet)) => {
                let _ = writeln!(
                    g.out,
                    "  yield* _strRenderOutlet(ctx, {}); s = ctx.s; _so = ctx._so;",
                    outlet.streaming_style_source
                );
                idx += 1;
            }
            Some(Fragment::Plugin(_)) | None => {
                idx += 1;
            }
        }
    }
    Ok(())
}

fn emit_deferrable_streaming_boundary<'a>(
    g: &mut StreamGen<'a, '_>,
    frag_id: &'a str,
    boundary: &'a WebUIFragmentBoundary,
    body_fragments: &'a [WebUIFragment],
    scope: &LexicalScope<'a>,
) -> Result<(), CodegenError> {
    let has_routes = g.has_routes;
    let decl_id = boundary.declaration_id;
    let helper_id = *g.temp_id;
    *g.temp_id += 1;
    let helper_name = format!("_sbd{decl_id}_{helper_id}");

    let mut body_code = String::new();
    let _ = writeln!(body_code, "function* {helper_name}(ctx, loc, lp, _br) {{");
    if scope.has_locals {
        body_code.push_str("  const _lo = loc !== null;\n");
    }
    body_code.push_str("  let s = ctx.s, _so = ctx._so;\n");
    let mut nested_helpers = String::new();
    emit_streaming_slice(
        &mut StreamGen {
            out: &mut body_code,
            deferred_helpers: &mut nested_helpers,
            analyzed: g.analyzed,
            needed: g.needed,
            keys: g.keys,
            temp_id: g.temp_id,
            has_routes,
            route_counter: g.route_counter,
        },
        frag_id,
        body_fragments,
        scope,
    )?;
    body_code.push_str("}\n");
    g.deferred_helpers.push_str(&nested_helpers);
    g.deferred_helpers.push_str(&body_code);

    let loc_arg = if scope.has_locals { "loc" } else { "null" };
    let lp_arg = scope.dynamic_loop_var.unwrap_or("null");
    let br_arg = if has_routes { "_br" } else { "null" };

    let fallback_expr = if boundary.fallback_fragment_id.is_empty() {
        "null".to_owned()
    } else {
        let fb_id = boundary.fallback_fragment_id.as_str();
        let fb_slot = g
            .analyzed
            .fragment_slots
            .get(fb_id)
            .copied()
            .ok_or_else(|| {
                CodegenError::InvalidProtocol(format!(
                    "missing fallback fragment `{fb_id}` for boundary `{}`",
                    boundary.name
                ))
            })?;
        g.needed.insert(fb_id);
        format!("() => _f{fb_slot}(ctx, ctx.s, ctx._so, {loc_arg}, {lp_arg})")
    };

    let key_expr = match boundary.key.as_deref() {
        Some(raw) => {
            let trimmed = raw
                .trim()
                .strip_prefix("{{")
                .and_then(|s| s.strip_suffix("}}"))
                .unwrap_or(raw)
                .trim();
            emit_resolve_expr(trimmed, scope, g.keys)
        }
        None => "undefined".to_owned(),
    };
    let dvar = format!("_bd{}", *g.temp_id);
    *g.temp_id += 1;
    let _ = write!(
        g.out,
        "  const {dvar} = _strDiscoverBoundary(ctx, {decl_id}, "
    );
    push_js_string(g.out, &boundary.owner_fragment_id);
    g.out.push(',');
    push_js_string(g.out, &boundary.name);
    let _ = writeln!(
        g.out,
        ", {}, {}, {key_expr}, true, {fallback_expr}, () => {helper_name}(ctx, {loc_arg}, {lp_arg}, {br_arg}));",
        boundary.key.is_some(),
        boundary.may_repeat
    );
    let _ = writeln!(
        g.out,
        "  if (!(yield {{ type: \"boundary\", boundary: {dvar} }})) {{"
    );
    g.out.push_str("    s = ctx.s; _so = ctx._so;\n");
    let _ = writeln!(
        g.out,
        "    yield* {helper_name}(ctx, {loc_arg}, {lp_arg}, {br_arg});"
    );
    let _ = writeln!(g.out, "    _strFinishBoundary(ctx, {decl_id});");
    g.out.push_str("    yield { type: \"committed\" };\n");
    g.out.push_str("  }\n");
    g.out.push_str("  s = ctx.s; _so = ctx._so;\n");
    Ok(())
}

fn emit_streaming_signal(
    g: &mut StreamGen<'_, '_>,
    sig: &WebUIFragmentSignal,
    scope: &LexicalScope<'_>,
) {
    let out = &mut *g.out;
    let analyzed = g.analyzed;
    let keys = &mut *g.keys;
    let temp_id = &mut *g.temp_id;
    if let Some(structural) = structural_signal_value(sig) {
        if structural == "head_start" {
            out.push_str("  if (ctx.str.headMarker) throw new Error(\"duplicate head_start\");\n");
            out.push_str("  _strPut(ctx, '<meta name=\"webui-streaming\" content=\"1\">');\n");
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
            out.push_str("  if (ctx.str.openSpans.length > 0) throw new Error(\"body ended before every component span closed\");\n");
            out.push_str("  if (!ctx.str.bodyInjectEmitted) {\n");
            out.push_str("    if (ctx.bodyInject !== null) _strPut(ctx, ctx.bodyInject);\n");
            out.push_str("    if (ctx.inj.be !== null) _strPut(ctx, ctx.inj.be);\n");
            out.push_str("    ctx.str.bodyInjectEmitted = true;\n");
            out.push_str("  }\n");
            if analyzed.flags.has_deferrable_boundaries {
                out.push_str("  while (ctx.str.deferredCount > 0) {\n");
                out.push_str("    ctx.str.atBodyEnd = true;\n");
                out.push_str("    yield { type: \"bodyEndPause\" };\n");
                out.push_str("  }\n");
                out.push_str("  ctx.str.atBodyEnd = false;\n");
            }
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

    let resolved = emit_resolve_expr(&sig.value, scope, keys);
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
    g: &mut StreamGen<'_, '_>,
    frag_id: &str,
    attr: &WebUIFragmentAttribute,
    scope: &LexicalScope<'_>,
) -> Result<(), CodegenError> {
    let out = &mut *g.out;
    let analyzed = g.analyzed;
    let temp_id = &mut *g.temp_id;
    if attr.attr_start {
        out.push_str("  ctx.ca = Object.create(null); ctx.col = true;\n");
    }

    if let Some(cond) = attr.condition_tree.as_ref() {
        let cond_expr = emit_condition_expr(
            cond,
            scope,
            ConditionSite {
                protocol: analyzed.protocol,
                frag_id,
                directive: ConditionDirective::BooleanAttr(&attr.name),
            },
            g.keys,
        )?;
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
                    parts.push(format!(
                        "_rt({})",
                        emit_resolve_expr(&s.value, scope, g.keys)
                    ));
                }
                Some(Fragment::Message(msg)) => {
                    parts.push(emit_message_expr(msg, scope, g.keys, false));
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

    let resolved = emit_resolve_expr(&attr.value, scope, g.keys);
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
    let uses_shadow = analyzed
        .protocol
        .components
        .get(tag)
        .is_some_and(|c| c.uses_shadow_dom);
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
    if uses_shadow {
        out.push_str("  ctx.str.shadowDepth++;\n");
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
    if uses_shadow {
        out.push_str("  ctx.str.shadowDepth--;\n");
    }
    if owns {
        out.push_str("  ctx.ssr.pop();\n");
    }
    Ok(())
}

fn emit_streaming_if<'a>(
    g: &mut StreamGen<'a, '_>,
    frag_id: &'a str,
    if_cond: &'a WebUIFragmentIf,
    scope: &LexicalScope<'a>,
) -> Result<(), CodegenError> {
    let analyzed = g.analyzed;
    let cond = if_cond.condition.as_ref().ok_or_else(|| {
        let owner = crate::analyze::describe_fragment_owner(analyzed.protocol, frag_id);
        CodegenError::InvalidProtocol(format!(
            "if fragment `{}` in {owner} missing condition",
            if_cond.fragment_id
        ))
    })?;
    let cond_expr = emit_condition_expr(
        cond,
        scope,
        ConditionSite {
            protocol: analyzed.protocol,
            frag_id,
            directive: ConditionDirective::If,
        },
        g.keys,
    )?;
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
        let inner_slot_body = emit_inline_streaming_non_boundary(
            g,
            &if_cond.fragment_id,
            &target_list.fragments,
            scope,
        )?;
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
    frag_id: &'a str,
    for_loop: &'a WebUIFragmentFor,
    scope: &LexicalScope<'a>,
) -> Result<(), CodegenError> {
    let analyzed = g.analyzed;
    let collection_expr = emit_resolve_expr(&for_loop.collection, scope, g.keys);
    let target_list = analyzed
        .protocol
        .fragments
        .get(&for_loop.fragment_id)
        .ok_or_else(|| {
            let owner = crate::analyze::describe_fragment_owner(analyzed.protocol, frag_id);
            CodegenError::InvalidProtocol(format!(
                "missing for target `{}` in {owner}",
                for_loop.fragment_id
            ))
        })?;
    let arr_var = format!("_sa{}", *g.temp_id);
    let idx_var = format!("_si{}", *g.temp_id);
    let val_var = format!("_sl{}", *g.temp_id);
    *g.temp_id += 1;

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
        let obj_var = format!("_slo{}", *g.temp_id);
        *g.temp_id += 1;
        let _ = writeln!(
            g.out,
            "    const {obj_var} = {val_var} !== null && typeof {val_var} === \"object\" && !Array.isArray({val_var});"
        );
        inner_scope.push_loop(&for_loop.item, val_var, obj_var);
        let body = emit_inline_streaming_non_boundary(
            g,
            &for_loop.fragment_id,
            &target_list.fragments,
            &inner_scope,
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
    g: &mut StreamGen<'a, '_>,
    root_id: &'a str,
    fragments: &'a [WebUIFragment],
    scope: &LexicalScope<'a>,
) -> Result<String, CodegenError> {
    let analyzed = g.analyzed;
    let needed = &mut *g.needed;
    let keys = &mut *g.keys;
    let mut buf = String::new();
    let mut temp_id = 1000usize;
    enum Step<'a> {
        Slice(&'a str, &'a [WebUIFragment], usize, LexicalScope<'a>, usize),
        CloseIf,
        CloseFor,
    }
    let mut stack = vec![Step::Slice(root_id, fragments, 0, scope.clone(), 1)];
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
            Step::Slice(cur_id, frags, idx, cur_scope, depth) => {
                let mut i = idx;
                while i < frags.len() {
                    match frags[i].fragment.as_ref() {
                        Some(Fragment::Raw(_)) => {
                            i = emit_coalesced_streaming_raw(&mut buf, "      ", frags, i);
                        }
                        Some(Fragment::Signal(s)) => {
                            let mut unused_helpers = String::new();
                            let mut unused_routes = 0usize;
                            emit_streaming_signal(
                                &mut StreamGen {
                                    out: &mut buf,
                                    deferred_helpers: &mut unused_helpers,
                                    analyzed,
                                    needed,
                                    keys,
                                    temp_id: &mut temp_id,
                                    has_routes: false,
                                    route_counter: &mut unused_routes,
                                },
                                s,
                                &cur_scope,
                            );
                            i += 1;
                        }
                        Some(Fragment::Message(msg)) => {
                            let expr = emit_message_expr(msg, &cur_scope, keys, true);
                            let _ = writeln!(buf, "      _strWrite(ctx, {expr});");
                            i += 1;
                        }
                        Some(Fragment::Attribute(a)) => {
                            let mut unused_helpers = String::new();
                            let mut unused_routes = 0usize;
                            emit_streaming_attribute(
                                &mut StreamGen {
                                    out: &mut buf,
                                    deferred_helpers: &mut unused_helpers,
                                    analyzed,
                                    needed,
                                    keys,
                                    temp_id: &mut temp_id,
                                    has_routes: false,
                                    route_counter: &mut unused_routes,
                                },
                                cur_id,
                                a,
                                &cur_scope,
                            )?;
                            i += 1;
                        }
                        Some(Fragment::Component(c)) => {
                            emit_streaming_component(&mut buf, analyzed, c, &mut temp_id)?;
                            i += 1;
                        }
                        Some(Fragment::IfCond(ic)) => {
                            let cond = ic.condition.as_ref().ok_or_else(|| {
                                let owner = crate::analyze::describe_fragment_owner(
                                    analyzed.protocol,
                                    cur_id,
                                );
                                CodegenError::InvalidProtocol(format!(
                                    "if fragment `{}` in {owner} missing condition",
                                    ic.fragment_id
                                ))
                            })?;
                            let ce = emit_condition_expr(
                                cond,
                                &cur_scope,
                                ConditionSite {
                                    protocol: analyzed.protocol,
                                    frag_id: cur_id,
                                    directive: ConditionDirective::If,
                                },
                                keys,
                            )?;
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
                                stack.push(Step::Slice(
                                    cur_id,
                                    frags,
                                    i + 1,
                                    cur_scope.clone(),
                                    depth,
                                ));
                                stack.push(Step::CloseIf);
                                stack.push(Step::Slice(
                                    &ic.fragment_id,
                                    &body.fragments,
                                    0,
                                    cur_scope,
                                    depth + 1,
                                ));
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
                            let col = emit_resolve_expr(&fl.collection, &cur_scope, keys);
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
                                stack.push(Step::Slice(cur_id, frags, i + 1, cur_scope, depth));
                                stack.push(Step::CloseFor);
                                stack.push(Step::Slice(
                                    &fl.fragment_id,
                                    &body.fragments,
                                    0,
                                    next_scope,
                                    depth + 1,
                                ));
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
    keys: &mut KeyPool,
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
            emit_resolve_expr(trimmed, scope, keys)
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
        ", {}, {}, {key_expr}, false, null, null);",
        boundary.key.is_some(),
        boundary.may_repeat
    );
    let _ = writeln!(out, "  yield {{ type: \"boundary\", boundary: {dvar} }};");
    out.push_str("  s = ctx.s; _so = ctx._so;\n");
    Ok(())
}

fn emit_streaming_session_class(out: &mut String, analyzed: &AnalyzedProtocol<'_>) {
    out.push_str(
        r#"function _strDiscoverBoundary(ctx, declId, owner, name, hasKey, mayRepeat, keyVal, declDeferrable, fallbackFn, runDeferred) {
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
  const deferrable = !!(declDeferrable && st.shadowDepth === 0 && ctx.ssr.length === 0);
  const desc = { instanceId, declarationId: declId, owner, name, deferrable };
  if (key !== undefined) desc.key = key;
  st.pending = { instanceId, declarationId: declId, deferrable, fallbackFn, runDeferred };
  return desc;
}
function _strFinishBoundary(ctx, declId) {
  const st = ctx.str;
  if (st.activeBoundary === null || st.activeDeclId !== declId) {
    throw new Error("boundary end marker has no matching active occurrence");
  }
  const id = st.activeBoundary;
  const updatable = st.activeMode === "updatable";
  _strPut(ctx, "<!--/wb:" + id + "-->");
  _strEmitRangeRecord(ctx, updatable ? 1 : 0, id, declId, st.currentSpan, updatable, 0, null);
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
    st.openSpans.push({ id: spanId, tag, capTags: [], capBits: new Uint8Array(_RC_BYTES), capSeen: null, inlineStyleSrcs: [], deferredCount: 0, outletDepth: st.outletDepth });
    let marker = ' data-ws data-ws-span="' + spanId + '"';
    if (activeB && encSpan !== null) marker += ' data-ws-enclosing="' + encSpan + '"';
    _strPut(ctx, "<!--ws:" + spanId + "-->" + st.openBuf.slice(0, st.openRootOff) + marker + st.openBuf.slice(st.openRootOff));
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
  _strPut(ctx, "<!--/ws:" + sp.id + "-->");
  const savedTags = st.capTags, savedBits = st.capBits, savedSeen = st.capSeen, savedIss = st.inlineStyleSrcs;
  st.capTags = sp.capTags; st.capBits = sp.capBits; st.capSeen = sp.capSeen; st.inlineStyleSrcs = sp.inlineStyleSrcs;
  try {
    _strEmitRangeRecord(ctx, 3, sp.id, null, null, false, sp.deferredCount, null);
  } finally {
    st.capTags = savedTags; st.capBits = savedBits; st.capSeen = savedSeen; st.inlineStyleSrcs = savedIss;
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
    _strPut(ctx, "<!--ws:" + spanId + "-->");
    st.openSpans.push({ id: spanId, tag, capTags: [], capBits: new Uint8Array(_RC_BYTES), capSeen: null, inlineStyleSrcs: [], deferredCount: 0, outletDepth: st.outletDepth });
    st.pendingSpanHost = spanId;
  }
  const comp = _COMP[tag];
  _strPut(ctx, "<" + tag + (comp && comp.inter ? " data-webui-interaction" : ""));
  _strPrepGenRoot(ctx, tag);
  _strPut(ctx, ">");
  _strConsumeGenRoot(st, tag);
  if (st.pendingSpanHost !== null) { st.currentSpan = st.pendingSpanHost; st.pendingSpanHost = null; }
  _strRecordTag(st, tag);
  if (_CSS_MASK & 4) _strPut(ctx, _emitCssModule(ctx, tag));
  const idx = _CIDX[tag];
  if (idx !== undefined) ctx.rc[idx >> 3] |= (1 << (idx & 7));
  const usesSh = !!(comp && comp.sh);
  const owns = _HAS_CLOSURES && usesSh;
  if (owns) ctx.ssr.push({ tag, routed: [] });
  if (usesSh) st.shadowDepth++;
  const savedSs = st.styleSrcScope;
  st.styleSrcScope = false;
  if (spanning) {
    yield* sfn(ctx, null, null);
  } else {
    _strRunBoundaryFree(ctx, () => {
      const fn = _FNS[tag];
      if (!fn) throw new Error("Missing fragment: " + tag);
      _strPut(ctx, fn(ctx, ctx.s, ctx._so, null, null));
    });
  }
  st.styleSrcScope = savedSs;
  if (usesSh) st.shadowDepth--;
  if (owns) ctx.ssr.pop();
  _strPut(ctx, "</" + tag + ">");
  if (spanning) _strFinishSpan(ctx, tag);
}
function* _strRenderRoute(ctx, r, best) {
  const isMatched = best !== null && best.r === r;
  let h = '<webui-route path="' + r.p + '"';
  if (r.f) h += ' component="' + r.f + '"';
  if (r.ex) h += " exact";
  h += _routeNavAttrs(r);
  if (!isMatched) { _strPut(ctx, h + ' style="display:none"></webui-route>'); return; }
  const ri = ctx.routeChainIdx++;
  _strPut(ctx, h + ' data-ri="' + ri + '" active>');
  const savedBase = ctx.routeBase;
  ctx.routeBase = _computeBase(ctx.reqPath, best.m.consumed);
  const savedCh = ctx.routeChildren;
  ctx.routeChildren = r.ch;
  if (r.cf) {
    const cfGen = _SFNS[r.cf];
    if (cfGen) yield* cfGen(ctx, null, null);
    else { const cfFn = _FNS[r.cf]; if (cfFn) _strPut(ctx, cfFn(ctx, ctx.s, ctx._so, null, null)); }
  }
  if (r.f) {
    const comp = _COMP[r.f];
    if (!(_HAS_CLOSURES && comp && comp.sh)) _strPut(ctx, _emitStyleClosure(ctx, r.f, 1));
    yield* _strRenderGenComponent(ctx, r.f);
  }
  ctx.routeBase = savedBase;
  ctx.routeChildren = savedCh;
  _strPut(ctx, "</webui-route>");
}
function* _strRenderOutlet(ctx) {
  const children = ctx.routeChildren;
  ctx.routeChildren = [];
  if (!children || children.length === 0) return;
  const st = ctx.str;
  st.outletDepth++;
  try {
    const best = _bestRoute(children, ctx.reqPath, ctx.routeBase);
    if (best === null) { _strPut(ctx, _hiddenRoutes(children, 0, children.length)); return; }
    _strPut(ctx, _hiddenRoutes(children, 0, best.idx));
    const mc = best.r;
    if (mc.f || mc.cf) {
      const savedBase = ctx.routeBase;
      if (best.m.consumed > 0) ctx.routeBase = _computeBase(ctx.reqPath, best.m.consumed);
      ctx.routeChildren = mc.ch;
      const ri = ctx.routeChainIdx++;
      let h = '<webui-route path="' + mc.p + '"';
      if (mc.f) h += ' component="' + mc.f + '"';
      if (mc.ex) h += " exact";
      h += _routeNavAttrs(mc) + ' data-ri="' + ri + '" active>';
      _strPut(ctx, h);
      if (mc.f) {
        const comp = _COMP[mc.f];
        if (!(_HAS_CLOSURES && comp && comp.sh)) _strPut(ctx, _emitStyleClosure(ctx, mc.f, 1));
      }
      if (mc.cf) {
        const cfGen = _SFNS[mc.cf];
        if (cfGen) yield* cfGen(ctx, null, null);
        else { const cfFn = _FNS[mc.cf]; if (cfFn) _strPut(ctx, cfFn(ctx, ctx.s, ctx._so, null, null)); }
      }
      if (mc.f) yield* _strRenderGenComponent(ctx, mc.f);
      _strPut(ctx, "</webui-route>");
      ctx.routeBase = savedBase;
      ctx.routeChildren = [];
    }
    _strPut(ctx, _hiddenRoutes(children, best.idx + 1, children.length));
  } finally {
    st.outletDepth--;
  }
}
"#,
        );
    }

    if analyzed.flags.has_deferrable_boundaries {
        emit_deferred_patch_helpers(out);
    }
    emit_clone_unwrapped(out);
    emit_streaming_methods(out, analyzed);
}

// The cold buffered projection path uses the same JSON snapshot as streaming,
// reusing values already converted by a scoped read rather than re-running hooks.
fn emit_clone_unwrapped(out: &mut String) {
    let _ = write!(
        out,
        r#"function _cloneUnwrapped(root, allow, outer, converted) {{
  const rootOnly = converted?.size === 1 && converted.has(root);
  const rootArr = Array.isArray(root);
  const out = rootArr ? new Array(root.length) : {{}};
  let rootKeys = null;
  if (!rootArr) {{
    const allKs = Object.keys(root);
    if (allow === null) {{
      rootKeys = allKs;
    }} else {{
      rootKeys = [];
      for (let i = 0; i < allKs.length; i++) if (allow.has(allKs[i])) rootKeys.push(allKs[i]);
    }}
  }}
  const stack = [{{ s: root, d: out, a: rootArr, k: rootKeys, n: rootArr ? root.length : rootKeys.length, i: 0 }}];
  let anc = null;
  while (stack.length > 0) {{
    const f = stack[stack.length - 1];
    const src = f.s, dst = f.d, n = f.n;
    const values = converted?.get(src);
    let pushed = false;
    if (f.a) {{
      while (f.i < n) {{
        const idx = f.i++;
        const cached = values?.has(idx);
        let v = cached ? values.get(idx) : src[idx];
        const t = typeof v;
        if (t === "string" || t === "boolean" || v === null || t === "bigint") {{ dst[idx] = v; continue; }}
        if (t === "number") {{ dst[idx] = Number.isFinite(v) ? v : null; continue; }}
        if (t === "object" || t === "function") {{
          if (!cached) v = _unwrapClone(v, "" + idx);
          if (v !== null && typeof v === "object") {{
            if (v === outer) throw new TypeError("Converting circular structure to JSON");
            if (anc !== null) {{
              if (anc.has(v)) throw new TypeError("Converting circular structure to JSON");
            }} else {{
              for (let j = 0; j < stack.length; j++) {{
                if (stack[j].s === v) throw new TypeError("Converting circular structure to JSON");
              }}
            }}
            const isA = Array.isArray(v);
            const c = isA ? new Array(v.length) : {{}};
            const ck = isA ? null : Object.keys(v);
            dst[idx] = c;
            stack.push({{ s: v, d: c, a: isA, k: ck, n: isA ? v.length : ck.length, i: 0 }});
            if (anc !== null) anc.add(v);
            else if (stack.length >= 16) {{
              anc = new Set();
              for (let j = 0; j < stack.length; j++) anc.add(stack[j].s);
            }}
            pushed = true;
            break;
          }}
          if (typeof v === "number") dst[idx] = Number.isFinite(v) ? v : null;
          else if (v === undefined || typeof v === "function" || typeof v === "symbol") dst[idx] = null;
          else dst[idx] = v;
        }} else {{
          dst[idx] = null;
        }}
      }}
    }} else {{
      const ks = f.k;
      while (f.i < n) {{
        const k = ks[f.i++];
        const cached = values?.has(k);
        if (converted && src === root && k === "$webui") {{ dst[k] = null; continue; }}
        if (rootOnly && src === root && !cached) {{ _setOwn(dst, k, src[k]); continue; }}
        let v = cached ? values.get(k) : src[k];
        const t = typeof v;
        if (t === "string" || t === "boolean" || v === null || t === "bigint") {{ _setOwn(dst, k, v); continue; }}
        if (t === "number") {{ _setOwn(dst, k, Number.isFinite(v) ? v : null); continue; }}
        if (t === "object" || t === "function") {{
          if (!cached) v = _unwrapClone(v, k);
          if (k === "$webui" && src === root && outer === null) _rejectStateLocale(v);
          if (v !== null && typeof v === "object") {{
            if (v === outer) throw new TypeError("Converting circular structure to JSON");
            if (anc !== null) {{
              if (anc.has(v)) throw new TypeError("Converting circular structure to JSON");
            }} else {{
              for (let j = 0; j < stack.length; j++) {{
                if (stack[j].s === v) throw new TypeError("Converting circular structure to JSON");
              }}
            }}
            const isA = Array.isArray(v);
            const c = isA ? new Array(v.length) : {{}};
            const ck = isA ? null : Object.keys(v);
            _setOwn(dst, k, c);
            stack.push({{ s: v, d: c, a: isA, k: ck, n: isA ? v.length : ck.length, i: 0 }});
            if (anc !== null) anc.add(v);
            else if (stack.length >= 16) {{
              anc = new Set();
              for (let j = 0; j < stack.length; j++) anc.add(stack[j].s);
            }}
            pushed = true;
            break;
          }}
          if (v === undefined || typeof v === "function" || typeof v === "symbol") continue;
          _setOwn(dst, k, typeof v === "number" && !Number.isFinite(v) ? null : v);
        }}
      }}
    }}
    if (!pushed) {{
      if (anc !== null) anc.delete(src);
      stack.pop();
    }}
  }}
  return out;
}}
"#
    );
}

fn emit_streaming_methods(out: &mut String, analyzed: &AnalyzedProtocol<'_>) {
    let has_lazy = analyzed.flags.has_lazy_if;
    out.push_str(&format!(
        r#"function _copyOwnObj(obj) {{
  const out = {{ ...obj }};
  return out;
}}
function _snapshotStreamState(rawState, allow) {{
  if (typeof rawState === "string" || rawState instanceof Uint8Array) {{
    return _parseState(rawState);
  }}
  const unwrapped = _unwrapClone(rawState, "");
  if (unwrapped === null || typeof unwrapped !== "object") {{
    return typeof unwrapped === "number" && !Number.isFinite(unwrapped) ? null : unwrapped;
  }}
  return _cloneUnwrapped(unwrapped, allow, null);
}}
function _initStreamState(rawState, allow) {{
  return {{ state: _snapshotStreamState(rawState, allow), keyJson: Object.create(null) }};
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
function _overlayState(cur, next, clone, curKeyJson) {{
  if (!_isObj(next)) {{
    return {{ state: cur, keyJson: curKeyJson, changed: false, chgAll: false, chgKeys: [] }};
  }}
  if (!_isObj(cur)) {{
    return {{ state: clone ? _cloneUnwrapped(next, null, null) : _copyOwnObj(next), keyJson: Object.create(null), changed: true, chgAll: true, chgKeys: [] }};
  }}
  const keys = Object.keys(next);
  if (keys.length === 0) {{
    return {{ state: cur, keyJson: curKeyJson, changed: false, chgAll: false, chgKeys: [] }};
  }}
  let changed = false;
  const merged = _copyOwnObj(cur);
  const nextKeyJson = Object.assign(Object.create(null), curKeyJson);
  const chgKeys = [];
  let chgAll = false;
  for (let i = 0; i < keys.length; i++) {{
    const k = keys[i];
    const nv = clone ? _unwrapClone(next[k], k) : next[k];
    if (k === "$webui") _rejectStateLocale(nv);
    if (nv === undefined || typeof nv === "function" || typeof nv === "symbol") continue;
    const had = _h(cur, k);
    const cv = had ? cur[k] : undefined;
    if (nv === null || typeof nv !== "object") {{
      const norm = typeof nv === "number" && !Number.isFinite(nv) ? null : nv;
      if (!had || cv !== norm) {{
        changed = true;
        _setOwn(merged, k, norm);
        delete nextKeyJson[k];
        if (!chgAll) {{
          if (chgKeys.length >= 32) {{ chgAll = true; chgKeys.length = 0; }}
          else chgKeys.push(k);
        }}
      }}
      continue;
    }}
    if (had && cv === nv && !clone) continue;
    if (clone && nv === next) throw new TypeError("Converting circular structure to JSON");
    const ownedNv = clone ? _cloneUnwrapped(nv, null, next) : nv;
    if (had && _jeq(cv, ownedNv)) continue;
    changed = true;
    delete nextKeyJson[k];
    _setOwn(merged, k, ownedNv);
    if (!chgAll) {{
      if (chgKeys.length >= 32) {{ chgAll = true; chgKeys.length = 0; }}
      else chgKeys.push(k);
    }}
  }}
  return {{ state: merged, keyJson: nextKeyJson, changed, chgAll, chgKeys }};
}}
export function streamResponse(options) {{
  const entryId = (options && options.entry) || _DEF_ENTRY;
  if (!_FNS[entryId] && !_SFNS[entryId]) throw new Error("Missing fragment: " + entryId);
  const reqPath = (options && options.requestPath) || "/";
  const nonce = (options && options.nonce) ? options.nonce : null;
  const headInject = (options && options.headInject) ? options.headInject : null;
  const bodyInject = (options && options.bodyInject) ? options.bodyInject : null;
  const invOpt = (options && options.inventory) ? options.inventory : null;
  const sInvOpt = (options && options.styleInventory) ? options.styleInventory : null;
  if (invOpt) _resolveClientInv(invOpt);
  const knownStyle = sInvOpt ? _resolveClientInv(sInvOpt) : null;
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
    captureStr: false,
    openRootOff: -1,
    openSpans: [],
    openRepeats: 0,
    shadowDepth: 0,
    outletDepth: 0,
    pending: null,
    nextBoundaryId: 0,
    nextSpanId: 0,
    nextSeq: 0,
    stateRev: 0,
    keyJson: Object.create(null),
    rs: {{ seq: null, full: false, whole: [], narrow: [], narrowTags: [], chgAll: false, chgKeys: [] }},
    bootstrapSent: false,
    bodyInjectEmitted: false,
    atBodyEnd: false,
    deferred: Object.create(null),
    deferredCount: 0,
    bodyEnded: false,
    knownStyle,
    sentTmpl: [],
    sentStyles: [],
    styleSrcScope: true,
    emittedStyleSrcs: [],
    inlineStyleSrcs: [],
    capTags: [],
    capBits: new Uint8Array(_RC_BYTES),
    capSeen: null,
    keyed: Object.create(null),
    keyedCount: 0,
    committedModes: [],
    updatableCount: 0,
    updatePlans: [],
  }};
  const ctx = {{
    out: "", bw: null, s: null, _so: false, entryId, reqPath, routeBase: "/", routeChildren: [],
    routeChainIdx: 0, nonce, headInject, bodyInject, invOpt, sInvOpt, inj: {{ he: null, bs: null, be: null, ab: null }},
    ab: _DEF_BASE || null, fastShadow: false, rc: new Uint8Array(_RC_BYTES),
    bis: new Uint8Array(_BIS_BYTES), bss: false, ssr: [], dsr: new Set(),
    ca: null, col: false, ri: 0, headEndEmitted: false, bodyStartEmitted: false,
    bodyEndEmitted: false, casEmitted: false, chainPlan: null, routePlan: null, reach: null,
    hasLazy: {has_lazy}, activeLazy: null, str: st{i18n_ctx},
  }};
  function takeBytes() {{
    if (ctx.bw !== null) {{
      const b = _bwTake(ctx.bw);
      ctx.bw = null;
      return b;
    }}
    if (ctx.out.length > 0) {{ const b = _enc(ctx.out); ctx.out = ""; return b; }}
    return _EMPTY_U8;
  }}
  function stepGen(arg) {{
    try {{
      const res = gen.next(arg);
      const bytes = takeBytes();
      if (res.done) {{
        if (st.deferredCount !== 0) throw new Error("pending boundary lost its continuation");
        if (st.openSpans.length !== 0 || st.pendingSpanTag !== null) throw new Error("traversal completed before every component span closed");
        if (!st.headMarker) throw new Error("streaming protocol is missing the required `head_start` signal before `terminal`");
        if (!st.bodyEnded) throw new Error("streaming render ended before `body_end`; no terminal boundary record was emitted");
        done = true;
        gen = null;
        ctx.s = null;
        ctx._so = false;{i18n_reset}
        ctx.bw = null;
        st.keyJson = Object.create(null);
        return {{ bytes, done: true }};
      }}
      if (res.value.type === "boundary") {{
        return {{ bytes, done: false, boundary: res.value.boundary }};
      }}
      if (res.value.type === "bodyEndPause") {{
        return {{ bytes, done: false }};
      }}
      awaitingAdvance = true;
      return {{ bytes, done: false }};
    }} catch (err) {{
      failed = true;
      gen = null;
      ctx.s = null;
      ctx._so = false;{i18n_reset}
      ctx.out = "";
      if (ctx.bw !== null) {{ ctx.bw.b = null; ctx.bw.p = 0; }}
      st.keyJson = Object.create(null);
      throw err;
    }}
  }}
  function parseMode(mode) {{
    const m = mode === undefined ? "final" : mode;
    if (m !== "final" && m !== "updatable") throw new Error("Invalid boundary mode: " + m);
    return m;
  }}
  function classifyResume(instanceId) {{
    if (st.pending !== null && st.pending.instanceId === instanceId) return 0;
    if (_h(st.deferred, instanceId)) {{
      if (st.atBodyEnd) return 1;
      throw new Error("deferred boundary " + instanceId + " cannot resume before body_end");
    }}
    if (st.pending === null) throw new Error("there is no pending boundary occurrence");
    throw new Error("stale or unexpected boundary instanceId: " + instanceId);
  }}
  return {{
    start(state) {{
      if (failed) throw new Error("the session is poisoned by a previous failure");
      if (started) throw new Error("the streaming response has already started");
      const allow = ({allow_expr});
      const init = _initStreamState(state, allow);
      const inj = _resolveInject(init.state);
      const ab = _effBase(inj);
      ctx.s = init.state;
      ctx._so = _isObj(ctx.s);
      st.keyJson = init.keyJson;
      ctx.inj = inj;
      ctx.ab = ab;
      started = true;
      const entryGen = _SFNS[entryId];
      gen = entryGen ? entryGen(ctx, null, null) : (function*() {{ _strPut(ctx, _FNS[entryId](ctx, ctx.s, ctx._so, null, null)); }})();
      return stepGen(false);
    }},
    resume(instanceId, state, mode) {{
      if (failed) throw new Error("the session is poisoned by a previous failure");
      if (!started || done || awaitingAdvance) throw new Error("resume called out of order");
      const kind = classifyResume(instanceId);
      const m = parseMode(mode);
      if (m === "updatable" && st.updatableCount >= _MAX_UPDATABLE) throw new Error("updatable boundary limit exceeded (" + _MAX_UPDATABLE + ")");
      const proto = typeof state === "object" && state !== null ? Object.getPrototypeOf(state) : undefined;
      const isPlainObj = proto === Object.prototype || proto === null;
      const emptyPatch = ctx._so && isPlainObj && typeof state.toJSON !== "function" && Object.keys(state).length === 0;
      if (!emptyPatch) {{
        const parsed = _parseState(state);
        const ov = _overlayState(ctx.s, parsed, typeof state !== "string" && !(state instanceof Uint8Array), st.keyJson);
        if (ov.changed) {{
          const inj = _resolveInject(ov.state);
          const ab = _effBase(inj);
          ctx.s = ov.state;
          ctx._so = _isObj(ctx.s);
          st.keyJson = ov.keyJson;
          ctx.inj = inj;
          ctx.ab = ab;
          st.stateRev++;
          if (ov.chgAll) {{ st.rs.chgAll = true; st.rs.chgKeys = []; }}
          else for (let i = 0; i < ov.chgKeys.length; i++) _rsRecord(st.rs, ov.chgKeys[i]);
        }}
      }}
      if (kind === 1) {{
        const def = st.deferred[instanceId];
        delete st.deferred[instanceId];
        st.deferredCount--;
        try {{
          return {_commit_deferred}(ctx, def, m);
        }} catch (err) {{
          failed = true;
          gen = null;
          ctx.s = null;
          ctx._so = false;{i18n_reset}
          ctx.out = "";
          if (ctx.bw !== null) {{ ctx.bw.b = null; ctx.bw.p = 0; }}
          throw err;
        }}
      }}
      const p = st.pending;
      st.pending = null;
      st.activeBoundary = p.instanceId;
      st.activeDeclId = p.declarationId;
      st.activeMode = m;
      st.capTags = [];
      st.capBits.fill(0);
      st.capSeen = null;
      _strPut(ctx, "<!--wb:" + p.instanceId + "-->");
      return stepGen(false);
    }},
    resumeCurrent(instanceId, mode) {{
      if (failed) throw new Error("the session is poisoned by a previous failure");
      if (!started || done || awaitingAdvance) throw new Error("resumeCurrent called out of order");
      const kind = classifyResume(instanceId);
      const m = parseMode(mode);
      if (m === "updatable" && st.updatableCount >= _MAX_UPDATABLE) throw new Error("updatable boundary limit exceeded (" + _MAX_UPDATABLE + ")");
      if (kind === 1) {{
        const def = st.deferred[instanceId];
        delete st.deferred[instanceId];
        st.deferredCount--;
        try {{
          return {_commit_deferred}(ctx, def, m);
        }} catch (err) {{
          failed = true;
          gen = null;
          ctx.s = null;
          ctx._so = false;{i18n_reset}
          ctx.out = "";
          if (ctx.bw !== null) {{ ctx.bw.b = null; ctx.bw.p = 0; }}
          throw err;
        }}
      }}
      const p = st.pending;
      st.pending = null;
      st.activeBoundary = p.instanceId;
      st.activeDeclId = p.declarationId;
      st.activeMode = m;
      st.capTags = [];
      st.capBits.fill(0);
      st.capSeen = null;
      _strPut(ctx, "<!--wb:" + p.instanceId + "-->");
      return stepGen(false);
    }},
    advance() {{
      if (failed) throw new Error("the session is poisoned by a previous failure");
      if (!started || done) throw new Error(done ? "the streaming response has already completed" : "advance called out of order");
      if (awaitingAdvance) {{
        awaitingAdvance = false;
        return stepGen(false);
      }}
      if (st.pending !== null) {{
        if (!st.pending.deferrable || st.shadowDepth > 0 || ctx.ssr.length > 0) {{
          throw new Error("boundary declaration " + st.pending.declarationId + " is not deferrable out of order");
        }}
        try {{
          const p = st.pending;
          st.pending = null;
          if (p.fallbackFn === null) {{
            _strPut(ctx, '<?marker name="wb' + p.instanceId + '">');
          }} else {{
            _strPut(ctx, '<?start name="wb' + p.instanceId + '">');
            _strRunBoundaryFree(ctx, () => {{ _strPut(ctx, p.fallbackFn()); }});
            _strPut(ctx, "<?end>");
          }}
          const topSpan = st.openSpans.length > 0 ? st.openSpans[st.openSpans.length - 1] : null;
          const ownerSpan = topSpan && topSpan.outletDepth === st.outletDepth ? topSpan : null;
          let enclosingSpan = null, enclosingSpanTag = null;
          if (ownerSpan) {{
            ownerSpan.deferredCount++;
            enclosingSpan = ownerSpan.id;
            enclosingSpanTag = ownerSpan.tag;
          }}
          st.deferred[p.instanceId] = {{
            instanceId: p.instanceId,
            declarationId: p.declarationId,
            run: p.runDeferred,
            routeBase: ctx.routeBase,
            routeChildren: ctx.routeChildren.slice(),
            styleSrcScope: st.styleSrcScope,
            enclosingSpan,
            enclosingSpanTag,
          }};
          st.deferredCount++;
        }} catch (err) {{
          failed = true;
          gen = null;
          ctx.s = null;
          ctx._so = false;{i18n_reset}
          ctx.out = "";
          if (ctx.bw !== null) {{ ctx.bw.b = null; ctx.bw.p = 0; }}
          throw err;
        }}
        return stepGen(true);
      }}
      if (st.atBodyEnd) {{
        if (st.deferredCount > 0) {{
          throw new Error("streaming response cannot complete with " + st.deferredCount + " unresolved deferred boundary occurrence(s)");
        }}
        return stepGen(false);
      }}
      throw new Error("advance called out of order");
    }},
    deferredCount() {{
      return st.deferredCount;
    }},
    update(instanceId, patch) {{
      if (failed) throw new Error("the session is poisoned by a previous failure");
      if (!started || done) throw new Error("update called outside active streaming response");
      const parsed = _parseState(patch);
      if (!_isObj(parsed)) throw new Error("state update payload must be a JSON object");
      _stateMetadata(parsed);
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
export function renderStreaming(state, onChunk, options) {{
  if (typeof onChunk !== "function") throw new TypeError("renderStreaming requires an onChunk callback");
  const entryId = (options && options.entry) || _DEF_ENTRY;
  if (!_FNS[entryId] && !_SFNS[entryId]) throw new Error("Missing fragment: " + entryId);
  const reqPath = (options && options.requestPath) || "/";
  const nonce = (options && options.nonce) ? options.nonce : null;
  const headInject = (options && options.headInject) ? options.headInject : null;
  const bodyInject = (options && options.bodyInject) ? options.bodyInject : null;
  const invOpt = (options && options.inventory) ? options.inventory : null;
  const sInvOpt = (options && options.styleInventory) ? options.styleInventory : null;
  if (invOpt) _resolveClientInv(invOpt);
  const knownStyle = sInvOpt ? _resolveClientInv(sInvOpt) : null;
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
    captureStr: false,
    openRootOff: -1,
    openSpans: [],
    openRepeats: 0,
    shadowDepth: 0,
    outletDepth: 0,
    pending: null,
    nextBoundaryId: 0,
    nextSpanId: 0,
    nextSeq: 0,
    stateRev: 0,
    keyJson: Object.create(null),
    rs: {{ seq: null, full: false, whole: [], narrow: [], narrowTags: [], chgAll: false, chgKeys: [] }},
    bootstrapSent: false,
    bodyInjectEmitted: false,
    atBodyEnd: false,
    deferred: Object.create(null),
    deferredCount: 0,
    bodyEnded: false,
    knownStyle,
    sentTmpl: [],
    sentStyles: [],
    styleSrcScope: true,
    emittedStyleSrcs: [],
    inlineStyleSrcs: [],
    capTags: [],
    capBits: new Uint8Array(_RC_BYTES),
    capSeen: null,
    keyed: Object.create(null),
    keyedCount: 0,
    committedModes: [],
    updatableCount: 0,
    updatePlans: [],
  }};
  const ctx = {{
    out: "", bw: null, s: null, _so: false, entryId, reqPath, routeBase: "/", routeChildren: [],
    routeChainIdx: 0, nonce, headInject, bodyInject, invOpt, sInvOpt, inj: {{ he: null, bs: null, be: null, ab: null }},
    ab: _DEF_BASE || null, fastShadow: false, rc: new Uint8Array(_RC_BYTES),
    bis: new Uint8Array(_BIS_BYTES), bss: false, ssr: [], dsr: new Set(),
    ca: null, col: false, ri: 0, headEndEmitted: false, bodyStartEmitted: false,
    bodyEndEmitted: false, casEmitted: false, chainPlan: null, routePlan: null, reach: null,
    hasLazy: {has_lazy}, activeLazy: null, str: st{i18n_ctx},
  }};
  const allow = ({allow_expr});
  const s = _snapshotStreamState(state, allow);
  const inj = _resolveInject(s);
  const ab = _effBase(inj);
  ctx.s = s;
  ctx._so = _isObj(s);
  ctx.inj = inj;
  ctx.ab = ab;
  function emitFlush() {{
    if (ctx.bw !== null) {{
      const b = _bwTake(ctx.bw);
      ctx.bw = null;
      if (b.byteLength > 0) onChunk(b);
    }} else if (ctx.out.length > 0) {{
      const b = _enc(ctx.out);
      ctx.out = "";
      onChunk(b);
    }}
  }}
  const entryGen = _SFNS[entryId];
  const gen = entryGen ? entryGen(ctx, null, null) : (function*() {{ _strPut(ctx, _FNS[entryId](ctx, ctx.s, ctx._so, null, null)); }})();
  let res = gen.next(false);
  while (!res.done) {{
    if (res.value.type === "boundary") {{
      const p = st.pending;
      st.pending = null;
      st.activeBoundary = p.instanceId;
      st.activeDeclId = p.declarationId;
      st.activeMode = "final";
      st.capTags = [];
      st.capBits.fill(0);
      st.capSeen = null;
      _strPut(ctx, "<!--wb:" + p.instanceId + "-->");
    }} else if (res.value.type === "committed") {{
      emitFlush();
    }}
    res = gen.next(false);
  }}
  if (st.deferredCount !== 0) throw new Error("pending boundary lost its continuation");
  if (st.openSpans.length !== 0 || st.pendingSpanTag !== null) throw new Error("traversal completed before every component span closed");
  if (!st.headMarker) throw new Error("streaming protocol is missing the required `head_start` signal before `terminal`");
  if (!st.bodyEnded) throw new Error("streaming render ended before `body_end`; no terminal boundary record was emitted");
  emitFlush();
}}
"#,
        _commit_deferred = if analyzed.flags.has_deferrable_boundaries {
            "_strCommitDeferred"
        } else {
            "null"
        },
        _update_reads = if analyzed.flags.has_hydration_reads {
            "_selectReadPlans(plan.tags, plan.keys, true)"
        } else {
            "null"
        },
        allow_expr = if analyzed.flags.has_routes && analyzed.hydration && !analyzed.flags.has_lazy_if {
            "_getRouteNeededRoots(_getCtxRoutePlan(ctx), entryId, reqPath)"
        } else {
            "null"
        },
        i18n_ctx = if analyzed.flags.has_messages {
            ", i18n: _requireLocalePack(options)"
        } else {
            ""
        },
        i18n_reset = if analyzed.flags.has_messages {
            " ctx.i18n = null;"
        } else {
            ""
        }
    ));
}

/// Emit HTML5 preload hoisting and `<template for="wb{id}">` deferred patch helpers
/// matching `webui_handler::streaming::preload_hoist` and `emit_deferred_patch`.
fn emit_deferred_patch_helpers(out: &mut String) {
    out.push_str(
        r#"function _isHtmlWs(c) { return c === 32 || c === 9 || c === 10 || c === 13 || c === 12; }
function _isTagDelim(c) { return c === 62 || c === 47 || _isHtmlWs(c); }
function _findTagClose(s, pos) {
  const n = s.length;
  while (pos < n) {
    const c = s.charCodeAt(pos);
    if (c === 62) return pos;
    if (c === 34 || c === 39) {
      const q = s.indexOf(c === 34 ? '"' : "'", pos + 1);
      if (q === -1) return -1;
      pos = q + 1;
    } else pos++;
  }
  return -1;
}
function _hasSelfCloseSlash(s, attrStart, close) {
  if (close <= attrStart || s.charCodeAt(close - 1) !== 47) return false;
  let st = 0, q = 0;
  for (let i = attrStart; i < close - 1; i++) {
    const b = s.charCodeAt(i);
    if (st === 0) { if (!_isHtmlWs(b) && b !== 47) st = 1; }
    else if (st === 1) { if (b === 61) st = 3; else if (_isHtmlWs(b)) st = 2; else if (b === 47) st = 0; }
    else if (st === 2) { if (b === 61) st = 3; else if (!_isHtmlWs(b) && b !== 47) st = 1; }
    else if (st === 3) { if (!_isHtmlWs(b)) { if (b === 34 || b === 39) { st = 4; q = b; } else st = 5; } }
    else if (st === 4) { if (b === q) st = 0; }
    else { if (_isHtmlWs(b)) st = 0; }
  }
  return st < 3;
}
function _parseHtmlTag(s, start) {
  const n = s.length;
  if (start >= n || s.charCodeAt(start) !== 60) return null;
  let cur = start + 1;
  const closing = cur < n && s.charCodeAt(cur) === 47;
  if (closing) cur++;
  if (cur >= n) return null;
  const c0 = s.charCodeAt(cur);
  if (!((c0 >= 65 && c0 <= 90) || (c0 >= 97 && c0 <= 122))) return null;
  const nameStart = cur++;
  while (cur < n && !_isTagDelim(s.charCodeAt(cur))) cur++;
  const name = s.slice(nameStart, cur);
  const close = _findTagClose(s, cur);
  if (close === -1) return null;
  const selfClosing = !closing && _hasSelfCloseSlash(s, cur, close);
  const attrs = closing ? "" : s.slice(cur, selfClosing ? close - 1 : close);
  return { name, lower: name.toLowerCase(), attrs, closing, selfClosing, end: close + 1 };
}
function _iterAttrs(attrs, cb) {
  const n = attrs.length;
  let cur = 0;
  while (cur < n) {
    while (cur < n && (_isHtmlWs(attrs.charCodeAt(cur)) || attrs.charCodeAt(cur) === 47 || attrs.charCodeAt(cur) === 61)) cur++;
    if (cur >= n) break;
    const ns = cur;
    while (cur < n && !_isHtmlWs(attrs.charCodeAt(cur)) && attrs.charCodeAt(cur) !== 61 && attrs.charCodeAt(cur) !== 47) cur++;
    const name = attrs.slice(ns, cur).toLowerCase();
    while (cur < n && _isHtmlWs(attrs.charCodeAt(cur))) cur++;
    let val = undefined;
    if (cur < n && attrs.charCodeAt(cur) === 61) {
      cur++;
      while (cur < n && _isHtmlWs(attrs.charCodeAt(cur))) cur++;
      if (cur >= n) val = "";
      else if (attrs.charCodeAt(cur) === 34 || attrs.charCodeAt(cur) === 39) {
        const qc = attrs.charCodeAt(cur++);
        const vs = cur;
        const ve = attrs.indexOf(qc === 34 ? '"' : "'", vs);
        if (ve === -1) { val = attrs.slice(vs); cur = n; }
        else { val = attrs.slice(vs, ve); cur = ve + 1; }
      } else {
        const vs = cur;
        while (cur < n && !_isHtmlWs(attrs.charCodeAt(cur))) cur++;
        val = attrs.slice(vs, cur);
      }
    }
    cb(name, val);
  }
}
const _VOID_TAGS = new Set(["area","base","br","col","embed","hr","img","input","link","meta","param","source","track","wbr"]);
const _RAW_TAGS = new Set(["script","style","textarea","title","xmp","iframe","noembed","noframes","noscript","plaintext"]);
function _finishEscDashes(s, cur) {
  const n = s.length;
  while (cur < n && s.charCodeAt(cur) === 45) cur++;
  return cur < n && s.charCodeAt(cur) === 62 ? [cur + 1, true] : [cur, false];
}
function _matchScriptTag(s, ns) {
  const ne = ns + 6;
  return ne < s.length && s.slice(ns, ne).toLowerCase() === "script" && _isTagDelim(s.charCodeAt(ne)) ? ne : -1;
}
function _findScriptClose(s, start) {
  const n = s.length;
  let st = 0, cur = start;
  while (cur < n) {
    if (st === 0) {
      const pos = s.indexOf("<", cur);
      if (pos === -1) break;
      if (s.startsWith("<!--", pos)) {
        const r = _finishEscDashes(s, pos + 4);
        cur = r[0];
        if (!r[1]) st = 1;
        continue;
      }
      if (pos + 1 < n && s.charCodeAt(pos + 1) === 47) {
        const ne = _matchScriptTag(s, pos + 2);
        if (ne !== -1) {
          const gt = _findTagClose(s, ne);
          return gt === -1 ? n : gt + 1;
        }
      }
      cur = pos + 1;
    } else {
      let pos = cur;
      while (pos < n && s.charCodeAt(pos) !== 60 && s.charCodeAt(pos) !== 45) pos++;
      if (pos >= n) break;
      if (s.charCodeAt(pos) === 45) {
        if (pos + 1 < n && s.charCodeAt(pos + 1) === 45) {
          const r = _finishEscDashes(s, pos + 2);
          if (r[1]) st = 0;
          cur = r[0];
        } else cur = pos + 1;
      } else if (pos + 1 < n && s.charCodeAt(pos + 1) === 47) {
        const ne = _matchScriptTag(s, pos + 2);
        if (ne !== -1) {
          if (st === 1) {
            const gt = _findTagClose(s, ne);
            return gt === -1 ? n : gt + 1;
          }
          st = 1;
          cur = ne + 1;
        } else cur = pos + 1;
      } else if (st === 1) {
        const ne = _matchScriptTag(s, pos + 1);
        if (ne !== -1) { st = 2; cur = ne + 1; }
        else cur = pos + 1;
      } else cur = pos + 1;
    }
  }
  return n;
}
function _findRawTextClose(s, start, tagLower) {
  if (tagLower === "script") return _findScriptClose(s, start);
  if (tagLower === "plaintext") return s.length;
  const n = s.length, tlen = tagLower.length;
  let cur = start;
  while (cur < n) {
    const pos = s.indexOf("<", cur);
    if (pos === -1) break;
    const ns = pos + 2, ne = ns + tlen;
    if (ne < n && s.charCodeAt(pos + 1) === 47 && s.slice(ns, ne).toLowerCase() === tagLower && _isTagDelim(s.charCodeAt(ne))) {
      const gt = _findTagClose(s, ne);
      return gt === -1 ? n : gt + 1;
    }
    cur = pos + 1;
  }
  return n;
}
function _mayContainLink(s) {
  const n = s.length;
  let pos = 0;
  while (pos < n) {
    const lt = s.indexOf("<", pos);
    if (lt === -1) return false;
    const st = lt + 1;
    if (st + 4 <= n && s.slice(st, st + 4).toLowerCase() === "link" && (st + 4 === n || _isTagDelim(s.charCodeAt(st + 4)))) {
      return true;
    }
    pos = st;
  }
  return false;
}
function _dqAttr(name, val) {
  return " " + name + '="' + (val.indexOf('"') === -1 ? val : val.replaceAll('"', "&quot;")) + '"';
}
function _hoistPreloadLinks(html, respNonce) {
  if (!_mayContainLink(html)) return { hoisted: "", body: html };
  const n = html.length;
  let idx = 0, shadowDepth = 0, inertDepth = 0, hoisted = "";
  const tplStack = [], nsFrames = [], omitted = [], seenStyles = new Set();
  while (idx < n) {
    const lt = html.indexOf("<", idx);
    if (lt === -1) break;
    idx = lt;
    if (html.startsWith("<!--", idx)) {
      const ce = html.indexOf("-->", idx + 4);
      idx = ce === -1 ? n : ce + 3;
      continue;
    }
    const inForeign = nsFrames.length > 0 && nsFrames[nsFrames.length - 1].ownForeign;
    if (inForeign && html.startsWith("<![CDATA[", idx)) {
      const ce = html.indexOf("]]>", idx + 9);
      idx = ce === -1 ? n : ce + 3;
      continue;
    }
    const c1 = idx + 1 < n ? html.charCodeAt(idx + 1) : 0;
    if (c1 === 33 || c1 === 63) {
      const gt = html.indexOf(">", idx + 2);
      idx = gt === -1 ? n : gt + 1;
      continue;
    }
    const tag = _parseHtmlTag(html, idx);
    if (tag === null) { idx++; continue; }
    const curNs = nsFrames.length > 0 ? nsFrames[nsFrames.length - 1].ns : 0;
    const inHtml = curNs === 0 || curNs === 3;
    if (tag.closing) {
      if (inHtml && tag.lower === "template" && tplStack.length > 0) {
        if (tplStack.pop()) shadowDepth--;
        else inertDepth--;
      }
      if (nsFrames.length > 0) {
        for (let k = nsFrames.length - 1; k >= 0; k--) {
          if (nsFrames[k].tag === tag.lower) { nsFrames.length = k; break; }
        }
      }
      idx = tag.end;
      continue;
    }
    if (inHtml && _RAW_TAGS.has(tag.lower)) {
      idx = _findRawTextClose(html, tag.end, tag.lower);
      continue;
    }
    if (inHtml && tag.lower === "template") {
      let isShadow = false;
      _iterAttrs(tag.attrs, (an) => { if (an === "shadowrootmode") isShadow = true; });
      tplStack.push(isShadow);
      if (isShadow) shadowDepth++; else inertDepth++;
      idx = tag.end;
      continue;
    }
    if (inHtml && inertDepth === 0 && tag.lower === "link") {
      let isPre = false, isStyle = false, isAlt = false, dis = false, isWRes = false;
      let href, nonce, cross, hasCross = false, integ, refpol, fprio, media;
      _iterAttrs(tag.attrs, (an, av) => {
        if (an === "rel" && av !== undefined) {
          let p = 0;
          while (p < av.length) {
            while (p < av.length && _isHtmlWs(av.charCodeAt(p))) p++;
            if (p >= av.length) break;
            const ts = p;
            while (p < av.length && !_isHtmlWs(av.charCodeAt(p))) p++;
            const tok = av.slice(ts, p).toLowerCase();
            if (tok === "stylesheet") isStyle = true;
            else if (tok === "alternate") isAlt = true;
            else if (tok === "preload" || tok === "modulepreload") isPre = true;
          }
        } else if (an === "href") href = av;
        else if (an === "nonce") nonce = av;
        else if (an === "crossorigin") { hasCross = true; cross = av; }
        else if (an === "integrity") integ = av;
        else if (an === "referrerpolicy") refpol = av;
        else if (an === "fetchpriority") fprio = av;
        else if (an === "media") media = av;
        else if (an === "disabled") dis = true;
        else if (an === "data-webui-resource") isWRes = true;
      });
      if (isStyle && !isAlt && !dis && href) {
        const dkey = href + "\0" + (media === undefined ? "\x01" : media) + "\0" + (!hasCross ? "\x01" : (cross === undefined ? "\x02" : cross));
        if (!seenStyles.has(dkey)) {
          seenStyles.add(dkey);
          let h = '<link rel="preload" as="style"' + _dqAttr("href", href);
          if (hasCross) h += cross !== undefined ? _dqAttr("crossorigin", cross) : " crossorigin";
          if (integ !== undefined) h += _dqAttr("integrity", integ);
          if (refpol !== undefined) h += _dqAttr("referrerpolicy", refpol);
          if (fprio !== undefined) h += _dqAttr("fetchpriority", fprio);
          if (media !== undefined) h += _dqAttr("media", media);
          if (nonce !== undefined) h += _dqAttr("nonce", nonce);
          else if (isWRes && respNonce !== null) h += ' nonce="' + _e(respNonce) + '"';
          hoisted += h + ">";
        }
      } else if (shadowDepth === 0 && isPre) {
        hoisted += html.slice(idx, tag.end);
        omitted.push(idx, tag.end);
      }
    }
    if (!tag.selfClosing && !(inHtml && _VOID_TAGS.has(tag.lower))) {
      let nextNs = 0, ownF = false;
      if (curNs === 0) {
        if (tag.lower === "svg") { nextNs = 1; ownF = true; }
        else if (tag.lower === "math") { nextNs = 2; ownF = true; }
      } else if (curNs === 1) {
        ownF = true;
        nextNs = (tag.lower === "foreignobject" || tag.lower === "desc" || tag.lower === "title") ? 0 : 1;
      } else if (curNs === 2) {
        ownF = true;
        if (tag.lower === "mi" || tag.lower === "mo" || tag.lower === "mn" || tag.lower === "ms" || tag.lower === "mtext") nextNs = 3;
        else if (tag.lower === "annotation-xml") {
          let htmlEnc = false;
          _iterAttrs(tag.attrs, (an, av) => {
            if (an === "encoding" && av !== undefined) {
              const ev = av.toLowerCase();
              if (ev === "text/html" || ev === "application/xhtml+xml") htmlEnc = true;
            }
          });
          nextNs = htmlEnc ? 0 : 2;
        } else nextNs = 2;
      } else {
        if (tag.lower === "mglyph" || tag.lower === "malignmark") { nextNs = 2; ownF = true; }
        else if (tag.lower === "svg") { nextNs = 1; ownF = true; }
        else if (tag.lower === "math") { nextNs = 2; ownF = true; }
      }
      if (nsFrames.length > 0 || ownF || nextNs !== 0) {
        nsFrames.push({ tag: tag.lower, ns: nextNs, ownForeign: ownF });
      }
    }
    idx = tag.end;
  }
  if (omitted.length === 0) return { hoisted, body: html };
  let stripped = "", cur = 0;
  for (let i = 0; i < omitted.length; i += 2) {
    if (omitted[i] > cur) stripped += html.slice(cur, omitted[i]);
    cur = omitted[i + 1];
  }
  if (cur < n) stripped += html.slice(cur);
  return { hoisted, body: stripped };
}
function _strCommitDeferred(ctx, def, mode) {
  const st = ctx.str;
  const savedOut = ctx.out, savedBw = ctx.bw, savedCap = st.captureStr, savedBase = ctx.routeBase, savedCh = ctx.routeChildren, savedSs = st.styleSrcScope, savedSpan = st.currentSpan;
  ctx.out = "";
  ctx.bw = null;
  st.captureStr = true;
  ctx.routeBase = def.routeBase;
  ctx.routeChildren = def.routeChildren;
  st.styleSrcScope = def.styleSrcScope;
  st.currentSpan = def.enclosingSpan;
  st.activeBoundary = def.instanceId;
  st.activeDeclId = def.declarationId;
  st.activeMode = mode;
  st.capTags = [];
  st.capBits.fill(0);
  st.capSeen = null;
  st.inlineStyleSrcs = [];
  let rawBody;
  try {
    const subGen = def.run();
    const subRes = subGen.next();
    if (!subRes.done) throw new Error("deferred boundary body did not stop at its end marker");
    rawBody = ctx.out;
  } finally {
    ctx.out = savedOut;
    ctx.bw = savedBw;
    st.captureStr = savedCap;
    ctx.routeBase = savedBase;
    ctx.routeChildren = savedCh;
    st.styleSrcScope = savedSs;
    st.currentSpan = savedSpan;
  }
  const h = _hoistPreloadLinks(rawBody, ctx.nonce);
  const id = def.instanceId;
  const updatable = mode === "updatable";
  const scriptless = def.enclosingSpan === null && !updatable && st.capTags.length === 0;
  if (h.hoisted.length > 0) _strPut(ctx, h.hoisted);
  _strPut(ctx, '<template for="wb' + id + '">');
  if (scriptless) {
    _strPut(ctx, h.body + "</template>\n");
    st.inlineStyleSrcs = [];
    st.activeBoundary = null;
    st.activeDeclId = null;
  } else {
    _strPut(ctx, "<!--wb:" + id + "-->" + h.body + "<!--/wb:" + id + "-->");
    _strEmitRangeRecord(ctx, updatable ? 1 : 0, id, def.declarationId, def.enclosingSpan, updatable, 0, def.enclosingSpanTag);
    _strPut(ctx, "</template>\n");
    if (updatable) st.updatableCount++;
    st.activeBoundary = null;
    st.activeDeclId = null;
  }
  st.committedModes[id] = mode;
  let bytes;
  if (ctx.bw !== null) { bytes = _bwTake(ctx.bw); ctx.bw = null; }
  else if (ctx.out.length > 0) { bytes = _enc(ctx.out); ctx.out = ""; }
  else bytes = _EMPTY_U8;
  return { bytes, done: false };
}
"#,
    );
}
