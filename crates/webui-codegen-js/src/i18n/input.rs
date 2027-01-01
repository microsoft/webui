// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! JSON semantics for buffered message paths, including lexical scope inputs.

use std::fmt::Write as _;

use crate::expr::{emit_resolve_expr, is_object_prototype_key, KeyPool, LexicalScope};
use crate::js_str::{push_js_string, push_prop_access};

pub(super) fn emit_helpers(out: &mut String) {
    // Only converted properties need a request-local memo. Identify them by
    // parent and key: the same object can be serialized under different keys.
    out.push_str(
        r#"function _inputValue(ctx, parent, key, v) {
  if (v === null || (typeof v !== "object" && typeof v !== "function") || ctx.str) return v;
  let values = ctx.converted?.get(parent);
  if (values?.has(key)) return values.get(key);
  const toJSON = v.toJSON;
  const custom = typeof toJSON === "function";
  let value = custom ? toJSON.call(v, "" + key) : v;
  if (_isObj(value)) {
    const p = Object.getPrototypeOf(value);
    if (p !== Object.prototype && p !== null) value = _unboxObj(value);
  }
  if (!custom && value === v) return v;
  if (!values) {
    values = new Map();
    (ctx.converted ??= new Map()).set(parent, values);
  }
  values.set(key, value);
  return value;
}
function _inputPath(ctx, v, keys) {
  for (let i = 0; i < keys.length; i++) {
    const k = keys[i];
    v = _inputValue(ctx, v, k, _g1(v, k));
    if (v === undefined) break;
  }
  return v;
}
function _inputLocal(ctx, v, keys, s, first) {
  const value = _inputPath(ctx, v, keys);
  return value === undefined ? _inputPath(ctx, _inputValue(ctx, s, first, _g1(s, first)), keys) : value;
}
function _inputScoped(ctx, loc, lp, s, first, keys) {
  for (let cur = lp; cur !== null; cur = cur.p) {
    if (cur.n === first) return keys === null ? cur.v : _inputLocal(ctx, cur.v, keys, s, first);
  }
  if (loc !== null && _h(loc, first)) {
    const v = loc[first];
    if (v === _ABS) return undefined;
    return keys === null ? v : _inputLocal(ctx, v, keys, s, first);
  }
  const v = _inputValue(ctx, s, first, _g1(s, first));
  return keys === null ? v : _inputPath(ctx, v, keys);
}
"#,
    );
}

pub(super) fn emit_projection(out: &mut String) {
    out.push_str(
        r#"function _inputProjection(s, converted, surf, reads) {
  let allow = null;
  if (surf.mode === 1) {
    if (surf.keys.length === 0 && reads === null) return s;
    allow = new Set(surf.keys);
    if (reads !== null) for (let i = 0; i < reads.keys.length; i++) allow.add(reads.keys[i]);
  }
  return _cloneUnwrapped(s, allow, null, converted);
}
"#,
    );
}

/// Resolve conversions at their original JSON keys, not at a loop or prop alias.
/// The binding sites already normalized loop rows and component inputs.
pub(crate) fn emit_input_expr(path: &str, scope: &LexicalScope<'_>, keys: &mut KeyPool) -> String {
    let mut parts = path.split('.');
    let first = parts.next().unwrap_or_default();
    let rest: Vec<_> = parts.collect();
    let row = scope
        .inline_loops
        .iter()
        .rev()
        .find(|(name, _, _)| *name == first);
    if let Some((_, val, _)) = row {
        if rest.is_empty() {
            return val.clone();
        }
    }
    // Keep single-hop row and hoisted component reads monomorphic. Missing
    // values still use the same lexical fallback and `_ABS` shadowing rules.
    let direct = match rest.as_slice() {
        [field] if *field != "length" && !is_object_prototype_key(field) => row.or_else(|| {
            scope
                .hoisted_locals
                .iter()
                .find(|(name, _, _)| *name == first)
        }),
        _ => None,
    };
    let mut out = String::with_capacity(96);
    if let Some((_, val, obj)) = direct {
        let _ = write!(out, "({obj}&&(_lv=_inputValue(ctx,{val},");
        push_js_string(&mut out, rest[0]);
        out.push(',');
        push_prop_access(&mut out, val, rest[0]);
        out.push_str("))!==undefined?_lv:");
    }
    if let Some((_, val, _)) = row {
        let _ = write!(out, "_inputLocal(ctx,{val},{},s,", keys.intern(&rest));
        push_js_string(&mut out, first);
        out.push(')');
    } else if scope.has_locals || scope.dynamic_loop_var.is_some() {
        let loc = if scope.has_locals { "loc" } else { "null" };
        let lp = scope.dynamic_loop_var.unwrap_or("null");
        let _ = write!(out, "_inputScoped(ctx,{loc},{lp},s,");
        push_js_string(&mut out, first);
        if rest.is_empty() {
            out.push_str(",null)");
        } else {
            let _ = write!(out, ",{})", keys.intern(&rest));
        }
    } else {
        if !rest.is_empty() {
            out.push_str("_inputPath(ctx,");
        }
        out.push_str("_inputValue(ctx,s,");
        push_js_string(&mut out, first);
        out.push(',');
        out.push_str(&emit_resolve_expr(first, scope, keys));
        out.push(')');
        if !rest.is_empty() {
            let _ = write!(out, ",{})", keys.intern(&rest));
        }
    }
    if direct.is_some() {
        out.push(')');
    }
    out
}
