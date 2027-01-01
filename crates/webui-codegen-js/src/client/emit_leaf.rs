// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Monomorphic single-object leaf `<for>` row emitter (`_lf{ci}_{bi}`).

use std::collections::{hash_map::Entry, HashMap};
use std::fmt::Write as _;

use crate::client::expr::{emit_html_box, RuntimeImports};
use crate::client::html_compact::compact_client_html;
use crate::client::parse_meta::{BlockMeta, BlueprintMeta};
use crate::js_str::{push_js_string, push_opt_prop_access, push_prop_access};
use crate::CodegenError;

/// Inputs describing one leaf `<for>` row block to emit.
pub(crate) struct LeafRowSpec<'a> {
    pub(crate) block: &'a BlockMeta,
    pub(crate) bp: &'a BlueprintMeta,
    pub(crate) cold_key_prop: Option<&'a str>,
    pub(crate) i18n_scope: Option<&'a str>,
}

/// Emit an ultra-fast monomorphic single-object leaf `<for>` row spec `_lf{ci}_{bi}`.
pub(crate) fn emit_leaf_row_block(
    out: &mut String,
    ids: (usize, usize),
    spec: &LeafRowSpec<'_>,
    imports: &mut RuntimeImports,
) -> Result<(), CodegenError> {
    let (ci, bi) = ids;
    let block = spec.block;
    let bp = spec.bp;
    let cold_key_prop = spec.cold_key_prop;
    imports.need("_U");

    let slot_plan = analyze_leaf_slots(&block.html, block, bp);
    if slot_plan.sole_text.iter().any(|&sole| !sole) {
        imports.need("_ft");
    }

    let mut prop_names: Vec<String> = Vec::new();
    let mut prop_idx_map: HashMap<String, usize> = HashMap::new();
    let mut intern_prop = |name: &str| -> usize {
        if let Some(&idx) = prop_idx_map.get(name) {
            return idx;
        }
        let idx = prop_names.len();
        prop_idx_map.insert(name.to_owned(), idx);
        prop_names.push(name.to_owned());
        idx
    };

    let tx_props: Vec<usize> = bp.tk.iter().map(|k| intern_prop(k)).collect();
    let attr_props: Vec<usize> = bp.ak.iter().map(|k| intern_prop(k)).collect();

    let mut prop_needs_str = vec![false; prop_names.len()];
    let mut prop_needs_bool: Vec<(bool, bool)> = vec![(false, false); prop_names.len()];
    for &pi in &tx_props {
        prop_needs_str[pi] = true;
    }
    for (j, &pi) in attr_props.iter().enumerate() {
        match bp.am.get(j).copied().unwrap_or(0) {
            0 => prop_needs_str[pi] = true,
            1 => prop_needs_bool[pi].0 = true,
            2 => prop_needs_bool[pi].1 = true,
            _ => {}
        }
    }
    if prop_needs_str.iter().any(|&b| b) {
        imports.need("_s");
    }
    if prop_needs_bool.iter().any(|&(a, b)| a || b) {
        imports.need("_t");
    }
    if bp.am.contains(&0) {
        imports.need("_la");
    }
    if bp.am.iter().any(|&m| m == 1 || m == 2) {
        imports.need("_lb");
    }

    // Inner element slots (`slot > 0`) bound exclusively to a repeat's identity key
    // property (`cold_key_prop`) almost never mutate in `_lp`: unpinning them avoids
    // retaining thousands of extra V8 DOM wrappers on live row objects while walking
    // from `r.n` lazily on the cold update path.
    let cold_pi = cold_key_prop.and_then(|kp| prop_idx_map.get(kp).copied());
    let slot_count = bp.ops.len() + 1;
    let mut slot_hot = vec![false; slot_count];
    slot_hot[0] = true;
    for (ti, &slot) in bp.tx_s.iter().enumerate() {
        if slot < slot_count && (!slot_plan.sole_text[ti] || Some(tx_props[ti]) != cold_pi) {
            slot_hot[slot] = true;
        }
    }
    for (j, &slot) in bp.a_s.iter().enumerate() {
        if slot < slot_count && Some(attr_props[j]) != cold_pi {
            slot_hot[slot] = true;
        }
    }
    let lazy_slot_expr =
        |slot: usize| -> String { build_lazy_slot_walk(slot, &bp.ops, &slot_plan.walk_direct) };

    let mut attr_slot_expr: HashMap<usize, String> = HashMap::new();
    let mut tx_slot_expr: Vec<String> = Vec::with_capacity(bp.tx_s.len());
    let mut pinned_tx: Vec<(usize, usize)> = Vec::new();
    for (ti, &slot) in bp.tx_s.iter().enumerate() {
        if slot_plan.sole_text[ti] && slot > 0 && !slot_hot[slot] {
            let expr = lazy_slot_expr(slot);
            attr_slot_expr.entry(slot).or_insert_with(|| expr.clone());
            tx_slot_expr.push(expr);
        } else {
            let field = format!("r.t{ti}");
            if slot != 0 && slot_plan.sole_text[ti] {
                attr_slot_expr.entry(slot).or_insert_with(|| field.clone());
            }
            tx_slot_expr.push(field);
            pinned_tx.push((ti, slot));
        }
    }
    let mut extra_el_slots: Vec<(usize, String)> = Vec::new();
    for &slot in &bp.a_s {
        if slot == 0 {
            attr_slot_expr.insert(0, "r.n".to_owned());
        } else if let Entry::Vacant(entry) = attr_slot_expr.entry(slot) {
            if !slot_hot[slot] {
                entry.insert(lazy_slot_expr(slot));
            } else {
                let field = format!("e{}", extra_el_slots.len());
                entry.insert(format!("r.{field}"));
                extra_el_slots.push((slot, field));
            }
        }
    }

    let compacted_html = compact_client_html(&block.html);
    let localized = !block.i18n_inits.is_empty();
    let _ = write!(out, "const _lh{ci}_{bi}=");
    emit_html_box(
        out,
        &compacted_html,
        &block.i18n_inits,
        spec.i18n_scope,
        imports,
    )?;
    out.push_str(";\n");
    let prefill = !slot_plan.pre_tx_slots.is_empty();
    if localized {
        let scope_var = spec.i18n_scope.ok_or_else(|| {
            CodegenError::InvalidProtocol(
                "localized leaf row emitted without assigned MessageScope".to_owned(),
            )
        })?;
        imports.need("_il");
        // `_il` runs on every clone so its walk arrays must be module constants.
        if prefill {
            let _ = write!(out, "const _lo{ci}_{bi}=");
            emit_indices(out, &bp.ops);
            let _ = write!(out, ",_lx{ci}_{bi}=");
            emit_indices(out, &slot_plan.pre_tx_slots);
            out.push_str(";\n");
        }
        let _ = writeln!(out, "function _lm{ci}_{bi}(v){{");
        let _ = write!(out, "  const _n0=_il({scope_var},_lh{ci}_{bi}");
        if prefill {
            let _ = write!(out, ",_lo{ci}_{bi},_lx{ci}_{bi}");
        }
        out.push_str(").cloneNode(true);\n");
    } else {
        imports.need("_el");
        let _ = writeln!(out, "let _le{ci}_{bi};");
        let _ = writeln!(out, "function _lm{ci}_{bi}(v){{");
        let _ = write!(
            out,
            "  const _n0=(_le{ci}_{bi}||(_le{ci}_{bi}=_el(_lh{ci}_{bi}"
        );
        if prefill {
            out.push(',');
            emit_indices(out, &bp.ops);
            out.push(',');
            emit_indices(out, &slot_plan.pre_tx_slots);
        }
        out.push_str("))).cloneNode(true);\n");
    }
    emit_bp_walk_vars(out, &bp.ops, &slot_plan.walk_direct);
    for (i, &slot) in bp.tx_s.iter().enumerate() {
        if !slot_plan.sole_text[i] {
            let _ = writeln!(out, "  const _t{i}=_n{slot}.firstChild;");
        }
    }
    if prop_names.len() >= 2 {
        out.push_str("  const _o=v&&typeof v===\"object\"?v:void 0;\n");
        for (pi, name) in prop_names.iter().enumerate() {
            let _ = write!(out, "  const _v{pi}=");
            push_opt_prop_access(out, "_o", name);
            out.push_str(";\n");
        }
    } else {
        out.push_str("  const _o=typeof v===\"object\"&&v;\n");
        for (pi, name) in prop_names.iter().enumerate() {
            let _ = write!(out, "  const _v{pi}=_o?");
            push_prop_access(out, "_o", name);
            out.push_str(":void 0;\n");
        }
    }
    for (pi, &needs_str) in prop_needs_str.iter().enumerate() {
        if needs_str {
            let _ = writeln!(
                out,
                "  const _s{pi}=typeof _v{pi}===\"string\"?_v{pi}:_s(_v{pi});"
            );
        }
    }
    for (i, &pi) in tx_props.iter().enumerate() {
        if slot_plan.sole_text[i] {
            let slot = bp.tx_s[i];
            let _ = writeln!(out, "  if(_s{pi})_n{slot}.textContent=_s{pi};");
        } else {
            let _ = writeln!(out, "  if(_s{pi})_t{i}.data=_s{pi};");
        }
    }
    for (pi, &(norm, inv)) in prop_needs_bool.iter().enumerate() {
        if norm {
            let _ = writeln!(
                out,
                "  const _bn{pi}=typeof _v{pi}===\"boolean\"?_v{pi}:_t(_v{pi});"
            );
        }
        if inv {
            let _ = writeln!(
                out,
                "  const _bi{pi}=typeof _v{pi}===\"boolean\"?!_v{pi}:!_t(_v{pi});"
            );
        }
    }
    for (j, &pi) in attr_props.iter().enumerate() {
        let attr_name = block.attrs.get(j).map_or("", |a| a.name.as_str());
        let el_slot = bp.a_s[j];
        let mode = bp.am.get(j).copied().unwrap_or(0);
        match mode {
            0 => {
                let _ = write!(out, "  if(_v{pi}!=null)_n{el_slot}.setAttribute(");
                push_js_string(out, attr_name);
                let _ = writeln!(out, ",_s{pi});");
            }
            1 => {
                let _ = write!(out, "  if(_bn{pi})_n{el_slot}.setAttribute(");
                push_js_string(out, attr_name);
                out.push_str(",\"\");\n");
            }
            2 => {
                let _ = write!(out, "  if(_bi{pi})_n{el_slot}.setAttribute(");
                push_js_string(out, attr_name);
                out.push_str(",\"\");\n");
            }
            _ => {}
        }
    }

    out.push_str("  return {n:_n0,v");
    for &(i, slot) in &pinned_tx {
        if slot_plan.sole_text[i] {
            let _ = write!(out, ",t{i}:_n{slot}");
        } else {
            let _ = write!(out, ",t{i}:_t{i}");
        }
    }
    for (slot, field) in &extra_el_slots {
        let _ = write!(out, ",{field}:_n{slot}");
    }
    for (pi, &needs_str) in prop_needs_str.iter().enumerate() {
        if needs_str {
            let _ = write!(out, ",ps{pi}:typeof _v{pi}===\"object\"&&_v{pi}?_U:_v{pi}");
        }
    }
    for (pi, &(norm, inv)) in prop_needs_bool.iter().enumerate() {
        if norm {
            let _ = write!(out, ",pn{pi}:_bn{pi}");
        }
        if inv {
            let _ = write!(out, ",pi{pi}:_bi{pi}");
        }
    }
    out.push_str("};\n}\n");

    // Emit patch function `_lp{ci}_{bi}(r, v)`
    let mut patch_body = String::new();
    if prop_names.len() >= 2 {
        patch_body.push_str("  const _o=v&&typeof v===\"object\"?v:void 0;\n");
        for (pi, name) in prop_names.iter().enumerate() {
            let _ = write!(patch_body, "  const _v{pi}=");
            push_opt_prop_access(&mut patch_body, "_o", name);
            patch_body.push_str(";\n");
        }
    } else {
        patch_body.push_str("  const _o=typeof v===\"object\"&&v;\n");
        for (pi, name) in prop_names.iter().enumerate() {
            let _ = write!(patch_body, "  const _v{pi}=_o?");
            push_prop_access(&mut patch_body, "_o", name);
            patch_body.push_str(":void 0;\n");
        }
    }
    let mut uses_lt = false;
    let mut uses_fc_tmp = false;
    for (pi, &needs_str) in prop_needs_str.iter().enumerate() {
        if !needs_str {
            continue;
        }
        let tx_for_prop: Vec<usize> = tx_props
            .iter()
            .enumerate()
            .filter_map(|(i, &p)| (p == pi).then_some(i))
            .collect();
        let attr_for_prop: Vec<usize> = attr_props
            .iter()
            .enumerate()
            .filter_map(|(j, &p)| (p == pi && bp.am.get(j).copied().unwrap_or(0) == 0).then_some(j))
            .collect();
        if tx_for_prop.len() == 1 && attr_for_prop.is_empty() {
            uses_lt = true;
            let ti = tx_for_prop[0];
            let target = &tx_slot_expr[ti];
            if slot_plan.sole_text[ti] {
                uses_fc_tmp = true;
                let _ = writeln!(
                    patch_body,
                    "  if(_v{pi}!==r.ps{pi})r.ps{pi}=typeof _v{pi}===\"string\"&&typeof r.ps{pi}===\"string\"&&(_f={target}.firstChild)?(_f.data=_v{pi}):_lt({target},_v{pi},r.ps{pi});",
                );
            } else {
                let _ = writeln!(
                    patch_body,
                    "  if(_v{pi}!==r.ps{pi})r.ps{pi}=typeof _v{pi}===\"string\"&&typeof r.ps{pi}===\"string\"?({target}.data=_v{pi}):_lt({target},_v{pi},r.ps{pi});",
                );
            }
            continue;
        }
        let _ = writeln!(
            patch_body,
            "  if(_v{pi}!==r.ps{pi}){{\n    const _q{pi}=typeof _v{pi}===\"object\"&&_v{pi}?_U:_v{pi};\n    if(_q{pi}===_U||!Object.is(r.ps{pi},_q{pi})){{",
        );
        let _ = writeln!(
            patch_body,
            "      const _s{pi}=typeof _v{pi}===\"string\"?_v{pi}:_s(_v{pi});"
        );
        for ti in tx_for_prop {
            let target = &tx_slot_expr[ti];
            if slot_plan.sole_text[ti] {
                uses_lt = true;
                let _ = writeln!(patch_body, "      _lt({target},_v{pi},r.ps{pi});");
            } else {
                let _ = writeln!(
                    patch_body,
                    "      if(typeof r.ps{pi}===\"string\"&&typeof _v{pi}===\"string\"){target}.data=_s{pi};else if({target}.data!==_s{pi}){target}.data=_s{pi};"
                );
            }
        }
        for j in attr_for_prop {
            let attr_name = block.attrs.get(j).map_or("", |a| a.name.as_str());
            let target = attr_slot_expr.get(&bp.a_s[j]).map_or("r.n", String::as_str);
            let _ = write!(patch_body, "      _la({target},");
            push_js_string(&mut patch_body, attr_name);
            let _ = writeln!(patch_body, ",_v{pi},_s{pi},r.ps{pi});");
        }
        let _ = writeln!(patch_body, "      r.ps{pi}=_q{pi};\n    }}\n  }}");
    }
    if uses_lt {
        imports.need("_lt");
    }
    let _ = writeln!(out, "function _lp{ci}_{bi}(r,v){{");
    if uses_fc_tmp {
        out.push_str("  let _f;\n");
    }
    out.push_str(&patch_body);
    for (pi, &(norm, inv)) in prop_needs_bool.iter().enumerate() {
        if norm {
            let _ = writeln!(
                out,
                "  const _bn{pi}=typeof _v{pi}===\"boolean\"?_v{pi}:_t(_v{pi});"
            );
            let _ = writeln!(out, "  if(r.pn{pi}!==_bn{pi}){{");
            for (j, &api) in attr_props.iter().enumerate() {
                if api == pi && bp.am.get(j).copied().unwrap_or(0) == 1 {
                    let attr_name = block.attrs.get(j).map_or("", |a| a.name.as_str());
                    let target = attr_slot_expr.get(&bp.a_s[j]).map_or("r.n", String::as_str);
                    let _ = write!(out, "    _lb({target},");
                    push_js_string(out, attr_name);
                    let _ = writeln!(out, ",_bn{pi},r.pn{pi});");
                }
            }
            let _ = writeln!(out, "    r.pn{pi}=_bn{pi};\n  }}");
        }
        if inv {
            let _ = writeln!(
                out,
                "  const _bi{pi}=typeof _v{pi}===\"boolean\"?!_v{pi}:!_t(_v{pi});"
            );
            let _ = writeln!(out, "  if(r.pi{pi}!==_bi{pi}){{");
            for (j, &api) in attr_props.iter().enumerate() {
                if api == pi && bp.am.get(j).copied().unwrap_or(0) == 2 {
                    let attr_name = block.attrs.get(j).map_or("", |a| a.name.as_str());
                    let target = attr_slot_expr.get(&bp.a_s[j]).map_or("r.n", String::as_str);
                    let _ = write!(out, "    _lb({target},");
                    push_js_string(out, attr_name);
                    let _ = writeln!(out, ",_bi{pi},r.pi{pi});");
                }
            }
            let _ = writeln!(out, "    r.pi{pi}=_bi{pi};\n  }}");
        }
    }
    out.push_str("  r.v=v;\n}\n");

    // Emit SSR hydrate function `_ly{ci}_{bi}(start, v, known)` with identical V8 object shape!
    imports.need("_wl");
    let _ = writeln!(out, "function _ly{ci}_{bi}(st,v,kn){{");
    let _ = write!(out, "  const _w=_wl(st,[");
    for (i, &op) in bp.ops.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(out, "{op}");
    }
    out.push_str("]);\n  if(!_w)return null;\n  return {n:_w[0],v:kn?v:_U");
    for &(i, slot) in &pinned_tx {
        if slot_plan.sole_text[i] {
            let _ = write!(out, ",t{i}:_w[{slot}]");
            continue;
        }
        let succ = block.texts.get(i).map_or(0, |t| t.static_successor);
        if succ != 0 {
            let _ = write!(out, ",t{i}:_ft(_w[{slot}],{succ})");
        } else {
            let _ = write!(out, ",t{i}:_ft(_w[{slot}])");
        }
    }
    for (slot, field) in &extra_el_slots {
        let _ = write!(out, ",{field}:_w[{slot}]");
    }
    for (pi, &needs_str) in prop_needs_str.iter().enumerate() {
        if needs_str {
            let _ = write!(out, ",ps{pi}:_U");
        }
    }
    for (pi, &(norm, inv)) in prop_needs_bool.iter().enumerate() {
        if norm {
            let _ = write!(out, ",pn{pi}:_U");
        }
        if inv {
            let _ = write!(out, ",pi{pi}:_U");
        }
    }
    out.push_str("};\n}\n");

    let _ = writeln!(
        out,
        "const _lf{ci}_{bi}={{m:_lm{ci}_{bi},p:_lp{ci}_{bi},y:_ly{ci}_{bi}}};"
    );
    Ok(())
}

fn build_lazy_slot_walk(slot: usize, ops: &[isize], walk_direct: &[bool]) -> String {
    let mut steps: Vec<&str> = Vec::new();
    let mut cur = slot;
    while cur > 0 {
        let idx = cur - 1;
        let Some(&op) = ops.get(idx) else {
            break;
        };
        let direct = walk_direct.get(idx).copied().unwrap_or(false);
        let next = if op < 0 {
            steps.push(if direct {
                ".nextSibling"
            } else {
                ".nextElementSibling"
            });
            usize::try_from(!op).unwrap_or(0)
        } else {
            steps.push(if direct {
                ".firstChild"
            } else {
                ".firstElementChild"
            });
            usize::try_from(op).unwrap_or(0)
        };
        if next >= cur {
            break;
        }
        cur = next;
    }
    let mut out = String::from("r.n");
    for step in steps.into_iter().rev() {
        out.push_str(step);
    }
    out
}

struct LeafSlotPlan {
    sole_text: Vec<bool>,
    pre_tx_slots: Vec<usize>,
    walk_direct: Vec<bool>,
}

struct ScannedHtml {
    first_child_el: Vec<Option<usize>>,
    next_sib_el: Vec<Option<usize>>,
    clean_first_child: Vec<bool>,
    clean_next_sibling: Vec<bool>,
    is_empty: Vec<bool>,
}

struct OpenEl {
    slot: usize,
    saw_child_el: bool,
    saw_non_el: bool,
    last_child: Option<usize>,
    dirty_after_child: bool,
}

fn is_conservative_html_tag(tag: &[u8]) -> bool {
    matches!(
        tag.to_ascii_lowercase().as_slice(),
        b"table" | b"textarea" | b"title" | b"noscript" | b"iframe" | b"xmp" | b"plaintext"
    )
}

use webui_protocol::html_scan::is_void_element_bytes as is_html_void_tag;

fn find_tag_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start;
    let mut quote = 0u8;
    while i < bytes.len() {
        let b = bytes[i];
        if quote != 0 {
            if b == quote {
                quote = 0;
            }
        } else if b == b'"' || b == b'\'' {
            quote = b;
        } else if b == b'>' {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn scan_leaf_html(html: &str) -> Option<ScannedHtml> {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut stack: Vec<OpenEl> = Vec::new();
    let mut first_child_el = Vec::new();
    let mut next_sib_el = Vec::new();
    let mut clean_first_child = Vec::new();
    let mut clean_next_sibling = Vec::new();
    let mut is_empty = Vec::new();

    while i < len {
        if bytes[i] != b'<' {
            while i < len && bytes[i] != b'<' {
                i += 1;
            }
            if let Some(top) = stack.last_mut() {
                top.saw_non_el = true;
                if top.last_child.is_some() {
                    top.dirty_after_child = true;
                }
            }
            continue;
        }
        if i + 1 >= len || bytes[i + 1] == b'!' || bytes[i + 1] == b'?' {
            return None;
        }
        if bytes[i + 1] == b'/' {
            let end = find_tag_end(bytes, i + 2)?;
            let closed = stack.pop()?;
            if !closed.saw_child_el && !closed.saw_non_el {
                is_empty[closed.slot] = true;
            }
            i = end + 1;
            continue;
        }
        let mut tag_end = i + 1;
        while tag_end < len && bytes[tag_end].is_ascii_alphanumeric() {
            tag_end += 1;
        }
        if tag_end == i + 1 {
            return None;
        }
        let tag = &bytes[i + 1..tag_end];
        if is_conservative_html_tag(tag) {
            return None;
        }
        let close = find_tag_end(bytes, tag_end)?;
        let slot = first_child_el.len();
        first_child_el.push(None);
        next_sib_el.push(None);
        clean_first_child.push(false);
        clean_next_sibling.push(false);
        is_empty.push(false);
        if let Some(parent) = stack.last_mut() {
            if !parent.saw_child_el {
                parent.saw_child_el = true;
                first_child_el[parent.slot] = Some(slot);
                clean_first_child[parent.slot] = !parent.saw_non_el;
            } else if let Some(prev) = parent.last_child {
                next_sib_el[prev] = Some(slot);
                clean_next_sibling[prev] = !parent.dirty_after_child;
            }
            parent.last_child = Some(slot);
            parent.dirty_after_child = false;
        }
        if !is_html_void_tag(tag) {
            stack.push(OpenEl {
                slot,
                saw_child_el: false,
                saw_non_el: false,
                last_child: None,
                dirty_after_child: false,
            });
        }
        i = close + 1;
    }

    if !stack.is_empty() || first_child_el.is_empty() {
        return None;
    }
    Some(ScannedHtml {
        first_child_el,
        next_sib_el,
        clean_first_child,
        clean_next_sibling,
        is_empty,
    })
}

fn analyze_leaf_slots(html: &str, block: &BlockMeta, bp: &BlueprintMeta) -> LeafSlotPlan {
    let conservative = || LeafSlotPlan {
        sole_text: vec![false; bp.tx_s.len()],
        pre_tx_slots: bp.tx_s.clone(),
        walk_direct: vec![false; bp.ops.len()],
    };
    let Some(scanned) = scan_leaf_html(html) else {
        return conservative();
    };

    let mut html_slot = Vec::with_capacity(bp.ops.len() + 1);
    html_slot.push(0usize);
    for &op in &bp.ops {
        let next = if op < 0 {
            let src = usize::try_from(!op)
                .ok()
                .and_then(|s| html_slot.get(s).copied());
            src.and_then(|e| scanned.next_sib_el[e])
        } else {
            let src = usize::try_from(op)
                .ok()
                .and_then(|s| html_slot.get(s).copied());
            src.and_then(|e| scanned.first_child_el[e])
        };
        let Some(el) = next else {
            return conservative();
        };
        html_slot.push(el);
    }

    let mut sole_text = Vec::with_capacity(bp.tx_s.len());
    let mut pre_tx_slots = Vec::new();
    for (ti, &slot) in bp.tx_s.iter().enumerate() {
        let unique_slot = bp.tx_s.iter().filter(|&&s| s == slot).count() == 1;
        let clean_meta = block
            .texts
            .get(ti)
            .is_some_and(|t| !t.raw && t.static_successor == 0);
        let sole =
            unique_slot && clean_meta && html_slot.get(slot).is_some_and(|&e| scanned.is_empty[e]);
        sole_text.push(sole);
        if !sole {
            pre_tx_slots.push(slot);
        }
    }

    let walk_direct = bp
        .ops
        .iter()
        .map(|&op| {
            if op < 0 {
                usize::try_from(!op)
                    .ok()
                    .and_then(|s| html_slot.get(s).copied())
                    .is_some_and(|e| scanned.clean_next_sibling[e])
            } else {
                usize::try_from(op)
                    .ok()
                    .filter(|s| !pre_tx_slots.contains(s))
                    .and_then(|s| html_slot.get(s).copied())
                    .is_some_and(|e| scanned.clean_first_child[e])
            }
        })
        .collect();

    LeafSlotPlan {
        sole_text,
        pre_tx_slots,
        walk_direct,
    }
}

fn emit_indices(out: &mut String, indices: &[impl std::fmt::Display]) {
    out.push('[');
    for (i, value) in indices.iter().enumerate() {
        if i != 0 {
            out.push(',');
        }
        let _ = write!(out, "{value}");
    }
    out.push(']');
}

fn emit_bp_walk_vars(out: &mut String, ops: &[isize], walk_direct: &[bool]) {
    for (s, &op) in ops.iter().enumerate() {
        let dst = s + 1;
        let direct = walk_direct.get(s).copied().unwrap_or(false);
        if op < 0 {
            let src = !op;
            let prop = if direct {
                "nextSibling"
            } else {
                "nextElementSibling"
            };
            let _ = writeln!(out, "  const _n{dst}=_n{src}.{prop};");
        } else {
            let prop = if direct {
                "firstChild"
            } else {
                "firstElementChild"
            };
            let _ = writeln!(out, "  const _n{dst}=_n{op}.{prop};");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::parse_meta::{AttrBindingMeta, AttrOperand, TemplateSlot, TextRunMeta};
    use std::collections::BTreeMap;

    fn make_block(html: &str) -> BlockMeta {
        BlockMeta {
            html: html.to_owned(),
            layout: Vec::new(),
            refs: Vec::new(),
            texts: vec![TextRunMeta {
                slot: TemplateSlot {
                    parent: 1,
                    before: 0,
                    order: 0,
                },
                parts: Vec::new(),
                raw: false,
                static_successor: 0,
            }],
            attrs: vec![AttrBindingMeta {
                name: "data-id".to_owned(),
                kind: 0,
                operand: AttrOperand::Parts(Vec::new()),
            }],
            attr_groups: Vec::new(),
            conds: Vec::new(),
            repeats: Vec::new(),
            virtual_plans: Vec::new(),
            events: Vec::new(),
            deps: BTreeMap::new(),
            has_form_controls: false,
            skip_mode: 3,
            blueprint: None,
            i18n_inits: Vec::new(),
        }
    }

    #[test]
    fn leaf_row_emits_direct_walk_and_sole_text_fast_path_for_empty_containers() {
        let block = make_block("<tr><td></td></tr>");
        let bp = BlueprintMeta {
            ops: vec![0],
            tx_s: vec![1],
            a_s: vec![0],
            tk: vec!["label".to_owned()],
            ak: vec!["id".to_owned()],
            am: vec![0],
        };
        let mut out = String::new();
        let mut imports = RuntimeImports::default();
        let spec = LeafRowSpec {
            block: &block,
            bp: &bp,
            cold_key_prop: Some("id"),
            i18n_scope: None,
        };
        assert!(emit_leaf_row_block(&mut out, (0, 0), &spec, &mut imports).is_ok());

        assert!(
            out.contains("_el(_lh0_0))).cloneNode(true);"),
            "empty sole-text leaf should omit ops/txSlots from _el: {out}"
        );
        assert!(
            out.contains("const _n0=(_le0_0||(_le0_0=_el(_lh0_0))).cloneNode(true);")
                && out.contains("const _n1=_n0.firstChild;"),
            "expected inline cached clone and direct firstChild walk in _lm: {out}"
        );
        assert!(
            out.contains("if(_s0)_n1.textContent=_s0;"),
            "expected sole-child textContent write in _lm: {out}"
        );
        assert!(
            out.contains("if(_v0!==r.ps0)r.ps0=typeof _v0===\"string\"&&typeof r.ps0===\"string\"&&(_f=r.t0.firstChild)?(_f.data=_v0):_lt(r.t0,_v0,r.ps0);"),
            "expected inline sole-child string fast path in _lp: {out}"
        );
        assert!(
            out.contains(",t0:_w[1]") && !out.contains("_ft("),
            "expected direct element capture without _ft in _ly: {out}"
        );
        assert!(
            !out.contains("_pr(") && out.contains("typeof _v0===\"string\"?_v0:_s(_v0)"),
            "expected inline string and primitive cache fast paths without _pr: {out}"
        );
        assert!(
            !out.contains("typeof _v0===\"object\"&&_v0!==null")
                && !out.contains("typeof _v1===\"object\"&&_v1!==null"),
            "redundant non-null object guard should be omitted: {out}"
        );
    }

    #[test]
    fn leaf_row_unpins_key_bound_inner_slots_and_pins_mutable_slots() {
        let mut block = make_block("<tr><td></td><td><a></a></td><td><button>x</button></td></tr>");
        block.texts.push(TextRunMeta {
            slot: TemplateSlot {
                parent: 3,
                before: 0,
                order: 0,
            },
            parts: Vec::new(),
            raw: false,
            static_successor: 0,
        });
        block.attrs.push(AttrBindingMeta {
            name: "data-rm".to_owned(),
            kind: 0,
            operand: AttrOperand::Parts(Vec::new()),
        });
        let bp = BlueprintMeta {
            ops: vec![0, -2, 2, -3, 4],
            tx_s: vec![1, 3],
            a_s: vec![0, 5],
            tk: vec!["id".to_owned(), "label".to_owned()],
            ak: vec!["id".to_owned(), "id".to_owned()],
            am: vec![0, 0],
        };
        let mut out = String::new();
        let mut imports = RuntimeImports::default();
        let spec = LeafRowSpec {
            block: &block,
            bp: &bp,
            cold_key_prop: Some("id"),
            i18n_scope: None,
        };
        assert!(emit_leaf_row_block(&mut out, (0, 0), &spec, &mut imports).is_ok());
        assert!(
            !out.contains(",t0:") && !out.contains(",e0:") && out.contains(",t1:_n3"),
            "key-bound inner slots should be unpinned while mutable label stays pinned: {out}"
        );
        assert!(
            out.contains("_lt(r.n.firstChild,_v0,r.ps0)")
                && out
                    .contains("_la(r.n.firstChild.nextSibling.nextSibling.firstChild,\"data-rm\""),
            "cold key slots should lazy-walk from r.n in _lp: {out}"
        );
    }

    #[test]
    fn leaf_row_falls_back_to_preinserted_text_and_element_walk_for_mixed_content() {
        let block = make_block("<tr> <td>static </td></tr>");
        let bp = BlueprintMeta {
            ops: vec![0],
            tx_s: vec![1],
            a_s: vec![0],
            tk: vec!["label".to_owned()],
            ak: vec!["id".to_owned()],
            am: vec![0],
        };
        let mut out = String::new();
        let mut imports = RuntimeImports::default();
        let spec = LeafRowSpec {
            block: &block,
            bp: &bp,
            cold_key_prop: None,
            i18n_scope: None,
        };
        assert!(emit_leaf_row_block(&mut out, (0, 0), &spec, &mut imports).is_ok());

        assert!(
            out.contains("_el(_lh0_0,[0],[1])"),
            "mixed-content text slot must still pre-insert a Text node: {out}"
        );
        assert!(
            out.contains("const _n1=_n0.firstElementChild;")
                && out.contains("const _t0=_n1.firstChild;"),
            "whitespace before child element must keep firstElementChild: {out}"
        );
        assert!(
            out.contains("if(_v0!==r.ps0)r.ps0=typeof _v0===\"string\"&&typeof r.ps0===\"string\"?(r.t0.data=_v0):_lt(r.t0,_v0,r.ps0);"),
            "mixed-content Text node must use direct .data fast path: {out}"
        );
        assert!(
            out.contains(",t0:_ft(_w[1])"),
            "mixed-content SSR hydrate must use _ft: {out}"
        );
    }

    #[test]
    fn localized_leaf_row_uses_evictable_il_and_omits_permanent_le() {
        use crate::client::parse_meta::{AttrPart, MessagePart, StaticI18nInit, StaticI18nTarget};
        use webui_protocol::i18n::MessageUse;

        let mut block = make_block("<tr><td></td><td><button>\u{200b}</button></td></tr>");
        block.i18n_inits.push(StaticI18nInit {
            parent: 4,
            target: StaticI18nTarget::ChildNode(0),
            parts: vec![AttrPart::Message(Box::new(MessagePart {
                message: MessageUse {
                    key: "row.remove".to_owned(),
                    args: Vec::new(),
                    slot: 0,
                },
                path_refs: Vec::new(),
            }))],
        });
        block.i18n_inits.push(StaticI18nInit {
            parent: 4,
            target: StaticI18nTarget::Attr("aria-label".to_owned()),
            parts: vec![AttrPart::Message(Box::new(MessagePart {
                message: MessageUse {
                    key: "row.removeAria".to_owned(),
                    args: Vec::new(),
                    slot: 1,
                },
                path_refs: Vec::new(),
            }))],
        });
        let bp = BlueprintMeta {
            ops: vec![0],
            tx_s: vec![1],
            a_s: vec![0],
            tk: vec!["label".to_owned()],
            ak: vec!["id".to_owned()],
            am: vec![0],
        };
        let mut out = String::new();
        let mut imports = RuntimeImports::default();
        let spec = LeafRowSpec {
            block: &block,
            bp: &bp,
            cold_key_prop: Some("id"),
            i18n_scope: Some("_i0"),
        };
        assert!(emit_leaf_row_block(&mut out, (0, 0), &spec, &mut imports).is_ok());

        assert!(
            out.contains("i:_f=>_ii(_f,[[4,0,_ix(_i0,0)],[4,\"aria-label\",_ix(_i0,1)]])"),
            "expected pre-clone _ii initializer on _lh box: {out}"
        );
        assert!(
            out.contains("const _n0=_il(_i0,_lh0_0).cloneNode(true);"),
            "expected evictable _il prototype call in _lm: {out}"
        );
        assert!(
            !out.contains("let _le0_0") && !out.contains("_el("),
            "localized leaf row must not retain _le or import _el: {out}"
        );
        let mut imp_js = String::new();
        imports.emit_import(&mut imp_js, "@microsoft/webui-framework/aot-runtime.js");
        assert!(
            imp_js.contains("_il") && imp_js.contains("_ii") && imp_js.contains("_ix"),
            "expected _il, _ii, _ix imports: {imp_js}"
        );
        assert!(
            !imp_js.contains("_el"),
            "localized leaf row must not import _el: {imp_js}"
        );
    }

    #[test]
    fn localized_leaf_row_hoists_ops_and_tx_slots_for_mixed_content() {
        use crate::client::parse_meta::{AttrPart, MessagePart, StaticI18nInit, StaticI18nTarget};
        use webui_protocol::i18n::MessageUse;

        let mut block = make_block("<tr> <td>static </td><td><button>\u{200b}</button></td></tr>");
        block.i18n_inits.push(StaticI18nInit {
            parent: 4,
            target: StaticI18nTarget::ChildNode(0),
            parts: vec![AttrPart::Message(Box::new(MessagePart {
                message: MessageUse {
                    key: "row.remove".to_owned(),
                    args: Vec::new(),
                    slot: 0,
                },
                path_refs: Vec::new(),
            }))],
        });
        let bp = BlueprintMeta {
            ops: vec![0],
            tx_s: vec![1],
            a_s: vec![0],
            tk: vec!["label".to_owned()],
            ak: vec!["id".to_owned()],
            am: vec![0],
        };
        let mut out = String::new();
        let mut imports = RuntimeImports::default();
        let spec = LeafRowSpec {
            block: &block,
            bp: &bp,
            cold_key_prop: None,
            i18n_scope: Some("_i1"),
        };
        assert!(emit_leaf_row_block(&mut out, (1, 0), &spec, &mut imports).is_ok());

        assert!(
            out.contains("i:_f=>_ii(_f,[[4,0,_ix(_i1,0)]])")
                && out.contains("const _lo1_0=[0],_lx1_0=[1];")
                && out.contains("const _n0=_il(_i1,_lh1_0,_lo1_0,_lx1_0).cloneNode(true);"),
            "expected hoisted ops/txSlots arrays passed to _il: {out}"
        );
    }
}
