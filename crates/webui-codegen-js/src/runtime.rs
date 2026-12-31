// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Minimal, dead-code-eliminated JS runtime helpers emitted into the AOT ESM module.

use crate::analyze::AnalyzedProtocol;

/// Emit only the runtime helpers required by `analyzed`.
pub(crate) fn emit_runtime(out: &mut String, analyzed: &AnalyzedProtocol<'_>) {
    emit_core_helpers(out, analyzed);
    if analyzed.flags.has_message_paths && !analyzed.flags.has_boundaries {
        emit_unwrap_clone(out);
    }
    if analyzed.flags.has_messages {
        crate::i18n::emit_i18n_runtime(out, analyzed.flags.has_message_paths);
    }
    if analyzed.flags.has_predicates {
        emit_predicate_helpers(out);
    }
    emit_inventory_and_base_helpers(out);
    emit_style_helpers(out, analyzed);
    if analyzed.flags.has_routes {
        emit_route_helpers(out);
    }
    if analyzed.flags.has_hydration_reads {
        emit_hydration_read_helpers(out);
    }
    if analyzed.flags.has_virtual {
        emit_virtual_ssr_helpers(out);
    }
    emit_bootstrap_helpers(out, analyzed);
}

// Normalize once per operand, before the translation may use it multiple
// times. Shared with the streaming state snapshot for boxed/JSON values.
pub(crate) fn emit_unwrap_clone(out: &mut String) {
    out.push_str(
        r#"function _unwrapClone(v, key) {
  if (v !== null && (typeof v === "object" || typeof v === "function")) {
    if (typeof v.toJSON === "function") v = v.toJSON(key);
    if (v !== null && typeof v === "object" && !Array.isArray(v)) {
      const p = Object.getPrototypeOf(v);
      if (p !== Object.prototype && p !== null) v = _unboxObj(v);
    }
  }
  return v;
}
"#,
    );
}

fn emit_core_helpers(out: &mut String, analyzed: &AnalyzedProtocol<'_>) {
    out.push_str(
        r#"const _h = Object.hasOwn;
const _ABS = Symbol();
let _lv;
const _B = typeof Buffer === "function" && typeof Bun === "undefined" ? Buffer : null;
const _te = _B ? null : new TextEncoder();
const _byteLen = typeof Buffer === "function"
  ? Buffer.byteLength
  : (s) => {
      const n = s.length;
      let b = n;
      for (let i = 0; i < n; i++) {
        const c = s.charCodeAt(i);
        if (c >= 0x80) {
          if (c < 0x800) b += 1;
          else if (c >= 0xd800 && c <= 0xdbff && i + 1 < n) {
            const c2 = s.charCodeAt(i + 1);
            if (c2 >= 0xdc00 && c2 <= 0xdfff) { b += 2; i++; } else b += 2;
          } else b += 2;
        }
      }
      return b;
    };
let _td = null;
const _HAS_JSON_SRC = (() => {
  let ok = false;
  JSON.parse("1", (_k, _v, c) => { ok = !!(c && c.source === "1"); return 1; });
  return ok;
})();
const _I64_MIN = -9223372036854775808n;
const _U64_MAX = 18446744073709551615n;
const _EMPTY_U8 = _B ? _B.alloc(0) : new Uint8Array(0);
function _enc(s) { return _B ? _B.from(s) : _te.encode(s); }
let _bwHint = 16384;
let _bwStreamHint = 16384;
function _bwNew(cap) {
  return { b: _B ? _B.allocUnsafe(cap) : new Uint8Array(cap), p: 0, hs: 0 };
}
function _bwGrow(w, need) {
  let cap = w.b.length;
  const min = w.p + need;
  if (cap < 65536) {
    while (cap < min) cap <<= 1;
  } else {
    const grown = cap + (cap >> 1);
    cap = grown >= min ? grown : ((min + 8191) & ~4095);
  }
  const next = _B ? _B.allocUnsafe(cap) : new Uint8Array(cap);
  if (_B) w.b.copy(next, 0, 0, w.p);
  else next.set(w.b.subarray(0, w.p));
  w.b = next;
}
function _bwFlushHs(w) {
  if (w.hs === 0) return;
  if (w.p + 3 > w.b.length) _bwGrow(w, 3);
  w.b[w.p] = 0xef; w.b[w.p + 1] = 0xbf; w.b[w.p + 2] = 0xbd;
  w.p += 3;
  w.hs = 0;
}
function _bwStr(w, s) {
  let n = s.length;
  if (n === 0) return;
  if (w.hs !== 0) {
    const c0 = s.charCodeAt(0);
    if (c0 >= 0xdc00 && c0 <= 0xdfff) {
      const cp = 0x10000 + ((w.hs - 0xd800) << 10) + (c0 - 0xdc00);
      if (w.p + 4 > w.b.length) _bwGrow(w, 4);
      w.b[w.p] = 0xf0 | (cp >> 18);
      w.b[w.p + 1] = 0x80 | ((cp >> 12) & 0x3f);
      w.b[w.p + 2] = 0x80 | ((cp >> 6) & 0x3f);
      w.b[w.p + 3] = 0x80 | (cp & 0x3f);
      w.p += 4;
      w.hs = 0;
      if (n === 1) return;
      s = s.slice(1);
      n--;
    } else {
      _bwFlushHs(w);
    }
  }
  const last = s.charCodeAt(n - 1);
  if (last >= 0xd800 && last <= 0xdbff) {
    w.hs = last;
    if (n === 1) return;
    s = s.slice(0, n - 1);
    n--;
  }
  if (w.p + n * 3 > w.b.length) {
    const bl = _byteLen(s);
    if (w.p + bl > w.b.length) _bwGrow(w, bl);
  }
  if (_B) {
    w.p += w.b.utf8Write(s, w.p);
  } else {
    w.p += _te.encodeInto(s, w.b.subarray(w.p)).written;
  }
}
function _bwBytes(w, src) {
  const n = src.byteLength;
  if (n === 0) return;
  if (w.hs !== 0) _bwFlushHs(w);
  if (w.p + n > w.b.length) _bwGrow(w, n);
  if (_B) src.copy(w.b, w.p);
  else w.b.set(src, w.p);
  w.p += n;
}
function _bwOut(w) {
  if (w.hs !== 0) _bwFlushHs(w);
  const p = w.p;
  if (p === 0) return _EMPTY_U8;
  if (w.b.length > 16384 && p * 3 < w.b.length && (w.b.length - p) > 16384) {
    const out = _B ? _B.allocUnsafe(p) : new Uint8Array(p);
    if (_B) w.b.copy(out, 0, 0, p);
    else out.set(w.b.subarray(0, p));
    return out;
  }
  return w.b.subarray(0, p);
}
function _bwAdjustHint(hint, p, minHint, maxHint) {
  const target = p <= minHint ? minHint : (p <= maxHint ? ((p + 8191) & ~4095) : maxHint);
  if (target > hint) return target;
  if (target < hint) {
    const next = (hint + target) >> 1;
    return next <= minHint ? minHint : ((next + 4095) & ~4095);
  }
  return hint;
}
function _bwFinish(w) {
  const out = _bwOut(w);
  _bwHint = _bwAdjustHint(_bwHint, out.byteLength, 16384, 2097152);
  return out;
}
function _bwTake(w) {
  const out = _bwOut(w);
  _bwStreamHint = _bwAdjustHint(_bwStreamHint, out.byteLength, 16384, 524288);
  return out;
}
function _setOwn(dst, k, v) {
  if (k === "__proto__") Object.defineProperty(dst, k, { value: v, writable: true, enumerable: true, configurable: true });
  else dst[k] = v;
}
function _cmpKey(a, b) {
  const na = a.length, nb = b.length, lim = na < nb ? na : nb;
  for (let i = 0; i < lim; i++) {
    let ca = a.charCodeAt(i), cb = b.charCodeAt(i);
    if (ca !== cb) {
      if (ca >= 0xd800 && ca <= 0xdbff && i + 1 < na) {
        const lo = a.charCodeAt(i + 1);
        if (lo >= 0xdc00 && lo <= 0xdfff) ca = 0x10000 + ((ca - 0xd800) << 10) + (lo - 0xdc00);
      }
      if (cb >= 0xd800 && cb <= 0xdbff && i + 1 < nb) {
        const lo = b.charCodeAt(i + 1);
        if (lo >= 0xdc00 && lo <= 0xdfff) cb = 0x10000 + ((cb - 0xd800) << 10) + (lo - 0xdc00);
      }
      return ca < cb ? -1 : 1;
    }
  }
  return na - nb;
}
function _sortKeys(ks) {
  const n = ks.length;
  if (n < 2) return ks;
  for (let i = 1; i < n; i++) {
    if (_cmpKey(ks[i - 1], ks[i]) > 0) {
      ks.sort(_cmpKey);
      break;
    }
  }
  return ks;
}
function _hasLongDigits(s) {
  let run = 0;
  for (let i = 0, n = s.length; i < n; i++) {
    const c = s.charCodeAt(i);
    if (c >= 48 && c <= 57) { if (++run >= 16) return true; }
    else run = 0;
  }
  return false;
}
function _exactInt(src, v) {
  if (Number.isSafeInteger(v) || src.length < 16 || src.length > 20) return v;
  let i = src.charCodeAt(0) === 45 ? 1 : 0;
  for (; i < src.length; i++) {
    const c = src.charCodeAt(i);
    if (c < 48 || c > 57) return v;
  }
  const b = BigInt(src);
  return (b >= _I64_MIN && b <= _U64_MAX) ? b : v;
}
function _intRev(_k, v, c) {
  return typeof v === "number" && c && typeof c.source === "string" ? _exactInt(c.source, v) : v;
}
function _parseJsonFallback(s) {
  let i = 0;
  const n = s.length;
  function ws() {
    while (i < n) {
      const c = s.charCodeAt(i);
      if (c === 32 || c === 9 || c === 10 || c === 13) i++;
      else break;
    }
  }
  function str() {
    const start = i++;
    let esc = false;
    while (i < n) {
      const c = s.charCodeAt(i++);
      if (c === 92) { esc = true; i++; }
      else if (c === 34) return esc ? JSON.parse(s.slice(start, i)) : s.slice(start + 1, i - 1);
    }
    return "";
  }
  let root;
  const stack = [];
  function attach(v) {
    if (stack.length === 0) { root = v; return; }
    const top = stack[stack.length - 1];
    if (top.a) top.c.push(v);
    else _setOwn(top.c, top.k, v);
  }
  for (;;) {
    ws();
    const ch = s.charCodeAt(i);
    if (ch === 123) {
      const o = {}; attach(o); i++; ws();
      if (s.charCodeAt(i) === 125) { i++; }
      else { const k = str(); ws(); i++; stack.push({ a: false, c: o, k }); continue; }
    } else if (ch === 91) {
      const a = []; attach(a); i++; ws();
      if (s.charCodeAt(i) === 93) { i++; }
      else { stack.push({ a: true, c: a, k: null }); continue; }
    } else if (ch === 34) { attach(str()); }
    else if (ch === 116) { attach(true); i += 4; }
    else if (ch === 102) { attach(false); i += 5; }
    else if (ch === 110) { attach(null); i += 4; }
    else {
      const start = i;
      while (i < n) {
        const c = s.charCodeAt(i);
        if ((c >= 48 && c <= 57) || c === 45 || c === 43 || c === 46 || c === 101 || c === 69) i++;
        else break;
      }
      const tok = s.slice(start, i);
      attach(_exactInt(tok, Number(tok)));
    }
    while (stack.length > 0) {
      ws();
      const sep = s.charCodeAt(i);
      const top = stack[stack.length - 1];
      if (sep === 44) {
        i++;
        if (!top.a) { ws(); top.k = str(); ws(); i++; }
        break;
      }
      i++;
      stack.pop();
    }
    if (stack.length === 0) return root;
  }
}
function _parseJsonStr(text) {
  if (!_hasLongDigits(text)) return JSON.parse(text);
  if (_HAS_JSON_SRC) return JSON.parse(text, _intRev);
  JSON.parse(text);
  return _parseJsonFallback(text);
}
const _toStr = Object.prototype.toString;
function _unboxObj(v) {
  const tag = _toStr.call(v);
  if (tag === "[object Number]") { const n = Number(v); return Number.isFinite(n) ? n : null; }
  if (tag === "[object String]") return String(v);
  if (tag === "[object Boolean]") return Boolean.prototype.valueOf.call(v);
  if (tag === "[object BigInt]") return BigInt.prototype.valueOf.call(v);
  return v;
}
function _parseState(v) {
  if (typeof v === "object" && v !== null) {
    if (v instanceof Uint8Array) {
      if (_td === null) _td = new TextDecoder("utf-8", { fatal: true });
      return _parseJsonStr(_td.decode(v));
    }
    if (typeof v.toJSON === "function") v = v.toJSON("");
    if (v !== null && typeof v === "object" && !Array.isArray(v)) {
      const p = Object.getPrototypeOf(v);
      if (p !== Object.prototype && p !== null) v = _unboxObj(v);
    }
    return typeof v === "number" && !Number.isFinite(v) ? null : v;
  }
  if (typeof v === "string") return _parseJsonStr(v);
  if (typeof v === "function") {
    if (typeof v.toJSON === "function") {
      v = v.toJSON("");
      if (v !== null && typeof v === "object" && !Array.isArray(v)) {
        const p = Object.getPrototypeOf(v);
        if (p !== Object.prototype && p !== null) v = _unboxObj(v);
      }
      return typeof v === "number" && !Number.isFinite(v) ? null : v;
    }
    return undefined;
  }
  return typeof v === "number" && !Number.isFinite(v) ? null : v;
}
function _unwrapJson(v, key) {
  return v !== null && typeof v === "object" && typeof v.toJSON === "function" ? v.toJSON(key) : v;
}
let _jsonHadBigInt = false;
function _jsonBigInt(root) {
  _jsonHadBigInt = true;
  root = _unwrapJson(root, "");
  if (root === null) return "null";
  const rt = typeof root;
  if (rt === "string") return JSON.stringify(root);
  if (rt === "number") return Number.isFinite(root) ? "" + root : "null";
  if (rt === "boolean" || rt === "bigint") return "" + root;
  if (rt !== "object") return undefined;
  let out = "";
  const stack = [];
  const hasCycle = (obj) => {
    for (let i = 0; i < stack.length; i++) if (stack[i].c === obj) return true;
    return false;
  };
  const pushVal = (v, inArr) => {
    if (v === null) { out += "null"; return; }
    const t = typeof v;
    if (t === "string") { out += JSON.stringify(v); return; }
    if (t === "number") { out += Number.isFinite(v) ? "" + v : "null"; return; }
    if (t === "boolean" || t === "bigint") { out += "" + v; return; }
    if (t !== "object") { if (inArr) out += "null"; return; }
    if (hasCycle(v)) throw new TypeError("Converting circular structure to JSON");
    if (Array.isArray(v)) {
      out += "[";
      stack.push({ a: true, c: v, i: 0, first: true });
    } else {
      out += "{";
      stack.push({ a: false, c: v, ks: Object.keys(v), i: 0, first: true });
    }
  };
  pushVal(root, false);
  while (stack.length > 0) {
    const top = stack[stack.length - 1];
    if (top.a) {
      if (top.i >= top.c.length) { out += "]"; stack.pop(); continue; }
      if (top.i > 0) out += ",";
      const idx = top.i++;
      pushVal(_unwrapJson(top.c[idx], "" + idx), true);
    } else {
      if (top.i >= top.ks.length) { out += "}"; stack.pop(); continue; }
      const k = top.ks[top.i++];
      const v = _unwrapJson(top.c[k], k);
      const t = typeof v;
      if (v === undefined || t === "function" || t === "symbol") continue;
      if (!top.first) out += ",";
      top.first = false;
      out += JSON.stringify(k) + ":";
      pushVal(v, false);
    }
  }
  return out;
}
function _json(v) {
  _jsonHadBigInt = false;
  if (v !== null && typeof v === "object") {
    try { return JSON.stringify(v); } catch { return _jsonBigInt(v); }
  }
  if (typeof v === "string") return JSON.stringify(v);
  if (typeof v === "number") return Number.isFinite(v) ? "" + v : "null";
  if (typeof v === "boolean") return v ? "true" : "false";
  if (typeof v === "bigint") { _jsonHadBigInt = true; return "" + v; }
  return v === null ? "null" : undefined;
}
function _isObj(v) { return v !== null && typeof v === "object" && !Array.isArray(v); }
function _e(s) {
  const n = s.length;
  let i = 0;
  for (; i < n; i++) {
    const d = (s.charCodeAt(i) - 34) >>> 0;
    if (d < 29 && ((0x14002031 >>> d) & 1)) break;
  }
  if (i === n) return s;
  let out = i > 0 ? s.slice(0, i) : "";
  let last = i;
  for (; i < n; i++) {
    const c = s.charCodeAt(i);
    let rep;
    if (c === 38) rep = "&amp;";
    else if (c === 60) rep = "&lt;";
    else if (c === 62) rep = "&gt;";
    else if (c === 34) rep = "&quot;";
    else if (c === 39) rep = "&#x27;";
    else if (c === 47) rep = "&#x2F;";
    else continue;
    if (i > last) out += s.slice(last, i);
    out += rep;
    last = i + 1;
  }
  return last < n ? out + s.slice(last) : out;
}
"#,
    );

    if analyzed.flags.has_value_attr {
        out.push_str(
            r#"function _ev(s) {
  if (s.indexOf("\r") === -1) return _e(s);
  const n = s.length;
  let out = "", last = 0;
  for (let i = 0; i < n; i++) {
    const c = s.charCodeAt(i);
    let rep;
    if (c === 13) rep = "&#13;";
    else if (c === 38) rep = "&amp;";
    else if (c === 60) rep = "&lt;";
    else if (c === 62) rep = "&gt;";
    else if (c === 34) rep = "&quot;";
    else if (c === 39) rep = "&#x27;";
    else if (c === 47) rep = "&#x2F;";
    else continue;
    if (i > last) out += s.slice(last, i);
    out += rep;
    last = i + 1;
  }
  return last < n ? out + s.slice(last) : out;
}
function _dav(v) {
  if (v === undefined || v === null) return "";
  const t = typeof v;
  if (t === "string") return ' value="' + _ev(v) + '"';
  if (t === "number" || t === "boolean" || t === "bigint") return ' value="' + v + '"';
  return ' value="' + _e(_json(v)) + '"';
}
"#,
        );
    }

    if analyzed.flags.has_string_length {
        out.push_str(
            r#"function _slen(s) {
  const n = s.length;
  let b = n;
  for (let i = 0; i < n; i++) {
    const c = s.charCodeAt(i);
    if (c >= 0x80) {
      if (c < 0x800) b += 1;
      else if (c >= 0xd800 && c <= 0xdbff && i + 1 < n) {
        const c2 = s.charCodeAt(i + 1);
        if (c2 >= 0xdc00 && c2 <= 0xdfff) { b += 2; i++; } else b += 2;
      } else b += 2;
    }
  }
  return b;
}
"#,
        );
    }

    let slen_expr = if analyzed.flags.has_string_length {
        "_slen(cur)"
    } else {
        "cur.length"
    };

    out.push_str(
        r#"function _et(v) {
  if (typeof v === "string") return _e(v);
  if (v === undefined) return "";
  const t = typeof v;
  if (t === "number" || t === "boolean" || t === "bigint") return "" + v;
  if (v === null) return "null";
  return _e(_json(v));
}
function _rt(v) {
  if (typeof v === "string") return v;
  if (v === undefined) return "";
  const t = typeof v;
  if (t === "number" || t === "boolean" || t === "bigint") return "" + v;
  if (v === null) return "null";
  return _json(v);
}
function _a(pre, v) {
  if (typeof v === "string") return pre + _e(v) + '"';
  if (v === undefined || v === null) return "";
  const t = typeof v;
  if (t === "number" || t === "boolean" || t === "bigint") return pre + v + '"';
  return pre + _e(_json(v)) + '"';
}
function _tr(v) {
  if (!v) return false;
  if (typeof v !== "object") return true;
  return Array.isArray(v) ? v.length > 0 : Object.keys(v).length > 0;
}
function _sj(s) { return s.indexOf("</") === -1 ? s : s.replaceAll("</", "<\\/"); }
function _jstr(v) { return _sj(_json(v)); }
"#,
    );

    out.push_str("function _g1(cur, k) {\n");
    out.push_str("  if (cur === null || cur === undefined) return undefined;\n");
    out.push_str("  const t = typeof cur;\n");
    out.push_str("  if (t === \"object\") {\n");
    out.push_str("    if (Array.isArray(cur)) return k === \"length\" ? cur.length : undefined;\n");
    out.push_str("    return _h(cur, k) ? cur[k] : undefined;\n");
    out.push_str("  }\n");
    out.push_str("  if (t === \"string\" && k === \"length\") return ");
    out.push_str(slen_expr);
    out.push_str(";\n  return undefined;\n}\n");

    out.push_str(
        r#"function _g2(root, k1, k2) {
  if (root === null || typeof root !== "object" || Array.isArray(root) || !_h(root, k1)) return undefined;
  const c = root[k1];
  if (c === null || typeof c !== "object" || Array.isArray(c) || !_h(c, k2)) return undefined;
  return c[k2];
}
function _g3(root, k1, k2, k3) {
  if (root === null || typeof root !== "object" || Array.isArray(root) || !_h(root, k1)) return undefined;
  const c1 = root[k1];
  if (c1 === null || typeof c1 !== "object" || Array.isArray(c1) || !_h(c1, k2)) return undefined;
  const c2 = c1[k2];
  if (c2 === null || typeof c2 !== "object" || Array.isArray(c2) || !_h(c2, k3)) return undefined;
  return c2[k3];
}
"#,
    );

    out.push_str("function _gp(cur, keys) {\n");
    out.push_str("  for (let i = 0; i < keys.length; i++) {\n");
    out.push_str("    if (cur === null || cur === undefined) return undefined;\n");
    out.push_str("    const k = keys[i], t = typeof cur;\n");
    out.push_str("    if (t === \"object\") {\n");
    out.push_str(
        "      if (Array.isArray(cur)) return k === \"length\" ? cur.length : undefined;\n",
    );
    out.push_str("      if (!_h(cur, k)) return undefined;\n");
    out.push_str("      cur = cur[k];\n");
    out.push_str("    } else if (t === \"string\" && k === \"length\") {\n");
    out.push_str("      return ");
    out.push_str(slen_expr);
    out.push_str(";\n    } else return undefined;\n  }\n  return cur;\n}\n");

    out.push_str(
        r#"function _gp2(root, k1, rest) {
  const v = _g1(root, k1);
  if (v === undefined) return undefined;
  return rest === null ? v : _gp(v, rest);
}
function _gl1(val, k, s, first) {
  if (val !== null && typeof val === "object" && !Array.isArray(val) && _h(val, k)) {
    const r = val[k];
    if (r !== undefined) return r;
  }
  return _g2(s, first, k);
}
function _gl(val, rest, s, first) {
  const v = _gp(val, rest);
  return v !== undefined ? v : _gp2(s, first, rest);
}
function _rl1(loc, s, k) {
  if (loc !== null && _h(loc, k)) {
    const v = loc[k];
    return v === _ABS ? undefined : v;
  }
  return _g1(s, k);
}
function _rl2(loc, s, k1, k2) {
  if (loc !== null && _h(loc, k1)) {
    const v = loc[k1];
    if (v === _ABS) return undefined;
    if (v !== null && typeof v === "object" && !Array.isArray(v) && _h(v, k2)) {
      const r = v[k2];
      if (r !== undefined) return r;
    }
  }
  return _g2(s, k1, k2);
}
function _rl3(loc, s, k1, k2, k3) {
  if (loc !== null && _h(loc, k1)) {
    const v = loc[k1];
    if (v === _ABS) return undefined;
    const r = _g2(v, k2, k3);
    if (r !== undefined) return r;
  }
  return _g3(s, k1, k2, k3);
}
function _rlp(loc, s, k, rest) {
  if (loc !== null && _h(loc, k)) {
    const v = loc[k];
    if (v === _ABS) return undefined;
    const r = _gp(v, rest);
    if (r !== undefined) return r;
    return _gp2(s, k, rest);
  }
  return _gp2(s, k, rest);
}
function _res(loc, lp, s, first, rest) {
  for (let cur = lp; cur !== null; cur = cur.p) {
    if (cur.n === first) {
      if (rest === null) return cur.v;
      const r = _gp(cur.v, rest);
      return r !== undefined ? r : _gp2(s, first, rest);
    }
  }
  if (loc !== null && _h(loc, first)) {
    const v = loc[first];
    if (v === _ABS) return undefined;
    if (rest === null) return v;
    const r = _gp(v, rest);
    return r !== undefined ? r : _gp2(s, first, rest);
  }
  return _gp2(s, first, rest);
}
function _arr(v, name) {
  if (v === undefined) return null;
  if (!Array.isArray(v)) throw new Error("Type error: Collection '" + name + "' is not an array");
  return v;
}
"#,
    );
}

fn emit_predicate_helpers(out: &mut String) {
    out.push_str(
        r#"let _ct = 0;
function _cnot(v) { return v === -1 ? -1 : (v === 1 ? 0 : 1); }
function _eq(a, b) {
  if (a === b) return true;
  const ta = typeof a, tb = typeof b;
  if ((ta === "bigint" && tb === "number") || (ta === "number" && tb === "bigint")) {
    const n = ta === "number" ? a : b, bi = ta === "bigint" ? a : b;
    return Number.isInteger(n) && BigInt(n) === bi;
  }
  if (a === null || b === null || ta !== "object" || tb !== "object") return false;
  const st = [a, b];
  while (st.length > 0) {
    const y = st.pop(), x = st.pop();
    if (x === y) continue;
    const tx = typeof x, ty = typeof y;
    if ((tx === "bigint" && ty === "number") || (tx === "number" && ty === "bigint")) {
      const n = tx === "number" ? x : y, bi = tx === "bigint" ? x : y;
      if (Number.isInteger(n) && BigInt(n) === bi) continue;
      return false;
    }
    if (x === null || y === null || tx !== "object" || ty !== "object") return false;
    const xa = Array.isArray(x), ya = Array.isArray(y);
    if (xa !== ya) return false;
    if (xa) {
      if (x.length !== y.length) return false;
      for (let i = 0; i < x.length; i++) { st.push(x[i], y[i]); }
    } else {
      const xk = Object.keys(x), yk = Object.keys(y);
      if (xk.length !== yk.length) return false;
      for (let i = 0; i < xk.length; i++) {
        const k = xk[i];
        if (!_h(y, k)) return false;
        st.push(x[k], y[k]);
      }
    }
  }
  return true;
}
function _parseF64(s) {
  const n = s.length;
  if (n === 0) throw new Error("Evaluation error: Cannot convert string to number: " + s);
  let i = 0, neg = false;
  const c0 = s.charCodeAt(0);
  if (c0 === 43) i = 1;
  else if (c0 === 45) { neg = true; i = 1; }
  if (i >= n) throw new Error("Evaluation error: Cannot convert string to number: " + s);
  const c1 = s.charCodeAt(i);
  if ((c1 >= 65 && c1 <= 90) || (c1 >= 97 && c1 <= 122)) {
    const low = s.slice(i).toLowerCase();
    if (low === "inf" || low === "infinity") return neg ? -Infinity : Infinity;
    if (low === "nan") return NaN;
    throw new Error("Evaluation error: Cannot convert string to number: " + s);
  }
  let digits = 0;
  while (i < n && s.charCodeAt(i) >= 48 && s.charCodeAt(i) <= 57) { digits++; i++; }
  if (i < n && s.charCodeAt(i) === 46) {
    i++;
    while (i < n && s.charCodeAt(i) >= 48 && s.charCodeAt(i) <= 57) { digits++; i++; }
  }
  if (digits === 0) throw new Error("Evaluation error: Cannot convert string to number: " + s);
  if (i < n && (s.charCodeAt(i) === 101 || s.charCodeAt(i) === 69)) {
    i++;
    if (i < n && (s.charCodeAt(i) === 43 || s.charCodeAt(i) === 45)) i++;
    let ed = 0;
    while (i < n && s.charCodeAt(i) >= 48 && s.charCodeAt(i) <= 57) { ed++; i++; }
    if (ed === 0) throw new Error("Evaluation error: Cannot convert string to number: " + s);
  }
  if (i !== n) throw new Error("Evaluation error: Cannot convert string to number: " + s);
  return Number(s);
}
function _num(v) {
  const t = typeof v;
  if (t === "number") return v;
  if (t === "bigint") return Number(v);
  if (t === "boolean") return v ? 1 : 0;
  if (t === "string") return _parseF64(v);
  throw new Error("Evaluation error: Cannot convert to number");
}
function _cmp(l, op, r) {
  if (l === undefined || r === undefined) return false;
  if (op === 0) return _eq(l, r);
  if (op === 1) return !_eq(l, r);
  const ln = _num(l), rn = _num(r);
  if (op === 2) return ln > rn;
  if (op === 3) return ln < rn;
  if (op === 4) return ln >= rn;
  return ln <= rn;
}
function _cmp3(l, op, r) {
  if (l === undefined || r === undefined) return -1;
  return _cmp(l, op, r) ? 1 : 0;
}
"#,
    );
}

fn emit_inventory_and_base_helpers(out: &mut String) {
    out.push_str(
        r#"const _HEX = "0123456789abcdef";
function _setBit(arr, idx) {
  const b = idx >> 3;
  while (arr.length <= b) arr.push(0);
  arr[b] |= 1 << (idx & 7);
}
function _hasBit(arr, idx) {
  const b = idx >> 3;
  return b < arr.length && (arr[b] & (1 << (idx & 7))) !== 0;
}
function _encInv(arr) {
  let s = "";
  for (let i = 0; i < arr.length; i++) {
    const b = arr[i];
    s += _HEX[b >> 4] + _HEX[b & 15];
  }
  return s;
}
function _hexVal(c) {
  if (c >= 48 && c <= 57) return c - 48;
  if (c >= 97 && c <= 102) return c - 87;
  if (c >= 65 && c <= 70) return c - 55;
  return -1;
}
function _parseInv(hex) {
  if (!hex) return [];
  if ((hex.length & 1) !== 0) throw new Error("Protocol validation error: inventory hex has odd length: " + hex.length);
  const out = new Array(hex.length >> 1);
  for (let i = 0, j = 0; i < hex.length; i += 2, j++) {
    const hi = _hexVal(hex.charCodeAt(i)), lo = _hexVal(hex.charCodeAt(i + 1));
    if (hi < 0 || lo < 0) throw new Error("Protocol validation error: invalid hex digit in inventory");
    out[j] = (hi << 4) | lo;
  }
  return out;
}
function _resolveClientInv(raw) {
  if (!raw) return [];
  const c = raw.lastIndexOf(":");
  if (c >= 0) {
    if (!_BUILD_ID || raw.slice(0, c) !== _BUILD_ID) return [];
    const hex = raw.slice(c + 1);
    if (!hex || (hex.length & 1) !== 0) return [];
    const out = new Array(hex.length >> 1);
    for (let i = 0, j = 0; i < hex.length; i += 2, j++) {
      const hi = _hexVal(hex.charCodeAt(i)), lo = _hexVal(hex.charCodeAt(i + 1));
      if (hi < 0 || lo < 0) return [];
      out[j] = (hi << 4) | lo;
    }
    return out;
  }
  return _parseInv(raw);
}
function _mergeInvBytes(target, extra) {
  for (let i = 0; i < extra.length; i++) {
    const b = extra[i];
    if (!b) continue;
    while (target.length <= i) target.push(0);
    target[i] |= b;
  }
}
function _isBaseRel(href) {
  if (href.startsWith("/")) return false;
  for (let i = 0; i < href.length; i++) {
    const c = href.charCodeAt(i);
    if (c === 47) return true;
    if (c === 58) return false;
  }
  return true;
}
function _isWsOrCtrl(c) {
  return c <= 32 || (c >= 127 && c <= 160) || c === 0x1680 || (c >= 0x2000 && c <= 0x200a)
    || c === 0x2028 || c === 0x2029 || c === 0x202f || c === 0x205f || c === 0x3000 || c === 0xfeff;
}
function _valBase(base) {
  if (base.length === 0) throw new Error("invalid state JSON: `$webui.assetBase`: invalid asset base \"\": it is empty");
  for (let i = 0; i < base.length; i++) {
    const c = base.charCodeAt(i);
    if (_isWsOrCtrl(c) || c === 34 || c === 39 || c === 60 || c === 62 || c === 92) {
      throw new Error("invalid state JSON: `$webui.assetBase`: unsafe character");
    }
    if (c === 63 || c === 35) throw new Error("invalid state JSON: `$webui.assetBase`: query or fragment not allowed");
  }
  let colon = -1, slash = -1;
  for (let i = 0; i < base.length; i++) {
    const c = base.charCodeAt(i);
    if (c === 58) { colon = i; break; }
    if (c === 47) { slash = i; break; }
  }
  if (colon !== -1) {
    const sch = base.slice(0, colon).toLowerCase();
    const rest = base.slice(colon + 1);
    if ((sch !== "http" && sch !== "https") || !rest.startsWith("//") || rest.length <= 2 || rest[2] === "/") {
      throw new Error("invalid state JSON: `$webui.assetBase`: unsupported URL");
    }
  } else if (base.startsWith("//")) {
    throw new Error("invalid state JSON: `$webui.assetBase`: unsupported URL");
  }
  if (!base.endsWith("/")) throw new Error("invalid state JSON: `$webui.assetBase`: must end with '/'");
}
function _resolveInject(s) {
  if (!_isObj(s) || !_h(s, "$webui")) return { he: null, bs: null, be: null, ab: null };
  const w = s["$webui"];
  if (!_isObj(w)) return { he: null, bs: null, be: null, ab: null };
  let ab = null;
  if (_h(w, "assetBase") && w.assetBase !== null && w.assetBase !== undefined) {
    if (typeof w.assetBase !== "string") throw new Error("invalid state JSON: `$webui.assetBase` must be a string");
    _valBase(w.assetBase);
    ab = w.assetBase;
  }
  return {
    he: _h(w, "headEnd") && typeof w.headEnd === "string" && w.headEnd.length > 0 ? w.headEnd : null,
    bs: _h(w, "bodyStart") && typeof w.bodyStart === "string" && w.bodyStart.length > 0 ? w.bodyStart : null,
    be: _h(w, "bodyEnd") && typeof w.bodyEnd === "string" && w.bodyEnd.length > 0 ? w.bodyEnd : null,
    ab,
  };
}
function _effBase(inj) { return inj.ab !== null ? inj.ab : (_DEF_BASE || null); }
function _assetHref(base, href) {
  return base !== null && _isBaseRel(href) ? _e(base) + _e(href) : _e(href);
}
"#,
    );
}

fn emit_style_helpers(out: &mut String, analyzed: &AnalyzedProtocol<'_>) {
    out.push_str(
        r#"function _emitCssModule(ctx, tag) {
  if (!(_CSS_MASK & 4)) return "";
  const c = _COMP[tag];
  if (!c || !c.muri) return "";
  const idx = _CIDX[tag];
  if (ctx.str && idx !== undefined && _hasBit(ctx.str.sentTmpl, idx)) return "";
  if (idx !== undefined && _hasBit(ctx.rc, idx)) return "";
  let t = '<script type="importmap"';
  if (ctx.nonce !== null) t += ' nonce="' + ctx.nonce + '"';
  t += ' data-webui-resource="' + _e(tag) + '">{"imports":{' + JSON.stringify(tag) + ":" + JSON.stringify(c.muri) + "}}</script>";
  return t;
}
function _emitBatchImportmap(modules, nonce) {
  if (modules.length === 0) return "";
  const sorted = modules.slice().sort((a, b) => _cmpKey(a[0], b[0]));
  let body = '{"imports":{';
  for (let i = 0; i < sorted.length; i++) {
    if (i > 0) body += ",";
    body += JSON.stringify(sorted[i][0]) + ":" + JSON.stringify(sorted[i][1]);
  }
  body += "}}";
  let t = '<script type="importmap"';
  if (nonce !== null) t += ' nonce="' + nonce + '"';
  return t + ">" + body + "</script>";
}
function _closureUnits(closure) {
  const out = [];
  if (_CHUNKS.length === 0) {
    for (let i = 0; i < closure.t.length; i++) {
      const tag = closure.t[i];
      const c = _COMP[tag];
      const st = c && c.cs !== undefined ? c.cs : _CSS_STRAT;
      const res = st === 0 ? (c ? c.href : "") : (c ? c.css : "");
      out.push({ name: tag, st, res, rawCss: c ? c.rcss : "", chunk: -1, esc: c ? c.cesc : false, inelig: c ? c.inelig : false });
    }
    return out;
  }
  if (closure.c.length > 0) {
    for (let i = 0; i < closure.c.length; i++) {
      const ci = closure.c[i], ch = _CHUNKS[ci];
      const st = ch.cs !== undefined ? ch.cs : _CSS_STRAT;
      out.push({ name: ch.n, st, res: st === 0 ? ch.href : ch.css, rawCss: ch.rcss, chunk: ci, esc: ch.cesc, inelig: ch.inelig });
    }
    return out;
  }
  for (let i = 0; i < closure.t.length; i++) {
    const tag = closure.t[i], ci = _CHUNK_IDX[tag];
    if (ci !== undefined) {
      const ch = _CHUNKS[ci];
      const st = ch.cs !== undefined ? ch.cs : _CSS_STRAT;
      out.push({ name: ch.n, st, res: st === 0 ? ch.href : ch.css, rawCss: ch.rcss, chunk: ci, esc: ch.cesc, inelig: ch.inelig });
    } else {
      const c = _COMP[tag];
      const st = c && c.cs !== undefined ? c.cs : _CSS_STRAT;
      out.push({ name: tag, st, res: st === 0 ? (c ? c.href : "") : (c ? c.css : ""), rawCss: c ? c.rcss : "", chunk: -1, esc: c ? c.cesc : false, inelig: c ? c.inelig : false });
    }
  }
  return out;
}
function _emitStyleClosure(ctx, root, install) {
  if (!_HAS_CLOSURES) return "";
  const closure = _CLOSURES[root];
  if (!closure) return "";
  const isDoc = ctx.ssr.length === 0;
  let shadowStatic = null;
  if (install !== 0 && !isDoc) {
    const sr = ctx.ssr[ctx.ssr.length - 1];
    shadowStatic = _CLOSURES[sr.tag];
  }
  const units = _closureUnits(closure);
  const emitted = new Set();
  const ab = ctx.ab;
  let res = "";
  for (let i = 0; i < units.length; i++) {
    const u = units[i];
    if (emitted.has(u.name)) continue;
    emitted.add(u.name);
    if (isDoc) {
      if (ctx.dsr.has(u.name)) continue;
      ctx.dsr.add(u.name);
    }
    if (shadowStatic !== null) {
      const sr = ctx.ssr[ctx.ssr.length - 1];
      if (u.chunk >= 0) {
        if (shadowStatic.c.includes(u.chunk)) continue;
        if (sr.routed.includes(u.chunk)) continue;
        sr.routed.push(u.chunk);
      } else {
        if (shadowStatic.t.includes(u.name)) continue;
        const ci = _CIDX[u.name];
        if (sr.routed.includes(ci)) continue;
        sr.routed.push(ci);
      }
    }
    if (u.st === 0) {
      let s = '<link rel="stylesheet" href="' + _assetHref(ab, u.res) + '" data-webui-resource="' + _e(u.name) + '" data-webui-strategy="link"';
      if (install === 2) s += " data-webui-lazy-style";
      res += s + ">";
    } else {
      let s = "<style";
      if (ctx.nonce !== null) s += ' nonce="' + _e(ctx.nonce) + '"';
      s += ' data-webui-resource="' + _e(u.name) + '" data-webui-strategy="' + (u.st === 2 ? "module" : "style");
      if (install === 2) s += '" data-webui-lazy-style="';
      let emitWs = false;
      if (u.st === 1 && !u.esc) {
        if (ctx.str !== null) {
          if (install === 0 && !isDoc) {
            emitWs = _strRecordStyleSource(ctx.str, u.name, u.inelig);
          }
        } else if (install !== 2 && _HYDRATION && ((isDoc && install === 0) || ctx.bss)) {
          if (!u.inelig) {
            const si = _SIDX[u.name];
            if (si !== undefined) _setBit(ctx.bis, si);
          }
        }
      }
      s += emitWs ? '" data-ws-style>' : '">';
      s += u.res + "</style>";
      res += s;
    }
  }
  return res;
}
function _emitStylePreloads(ctx, root, preloaded) {
  if (!(_CSS_MASK & 1)) return "";
  const closure = _CLOSURES[root];
  if (!closure) return "";
  const units = _closureUnits(closure);
  let res = "";
  for (let i = 0; i < units.length; i++) {
    const u = units[i];
    if (u.st !== 0 || !u.res || ctx.dsr.has(u.name)) continue;
    const si = _SIDX[u.name];
    if (si === undefined || preloaded.has(si)) continue;
    preloaded.add(si);
    res += '<link rel="preload" as="style" href="' + _assetHref(ctx.ab, u.res) + '">';
  }
  return res;
}
function _emitComponentAssetStyles(ctx) {
  if (ctx.casEmitted) return "";
  ctx.casEmitted = true;
  let res = "";
  if (_LIGHT_ASSET_HREFS.length > 0) {
    if (ctx.ab !== null) {
      for (let i = 0; i < _LIGHT_ASSET_HREFS.length; i++) {
        res += '<link rel="stylesheet" href="' + _assetHref(ctx.ab, _LIGHT_ASSET_HREFS[i]) + '">';
      }
    } else {
      res += _LIGHT_ASSET_LINKS;
    }
  }
  if (_SHADOW_ASSET_MANIFEST.length > 0) {
    let t = '<script type="application/json" id="webui-component-assets"';
    if (ctx.nonce !== null) t += ' nonce="' + _e(ctx.nonce) + '"';
    res += t + ">" + _SHADOW_ASSET_MANIFEST + "</script>";
  }
  return res;
}
"#,
    );

    if analyzed.flags.has_component_assets || !analyzed.flags.has_style_closures {
        // Already handled unconditionally above via constants.
    }
}

fn emit_route_helpers(out: &mut String) {
    out.push_str(
        r#"function _splitPath(p) {
  const out = [];
  let start = 0;
  for (let i = 0; i <= p.length; i++) {
    if (i === p.length || p.charCodeAt(i) === 47) {
      if (i > start) out.push(p.slice(start, i));
      start = i + 1;
    }
  }
  return out;
}
function _isRelRoute(p) { return p.length > 0 && p.charCodeAt(0) !== 47; }
function _parseRoutePat(tpl) {
  const s = tpl.startsWith("./") ? tpl.slice(2) : tpl;
  const parts = _splitPath(s);
  const segs = [];
  for (let i = 0; i < parts.length; i++) {
    const p = parts[i];
    if (p.charCodeAt(0) === 42) segs.push({ k: 3, v: p.length > 1 ? p.slice(1) : "rest" });
    else if (p.charCodeAt(0) === 58) {
      if (p.endsWith("?")) segs.push({ k: 2, v: p.slice(1, -1) });
      else segs.push({ k: 1, v: p.slice(1) });
    } else segs.push({ k: 0, v: p });
  }
  return segs;
}
const _PAT_CACHE = Object.create(null);
function _getPat(tpl) {
  let p = _PAT_CACHE[tpl];
  if (p === undefined) { p = _parseRoutePat(tpl); _PAT_CACHE[tpl] = p; }
  return p;
}
function _pctDecode(seg) {
  if (seg.indexOf("%") === -1) return seg;
  const bytes = [];
  for (let i = 0; i < seg.length; ) {
    if (seg.charCodeAt(i) === 37) {
      if (i + 2 >= seg.length) return null;
      const hi = _hexVal(seg.charCodeAt(i + 1)), lo = _hexVal(seg.charCodeAt(i + 2));
      if (hi < 0 || lo < 0) return null;
      bytes.push((hi << 4) | lo);
      i += 3;
    } else {
      const start = i;
      let ascii = true;
      while (i < seg.length && seg.charCodeAt(i) !== 37) {
        if (seg.charCodeAt(i) >= 128) ascii = false;
        i++;
      }
      if (ascii) {
        for (let j = start; j < i; j++) bytes.push(seg.charCodeAt(j));
      } else {
        const sub = _enc(seg.slice(start, i));
        for (let j = 0; j < sub.length; j++) bytes.push(sub[j]);
      }
    }
  }
  try {
    if (_td === null) _td = new TextDecoder("utf-8", { fatal: true });
    return _td.decode(new Uint8Array(bytes));
  } catch { return null; }
}
function _valParam(seg) {
  const d = _pctDecode(seg);
  if (d === null || d === ".." || d.indexOf("\0") !== -1) return null;
  return d;
}
function _matchRoute(tpl, base, reqSegs, exact) {
  const pats = _getPat(tpl);
  const baseCount = (tpl.length === 0 || _isRelRoute(tpl)) ? _splitPath(base).length : 0;
  if (baseCount > reqSegs.length) return null;
  const rem = reqSegs.slice(baseCount);
  const params = Object.create(null);
  let spec = 0, ri = 0, pi = 0;
  while (pi < pats.length) {
    const seg = pats[pi];
    if (seg.k === 0) {
      if (ri >= rem.length || rem[ri] !== seg.v) return null;
      spec++; ri++;
    } else if (seg.k === 1) {
      if (ri >= rem.length) return null;
      const v = _valParam(rem[ri]);
      if (v === null) return null;
      params[seg.v] = v; ri++;
    } else if (seg.k === 2) {
      if (ri < rem.length) {
        const v = _valParam(rem[ri]);
        if (v === null) return null;
        params[seg.v] = v; ri++;
      }
    } else {
      const dec = [];
      for (let j = ri; j < rem.length; j++) {
        const v = _valParam(rem[j]);
        if (v === null) return null;
        dec.push(v);
      }
      params[seg.v] = dec.join("/");
      ri = rem.length;
    }
    pi++;
  }
  if (exact && ri < rem.length) return null;
  return { params, spec: spec + baseCount, consumed: ri + baseCount };
}
function _bestRoute(routes, reqPath, base) {
  const segs = _splitPath(reqPath);
  let best = null, bestIdx = -1;
  for (let i = 0; i < routes.length; i++) {
    const r = routes[i];
    const m = _matchRoute(r.p, base, segs, r.ex);
    if (m !== null && (best === null || m.spec > best.spec)) {
      best = m; bestIdx = i;
    }
  }
  return best === null ? null : { idx: bestIdx, r: routes[bestIdx], m: best };
}
function _computeBase(reqPath, consumed) {
  if (consumed === 0) return "/";
  const segs = _splitPath(reqPath);
  let out = "";
  const lim = Math.min(consumed, segs.length);
  for (let i = 0; i < lim; i++) out += "/" + segs[i];
  return out.length === 0 ? "/" : out;
}
function _routeNavAttrs(r) {
  let s = "";
  if (r.pe) s += ' pending="' + r.pe + '"';
  if (r.er) s += ' error="' + r.er + '"';
  if (r.ka) s += " keep-alive";
  return s;
}
function _hiddenRoutes(routes, start, end) {
  let s = "";
  for (let i = start; i < end; i++) {
    const r = routes[i];
    if (!r.f) continue;
    s += '<webui-route path="' + r.p + '" component="' + r.f + '"';
    if (r.ex) s += " exact";
    s += _routeNavAttrs(r) + ' style="display:none"></webui-route>';
  }
  return s;
}
function _resolveTagTpls(tpls, params) {
  const out = new Array(tpls.length);
  for (let i = 0; i < tpls.length; i++) {
    const t = tpls[i];
    if (t.indexOf("{") === -1) { out[i] = t; continue; }
    let res = "", pos = 0;
    while (pos < t.length) {
      const open = t.indexOf("{", pos);
      if (open === -1) { res += t.slice(pos); break; }
      res += t.slice(pos, open);
      const close = t.indexOf("}", open + 1);
      if (close === -1) { res += t.slice(open); break; }
      const name = t.slice(open + 1, close);
      res += _h(params, name) ? params[name] : "{" + name + "}";
      pos = close + 1;
    }
    out[i] = res;
  }
  return out;
}
function _chainEntryJson(e) {
  // Alphabetical keys matching serde_json::Map (BTreeMap) in @microsoft/webui.
  const o = {};
  if (e.aq) o.allowedQuery = e.aq;
  o.component = e.comp;
  if (e.er) o.errorComponent = e.er;
  if (e.ex) o.exact = true;
  if (e.inv && e.inv.length > 0) o.invalidates = e.inv;
  if (e.ka) o.keepAlive = true;
  const pkeys = _sortKeys(Object.keys(e.params));
  if (pkeys.length > 0) {
    const po = Object.create(null);
    for (let i = 0; i < pkeys.length; i++) po[pkeys[i]] = e.params[pkeys[i]];
    o.params = po;
  }
  o.path = e.p;
  if (e.pe) o.pendingComponent = e.pe;
  return o;
}
"#,
    );
}

fn emit_hydration_read_helpers(out: &mut String) {
    out.push_str(
        r#"function _selectReadPlans(tags, wholeKeys, includeLazy) {
  const plans = [];
  const owners = new Set();
  for (let i = 0; i < tags.length; i++) {
    const tag = tags[i];
    const cf = _CFRAG[tag];
    const owner = cf ? cf.o : tag;
    if (owners.has(owner)) continue;
    const plan = _READS[owner];
    if (plan) { owners.add(owner); plans.push(plan); }
  }
  if (plans.length === 0) return null;
  const wholeSet = new Set(wholeKeys);
  const roots = Object.create(null);
  let elected = 0;
  for (let i = 0; i < plans.length; i++) {
    const plan = plans[i];
    for (let j = 0; j < plan.r.length; j++) {
      const r = plan.r[j];
      if (r.e && r.k !== "$webui" && !wholeSet.has(r.k) && !roots[r.k]) {
        roots[r.k] = [];
        elected++;
      }
    }
  }
  if (elected === 0) return null;
  for (let i = 0; i < plans.length; i++) {
    const plan = plans[i];
    for (let j = 0; j < plan.r.length; j++) {
      const r = plan.r[j];
      if (roots[r.k]) roots[r.k].push({ plan, node: r.n });
    }
  }
  const keys = _sortKeys(Object.keys(roots));
  const compact = new Set();
  for (let i = 0; i < keys.length; i++) {
    const k = keys[i], sels = roots[k];
    if (sels.every((sel) => !sel.plan.hl)) compact.add(k);
  }
  return { keys, roots, compact, includeLazy };
}
function _isLenRead(r) {
  return r.p.length === 1 && r.p[0].k === "length" && (r.a === 0 || r.a === 1);
}
function _shapeValue(val, sels, includeLazy, compactLen) {
  const init = new Array(sels.length);
  for (let i = 0; i < sels.length; i++) init[i] = { p: [], a: 2, s: sels[i] };
  return _shapeReads(val, init, includeLazy, compactLen);
}
function _shapeReads(val, initReads, includeLazy, compactLen) {
  const todo = initReads.slice();
  const seen = new Set();
  let full = false, truthy = false;
  const kept = [];
  for (let i = 0; i < todo.length; i++) {
    const item = todo[i];
    if (item.p.length === 0) {
      if (item.a === 0) { full = true; break; }
      if (item.a === 1) { truthy = true; continue; }
      if (item.a === 2) {
        const key = item.s.plan.id + ":" + item.s.node;
        if (seen.has(key)) continue;
        seen.add(key);
        const nd = item.s.plan.n[item.s.node];
        for (let j = 0; j < nd.v.length; j++) todo.push({ p: nd.v[j].p, a: nd.v[j].t ? 1 : 0, s: null });
        for (let j = 0; j < nd.r.length; j++) todo.push({ p: nd.r[j].c, a: 3, s: { plan: item.s.plan, node: nd.r[j].i } });
        for (let j = 0; j < nd.s.length; j++) {
          const sc = nd.s[j];
          if (!sc.l || includeLazy) todo.push({ p: [], a: 2, s: { plan: item.s.plan, node: sc.n } });
        }
        continue;
      }
    }
    kept.push(item);
  }
  if (full) {
    const j = _json(val);
    return j === undefined ? "null" : j;
  }
  if (_isObj(val)) {
    const byKey = Object.create(null);
    for (let i = 0; i < kept.length; i++) {
      const r = kept[i];
      if (r.p.length === 0) continue;
      const k = r.p[0].k;
      if (!byKey[k]) byKey[k] = [];
      byKey[k].push({ p: r.p.slice(1), a: r.a, s: r.s });
    }
    const ks = _sortKeys(Object.keys(byKey));
    let out = "{", first = true;
    for (let i = 0; i < ks.length; i++) {
      const k = ks[i];
      if (!_h(val, k) || val[k] === undefined) continue;
      if (!first) out += ",";
      first = false;
      out += JSON.stringify(k) + ":" + _shapeReads(val[k], byKey[k], includeLazy, compactLen);
    }
    if (first && truthy && Object.keys(val).some((k) => val[k] !== undefined)) {
      out += '"":null';
    }
    return out + "}";
  }
  if (Array.isArray(val)) {
    const each = [];
    const byIdx = Object.create(null);
    for (let i = 0; i < kept.length; i++) {
      const r = kept[i];
      if (r.p.length === 0) {
        if (r.a === 3) each.push({ p: [], a: 2, s: r.s });
      } else if (r.p[0].i !== undefined) {
        const idx = r.p[0].i;
        if (!byIdx[idx]) byIdx[idx] = [];
        byIdx[idx].push({ p: r.p.slice(1), a: r.a, s: r.s });
      }
    }
    let out = "[";
    for (let i = 0; i < val.length; i++) {
      if (i > 0) out += ",";
      const slotReads = byIdx[i];
      if (each.length === 0 && !slotReads) {
        out += "null";
        continue;
      }
      const merged = !slotReads ? each : (each.length === 0 ? slotReads : each.concat(slotReads));
      const el = val[i] === undefined ? null : val[i];
      out += _shapeReads(el, merged, includeLazy, compactLen);
    }
    return out + "]";
  }
  if (typeof val === "string" && !truthy && kept.some(_isLenRead)) {
    const bl = _byteLen(val);
    if (compactLen && bl >= 1024 && kept.every(_isLenRead)) {
      return '{"length":' + bl + "}";
    }
    return JSON.stringify(val);
  }
  if (truthy && val !== undefined) {
    const j = _json(val);
    return j === undefined ? "null" : j;
  }
  return "null";
}
"#,
    );
}

fn emit_virtual_ssr_helpers(out: &mut String) {
    out.push_str(
        r#"function _writeVirtualStyle(ctx, hasBase, rules) {
  if (!hasBase && !rules) return "";
  let s = "<style data-webui-virtual";
  if (ctx.nonce !== null) s += ' nonce="' + _e(ctx.nonce) + '"';
  s += ">";
  if (hasBase) s += _VIRTUAL_BASE_CSS;
  return s + rules + "</style>";
}
"#,
    );
}

fn emit_bootstrap_helpers(out: &mut String, analyzed: &AnalyzedProtocol<'_>) {
    out.push_str(
        r#"function _jsonKey(s, k, keyJson) {
  if (keyJson !== null) {
    const c = keyJson[k];
    if (c !== undefined) return c;
    const j = _json(s[k]);
    if (j !== undefined) keyJson[k] = j;
    return j;
  }
  return _json(s[k]);
}
function _writeSelectedState(s, mode, keys, reads, keyJson = null, keyPrefixes = null) {
  if (mode === 0) {
    // Full state minus $webui (root s was already toJSON-normalized by _parseState)
    if (!_isObj(s)) {
      if (Array.isArray(s) && typeof s.toJSON === "function") {
        let out = "[";
        for (let i = 0; i < s.length; i++) {
          if (i > 0) out += ",";
          const j = _json(s[i]);
          out += j === undefined ? "null" : j;
        }
        return out + "]";
      }
      return _json(s);
    }
    if (!_h(s, "$webui") && keyJson === null && typeof s.toJSON !== "function") return _json(s);
    const ks = _sortKeys(Object.keys(s));
    let out = "{", first = true;
    for (let i = 0; i < ks.length; i++) {
      const k = ks[i];
      if (k === "$webui" || s[k] === undefined) continue;
      const j = _jsonKey(s, k, keyJson);
      if (j === undefined) continue;
      if (!first) out += ",";
      first = false;
      out += JSON.stringify(k) + ":" + j;
    }
    return out + "}";
  }
  if (mode === 2) {
    // FullExcept: all keys of s except `keys` and `$webui`
    if (!_isObj(s)) return "{}";
    const skip = new Set(keys);
    const ks = _sortKeys(Object.keys(s));
    let out = "{", first = true;
    for (let i = 0; i < ks.length; i++) {
      const k = ks[i];
      if (k === "$webui" || skip.has(k) || s[k] === undefined) continue;
      const j = _jsonKey(s, k, keyJson);
      if (j === undefined) continue;
      if (!first) out += ",";
      first = false;
      out += JSON.stringify(k) + ":" + j;
    }
    return out + "}";
  }
  // mode === 1: sorted key allowlist (+ optional narrow read selection)
  if (!_isObj(s)) return "{}";
  if (reads === null) {
    if (keys.length === 0) return "{}";
    let out = "{", first = true;
    for (let i = 0; i < keys.length; i++) {
      const k = keys[i];
      if (k === "$webui" || !_h(s, k) || s[k] === undefined) continue;
      const j = _jsonKey(s, k, keyJson);
      if (j === undefined) continue;
      if (!first) out += ",";
      first = false;
      out += (keyPrefixes !== null ? keyPrefixes[i] : JSON.stringify(k) + ":") + j;
    }
    return out + "}";
  }
"#,
    );

    if analyzed.flags.has_hydration_reads {
        out.push_str(
            r#"  let ai = 0, ni = 0, out = "{", first = true;
  while (ai < keys.length || ni < reads.keys.length) {
    let k, kp = null, isNarrow = false;
    if (ai < keys.length && (ni >= reads.keys.length || _cmpKey(keys[ai], reads.keys[ni]) <= 0)) {
      if (keyPrefixes !== null) kp = keyPrefixes[ai];
      k = keys[ai++];
    } else {
      k = reads.keys[ni++];
      isNarrow = true;
    }
    if (k === "$webui" || !_h(s, k) || s[k] === undefined) continue;
    if (isNarrow) {
      if (!first) out += ",";
      first = false;
      out += JSON.stringify(k) + ":" + _shapeValue(s[k], reads.roots[k], reads.includeLazy, reads.compact.has(k));
    } else {
      const j = _jsonKey(s, k, keyJson);
      if (j === undefined) continue;
      if (!first) out += ",";
      first = false;
      out += (kp !== null ? kp : JSON.stringify(k) + ":") + j;
    }
  }
  return out + "}";
}
"#,
        );
    } else {
        out.push_str("  return \"{}\";\n}\n");
    }

    out.push_str(
        r#"function _isStyleRoot(id) {
  const cf = _CFRAG[id];
  if (!cf) return true;
  if (!cf.e) return false;
  const cl = _CLOSURES[id];
  return !cl || cl.t.length > 0;
}
function _collectStyleDelta(roots, styleInvBits, inlineSourceBits, chunksIndexed) {
  const strat = _CSS_STRAT === 0 ? "link" : (_CSS_STRAT === 1 ? "style" : "module");
  if (!_HAS_CLOSURES) {
    return { json: '{"closures":{},"resources":{},"strategy":"' + strat + '","version":1}', resNames: [] };
  }
  const seenRoots = new Set();
  const list = [];
  for (let i = 0; i < roots.length; i++) {
    const r = roots[i];
    if (_isStyleRoot(r) && !seenRoots.has(r)) { seenRoots.add(r); list.push(r); }
  }
  if (list.length === 0) {
    return { json: '{"closures":{},"resources":{},"strategy":"' + strat + '","version":1}', resNames: [] };
  }
  const covered = new Set();
  if (_CHUNKS.length > 0) {
    for (let i = 0; i < list.length; i++) {
      const cl = _CLOSURES[list[i]];
      if (!cl) continue;
      for (let j = 0; j < cl.c.length; j++) {
        const ch = _CHUNKS[cl.c[j]];
        for (let k = 0; k < ch.m.length; k++) covered.add(ch.m[k]);
      }
    }
    if (styleInvBits && chunksIndexed) {
      for (let i = 0; i < _CHUNKS.length; i++) {
        const ch = _CHUNKS[i];
        const si = _SIDX[ch.n];
        if (si !== undefined && _hasBit(styleInvBits, si)) {
          for (let k = 0; k < ch.m.length; k++) covered.add(ch.m[k]);
        }
      }
    }
  }
  const resMap = Object.create(null);
  const clMap = Object.create(null);
  for (let i = 0; i < list.length; i++) {
    const root = list[i], cl = _CLOSURES[root];
    if (!cl) continue;
    if (cl.c.length === 0 && cl.t.length > 0 && cl.t.every((t) => covered.has(t))) continue;
    const units = _closureUnits(cl);
    const emitted = new Set();
    const ord = [];
    for (let j = 0; j < units.length; j++) {
      const u = units[j];
      if (emitted.has(u.name)) continue;
      emitted.add(u.name);
      let hasIt = false;
      if (styleInvBits) {
        if (u.chunk >= 0) {
          if (chunksIndexed) {
            const si = _SIDX[u.name];
            hasIt = si !== undefined && _hasBit(styleInvBits, si);
          }
        } else {
          const si = chunksIndexed ? _SIDX[u.name] : _CIDX[u.name];
          hasIt = si !== undefined && _hasBit(styleInvBits, si);
        }
      }
      if (!hasIt && !_h(resMap, u.name)) {
        let val = u.st === 0 ? u.res : u.rawCss;
        if (u.st === 1 && inlineSourceBits && inlineSourceBits.length > 0) {
          const si = _SIDX[u.name];
          if (si !== undefined && _hasBit(inlineSourceBits, si)) val = null;
        }
        const members = u.chunk >= 0 && _CHUNKS[u.chunk].m.length > 1 ? _CHUNKS[u.chunk].m : null;
        resMap[u.name] = { st: u.st, val, members };
      }
      ord.push(u.name);
    }
    clMap[root] = ord;
  }
  const clKeys = _sortKeys(Object.keys(clMap));
  const resKeys = _sortKeys(Object.keys(resMap));
  let json = '{"closures":{';
  for (let i = 0; i < clKeys.length; i++) {
    if (i > 0) json += ",";
    json += JSON.stringify(clKeys[i]) + ":" + JSON.stringify(clMap[clKeys[i]]);
  }
  json += '},"resources":{';
  for (let i = 0; i < resKeys.length; i++) {
    if (i > 0) json += ",";
    const name = resKeys[i], entry = resMap[name];
    json += JSON.stringify(name) + ":{";
    if (entry.st === 0) {
      json += '"href":' + JSON.stringify(entry.val) + ',"kind":"link"';
      if (entry.members !== null) json += ',"members":' + JSON.stringify(entry.members);
    } else if (entry.st === 1) {
      json += '"css":' + JSON.stringify(entry.val) + ',"kind":"style"';
      if (entry.members !== null) json += ',"members":' + JSON.stringify(entry.members);
    } else {
      json += '"css":' + JSON.stringify(entry.val) + ',"kind":"module"';
      if (entry.members !== null) json += ',"members":' + JSON.stringify(entry.members);
      json += ',"specifier":' + JSON.stringify(name);
    }
    json += "}";
  }
  json += '},"strategy":"' + strat + '","version":1}';
  return { json, resNames: resKeys };
}
function _styleInvHex(resNames, extra) {
  if (!_BUILD_ID) return "";
  const bits = [];
  for (let i = 0; i < resNames.length; i++) {
    const si = _SIDX[resNames[i]];
    if (si !== undefined) _setBit(bits, si);
  }
  if (extra && extra.length > 0) _mergeInvBytes(bits, extra);
  return _encInv(bits);
}
function _collectStateSurface(tags, isHydration) {
  if (isHydration && !_USE_COMP_PROJ) return { mode: 0, keys: [] };
  const keys = [];
  for (let i = 0; i < tags.length; i++) {
    const name = tags[i];
    const cf = _CFRAG[name];
    let mode, ckeys;
    if (cf && !isHydration) {
      if (cf.sm === null) return { mode: 0, keys: [] };
      mode = cf.sm; ckeys = cf.sk;
    } else {
      const owner = cf ? cf.o : name;
      const c = _COMP[owner];
      if (!c) return { mode: 0, keys: [] };
      if (isHydration) {
        mode = c.hm; ckeys = c.hk;
      } else {
        if (c.nm === null) {
          if (c.nk.length > 0) { mode = 1; ckeys = c.nk; }
          else return { mode: 0, keys: [] };
        } else {
          mode = c.nm; ckeys = c.nk;
        }
      }
    }
    if (mode === 2) return { mode: 0, keys: [] };
    if (mode === 1 || (mode === 0 && ckeys.length > 0)) {
      for (let j = 0; j < ckeys.length; j++) keys.push(ckeys[j]);
    } else if (mode !== 0) {
      return { mode: 0, keys: [] };
    }
  }
  _sortKeys(keys);
  const dedup = [];
  for (let i = 0; i < keys.length; i++) {
    if (i === 0 || keys[i] !== keys[i - 1]) dedup.push(keys[i]);
  }
  return { mode: 1, keys: dedup };
}
function _writeBootstrapJson(b) {
  let out = "{", w = false;
  const f = (name, val) => { out += (w ? "," : "") + '"' + name + '":' + val; w = true; };
  if (_BUILD_ID) {
    if (b.sendBuildId !== false) f("buildId", _jstr(_BUILD_ID));
    if (b.sendBuildId !== false || b.styleInv) f("styleInventory", _jstr(b.styleInv));
  }
  if (b.ab !== null) f("assetBase", _jstr(b.ab));
  if (b.docLinkRoot !== null) f("documentLinkRoot", _jstr(b.docLinkRoot));
  if (b.declId !== null) f("declarationId", "" + b.declId);
  if (b.enclosingSpan !== null) f("enclosingSpanInstanceId", "" + b.enclosingSpan);
  if (b.pendingDeferred) f("pendingDeferred", "" + b.pendingDeferred);
  if (b.chain.length > 0) f("chain", _jstr(b.chain));
  f("componentStyles", _sj(b.stylesJson));
  if (b.cssHrefs.length > 0) f("css", _jstr(b.cssHrefs));
  if (b.nonce !== null) f("nonce", _jstr(b.nonce));
  if (b.stateRef !== null) {
    f("stateRef", "" + b.stateRef);
    if (b.stateDelta !== null) f("stateDelta", _sj(b.stateDelta));
  } else {
    f("state", _sj(b.stateJson));
  }
  if (b.styleSpecs.length > 0) f("styles", _jstr(b.styleSpecs));
  if (b.templatesJson !== null) f("staticHosts", b.templatesJson);
  if (b.virtualSeeds && b.virtualSeeds.length > 0) f("virtualSeeds", _jstr(b.virtualSeeds));
  return out + "}";
}
function _buildBootstrapTemplatesJson(tags) {
  let out = "[", wrote = false;
  for (let i = 0; i < tags.length; i++) {
    const tag = tags[i];
    const c = _COMP[tag];
    if (!c || !c.th || c.inert) continue;
    if (wrote) out += ",";
    wrote = true;
    out += _jstr(tag);
  }
  return wrote ? out + "]" : null;
}
"#,
    );

    // Graph walk for reachable components & route chains (used at head_end / body_end / streaming / renderPartial).
    emit_graph_walk_helpers(out, analyzed);
}

fn emit_graph_walk_helpers(out: &mut String, analyzed: &AnalyzedProtocol<'_>) {
    let has_routes = analyzed.flags.has_routes;
    out.push_str(
        r#"const _REACH_CACHE = new Map();
function _collectReachable(entryId, reqPath, activeLazy, rootInv) {
  let ck = null;
  if (activeLazy === null) {
    ck = reqPath === null
      ? (entryId + (rootInv ? "\x01" : "\x00"))
      : (entryId + "\0" + reqPath + (rootInv ? "\x01" : "\x00"));
    const hit = _REACH_CACHE.get(ck);
    if (hit !== undefined) return hit;
  }
  const stack = [{ id: entryId, inv: rootInv, base: "/" }];
  const visited = new Set();
  const seen = new Set();
  const out = [];
  const routeSens = reqPath !== null;
  while (stack.length > 0) {
    const q = stack.pop();
    if (!q.id) continue;
    if ((q.inv || _h(_CFRAG, q.id)) && !seen.has(q.id)) {
      seen.add(q.id);
      out.push(q.id);
    }
    const vk = routeSens ? q.id + "\0" + q.base : q.id;
    if (visited.has(vk)) continue;
    visited.add(vk);
    const cf = _CFRAG[q.id];
    if (cf) {
      for (let i = cf.d.length - 1; i >= 0; i--) stack.push({ id: cf.d[i], inv: true, base: q.base });
    }
    const g = _FGRAPH[q.id];
    if (!g) continue;
"#,
    );

    if has_routes {
        out.push_str(
            r#"    const best = (reqPath !== null && g.r.length > 0) ? _bestRoute(g.r, reqPath, q.base) : null;
"#,
        );
    }

    out.push_str(
        r#"    const edges = g.e;
    for (let i = edges.length - 1; i >= 0; i--) {
      const e = edges[i];
      if (e.k === 0) stack.push({ id: e.id, inv: true, base: q.base });
      else if (e.k === 1) stack.push({ id: e.id, inv: false, base: q.base });
      else if (e.k === 2) {
        if (!e.lz || (activeLazy !== null && activeLazy.has(e.id))) {
          stack.push({ id: e.id, inv: false, base: q.base });
        }
      } else if (e.k === 3) {
        stack.push({ id: e.id, inv: false, base: q.base });
      }
"#,
    );

    if has_routes {
        out.push_str(
            r#"      else if (e.k === 4) {
        const r = g.r[e.ri];
        const sel = best !== null && best.r === r;
        if (sel && r.cf) stack.push({ id: r.cf, inv: false, base: q.base });
        if (sel && r.f) {
          const cb = reqPath !== null ? _computeBase(reqPath, best.m.consumed) : q.base;
          const comp = _COMP[r.f];
          stack.push({ id: r.f, inv: !!(comp && (comp.ht || comp.lt)), base: cb });
          // Collect pending/error boundary components for the route subtree
          const rs = [r];
          while (rs.length > 0) {
            const nr = rs.pop();
            if (nr.pe) { const c = _COMP[nr.pe]; stack.push({ id: nr.pe, inv: !!(c && (c.ht || c.lt)), base: cb }); }
            if (nr.er) { const c = _COMP[nr.er]; stack.push({ id: nr.er, inv: !!(c && (c.ht || c.lt)), base: cb }); }
            for (let j = 0; j < nr.ch.length; j++) rs.push(nr.ch[j]);
          }
          if (r.ch.length > 0 && reqPath !== null) {
            let cur = r.ch, cbase = cb;
            while (cur.length > 0) {
              const cm = _bestRoute(cur, reqPath, cbase);
              if (cm === null || !cm.r.f) break;
              const nb = cm.m.consumed > 0 ? _computeBase(reqPath, cm.m.consumed) : cbase;
              const c = _COMP[cm.r.f];
              stack.push({ id: cm.r.f, inv: !!(c && (c.ht || c.lt)), base: nb });
              if (cm.r.pe) { const pc = _COMP[cm.r.pe]; stack.push({ id: cm.r.pe, inv: !!(pc && (pc.ht || pc.lt)), base: nb }); }
              if (cm.r.er) { const ec = _COMP[cm.r.er]; stack.push({ id: cm.r.er, inv: !!(ec && (ec.ht || ec.lt)), base: nb }); }
              cur = cm.r.ch; cbase = nb;
            }
          }
        }
      }
"#,
        );
    }

    out.push_str(
        r#"    }
  }
  if (ck !== null) {
    if (_REACH_CACHE.size >= 512) _REACH_CACHE.delete(_REACH_CACHE.keys().next().value);
    _REACH_CACHE.set(ck, out);
  }
  return out;
}
"#,
    );

    if has_routes {
        out.push_str(
            r#"function _collectChainPlan(entryId, reqPath) {
  const entries = [], docTargets = [];
  const visited = new Set();
  const stack = [{ id: entryId, base: "/", doc: !(_COMP[entryId] && _COMP[entryId].sh) }];
  while (stack.length > 0) {
    const q = stack.pop();
    if (!q.id) continue;
    const vk = q.id + "\0" + q.base;
    if (visited.has(vk)) continue;
    visited.add(vk);
    const g = _FGRAPH[q.id];
    if (!g) continue;
    const best = g.r.length > 0 ? _bestRoute(g.r, reqPath, q.base) : null;
    for (let i = 0; i < g.e.length; i++) {
      const e = g.e[i];
      if (e.k === 0) stack.push({ id: e.id, base: q.base, doc: q.doc && !(_COMP[e.id] && _COMP[e.id].sh) });
      else if (e.k === 1 || e.k === 2) stack.push({ id: e.id, base: q.base, doc: q.doc });
      else if (e.k === 4) {
        const r = g.r[e.ri];
        if (best !== null && best.r === r && r.f) {
          const td = q.doc && !(_COMP[r.f] && _COMP[r.f].sh);
          entries.push({ comp: r.f, p: r.p, params: best.m.params, ex: r.ex, aq: r.aq, ka: r.ka, ct: r.ct, inv: r.inv, pe: r.pe, er: r.er });
          docTargets.push(td);
          const cb = _computeBase(reqPath, best.m.consumed);
          stack.push({ id: r.f, base: cb, doc: td });
          let cur = r.ch, cbase = cb, cdoc = td;
          while (cur.length > 0) {
            const cm = _bestRoute(cur, reqPath, cbase);
            if (cm === null || !cm.r.f) break;
            const ntd = cdoc && !(_COMP[cm.r.f] && _COMP[cm.r.f].sh);
            entries.push({ comp: cm.r.f, p: cm.r.p, params: cm.m.params, ex: cm.r.ex, aq: cm.r.aq, ka: cm.r.ka, ct: cm.r.ct, inv: cm.r.inv, pe: cm.r.pe, er: cm.r.er });
            docTargets.push(ntd);
            if (cm.m.consumed > 0) cbase = _computeBase(reqPath, cm.m.consumed);
            cur = cm.r.ch; cdoc = ntd;
          }
        }
      }
    }
  }
  return { entries, docTargets };
}
function _collectInvAndChain(entryId, reqPath, activeLazy) {
  const visited = new Set(), seen = new Set(), comps = [], chain = [];
  const stack = [{ id: entryId, inv: false, base: "/" }];
  while (stack.length > 0) {
    const q = stack.pop();
    if (!q.id) continue;
    if ((q.inv || _h(_CFRAG, q.id)) && !seen.has(q.id)) { seen.add(q.id); comps.push(q.id); }
    const vk = q.id + "\0" + q.base;
    if (visited.has(vk)) continue;
    visited.add(vk);
    const cf = _CFRAG[q.id];
    if (cf) for (let i = 0; i < cf.d.length; i++) stack.push({ id: cf.d[i], inv: true, base: q.base });
    const g = _FGRAPH[q.id];
    if (!g) continue;
    const best = g.r.length > 0 ? _bestRoute(g.r, reqPath, q.base) : null;
    for (let i = 0; i < g.e.length; i++) {
      const e = g.e[i];
      if (e.k === 0) stack.push({ id: e.id, inv: true, base: q.base });
      else if (e.k === 1 || e.k === 3) stack.push({ id: e.id, inv: false, base: q.base });
      else if (e.k === 2) {
        if (!e.lz || (activeLazy !== null && activeLazy.has(e.id))) stack.push({ id: e.id, inv: false, base: q.base });
      } else if (e.k === 4) {
        const r = g.r[e.ri];
        const sel = best !== null && best.r === r;
        if (sel && r.cf) stack.push({ id: r.cf, inv: false, base: q.base });
        if (sel && r.f) {
          chain.push({ comp: r.f, p: r.p, params: best.m.params, ex: r.ex, aq: r.aq, ka: r.ka, ct: r.ct, inv: r.inv, pe: r.pe, er: r.er });
          const cb = _computeBase(reqPath, best.m.consumed);
          const comp = _COMP[r.f];
          stack.push({ id: r.f, inv: !!(comp && (comp.ht || comp.lt)), base: cb });
          const rs = [r];
          while (rs.length > 0) {
            const nr = rs.pop();
            if (nr.pe) { const c = _COMP[nr.pe]; stack.push({ id: nr.pe, inv: !!(c && (c.ht || c.lt)), base: cb }); }
            if (nr.er) { const c = _COMP[nr.er]; stack.push({ id: nr.er, inv: !!(c && (c.ht || c.lt)), base: cb }); }
            for (let j = 0; j < nr.ch.length; j++) rs.push(nr.ch[j]);
          }
          let cur = r.ch, cbase = cb;
          while (cur.length > 0) {
            const cm = _bestRoute(cur, reqPath, cbase);
            if (cm === null || !cm.r.f) break;
            const nb = cm.m.consumed > 0 ? _computeBase(reqPath, cm.m.consumed) : cbase;
            chain.push({ comp: cm.r.f, p: cm.r.p, params: cm.m.params, ex: cm.r.ex, aq: cm.r.aq, ka: cm.r.ka, ct: cm.r.ct, inv: cm.r.inv, pe: cm.r.pe, er: cm.r.er });
            const c = _COMP[cm.r.f];
            stack.push({ id: cm.r.f, inv: !!(c && (c.ht || c.lt)), base: nb });
            cur = cm.r.ch; cbase = nb;
          }
        }
      }
    }
  }
  return { comps, chain };
}
"#,
        );
    } else {
        out.push_str(
            r#"function _collectChainPlan() { return { entries: [], docTargets: [] }; }
function _collectInvAndChain(entryId, _reqPath, activeLazy) {
  return { comps: _collectReachable(entryId, null, activeLazy, false), chain: [] };
}
"#,
        );
    }
}
