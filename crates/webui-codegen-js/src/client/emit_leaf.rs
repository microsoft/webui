// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Monomorphic single-object leaf `<for>` row emitter (`_lf{ci}_{bi}`).

use std::collections::{hash_map::Entry, HashMap};
use std::fmt::Write as _;

use crate::client::expr::RuntimeImports;
use crate::client::parse_meta::{BlockMeta, BlueprintMeta};
use crate::js_str::{push_js_string, push_prop_access};
use crate::CodegenError;

/// Emit an ultra-fast monomorphic single-object leaf `<for>` row spec `_lf{ci}_{bi}`.
pub(crate) fn emit_leaf_row_block(
    out: &mut String,
    ids: (usize, usize),
    block: &BlockMeta,
    bp: &BlueprintMeta,
    imports: &mut RuntimeImports,
) -> Result<(), CodegenError> {
    let (ci, bi) = ids;
    imports.need("_el");
    imports.need("_U");
    if !bp.tx_s.is_empty() {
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
        imports.need("_pr");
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

    let mut attr_slot_field: HashMap<usize, String> = HashMap::new();
    let mut extra_el_slots: Vec<(usize, String)> = Vec::new();
    for &slot in &bp.a_s {
        if slot == 0 {
            attr_slot_field.insert(0, "n".to_owned());
        } else if let Entry::Vacant(entry) = attr_slot_field.entry(slot) {
            let field = format!("e{}", extra_el_slots.len());
            entry.insert(field.clone());
            extra_el_slots.push((slot, field));
        }
    }

    let _ = write!(out, "const _lh{ci}_{bi}={{h:");
    push_js_string(out, &block.html);
    out.push_str("};\n");
    let _ = write!(
        out,
        "let _le{ci}_{bi};\nconst _lt{ci}_{bi}=()=>_le{ci}_{bi}||(_le{ci}_{bi}=_el(_lh{ci}_{bi},["
    );
    for (i, &op) in bp.ops.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(out, "{op}");
    }
    out.push_str("],[");
    for (i, &slot) in bp.tx_s.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(out, "{slot}");
    }
    out.push_str("]));\n");

    // Emit mount function `_lm{ci}_{bi}(v)`
    let _ = writeln!(out, "function _lm{ci}_{bi}(v){{");
    let _ = writeln!(
        out,
        "  const _n0=(_le{ci}_{bi}||_lt{ci}_{bi}()).cloneNode(true);"
    );
    emit_bp_walk_vars(out, &bp.ops);
    for (i, &slot) in bp.tx_s.iter().enumerate() {
        let _ = writeln!(out, "  const _t{i}=_n{slot}.firstChild;");
    }
    out.push_str("  const _o=typeof v===\"object\"&&v;\n");
    for (pi, name) in prop_names.iter().enumerate() {
        let _ = write!(out, "  const _v{pi}=_o?");
        push_prop_access(out, "_o", name);
        out.push_str(":void 0;\n");
    }
    for (pi, &needs_str) in prop_needs_str.iter().enumerate() {
        if needs_str {
            let _ = writeln!(out, "  const _s{pi}=_s(_v{pi});");
        }
    }
    for (i, &pi) in tx_props.iter().enumerate() {
        let _ = writeln!(out, "  if(_s{pi})_t{i}.data=_s{pi};");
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
    for i in 0..bp.tx_s.len() {
        let _ = write!(out, ",t{i}:_t{i}");
    }
    for (slot, field) in &extra_el_slots {
        let _ = write!(out, ",{field}:_n{slot}");
    }
    for (pi, &needs_str) in prop_needs_str.iter().enumerate() {
        if needs_str {
            let _ = write!(out, ",ps{pi}:_pr(_v{pi})");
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
    let _ = writeln!(out, "function _lp{ci}_{bi}(r,v){{");
    out.push_str("  const _o=typeof v===\"object\"&&v;\n");
    for (pi, name) in prop_names.iter().enumerate() {
        let _ = write!(out, "  const _v{pi}=_o?");
        push_prop_access(out, "_o", name);
        out.push_str(":void 0;\n");
    }
    let mut uses_lt = false;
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
            let _ = writeln!(
                out,
                "  if(_v{pi}!==r.ps{pi})r.ps{pi}=typeof _v{pi}===\"string\"&&typeof r.ps{pi}===\"string\"?(r.t{ti}.data=_v{pi}):_lt(r.t{ti},_v{pi},r.ps{pi});",
            );
            continue;
        }
        let _ = writeln!(
            out,
            "  if(_v{pi}!==r.ps{pi}){{\n    const _q{pi}=_pr(_v{pi});\n    if(_q{pi}===_U||!Object.is(r.ps{pi},_q{pi})){{",
        );
        let _ = writeln!(
            out,
            "      const _s{pi}=typeof _v{pi}===\"string\"?_v{pi}:_s(_v{pi});"
        );
        for ti in tx_for_prop {
            let _ = writeln!(
                out,
                "      if(typeof r.ps{pi}===\"string\"&&typeof _v{pi}===\"string\")r.t{ti}.data=_s{pi};else if(r.t{ti}.data!==_s{pi})r.t{ti}.data=_s{pi};"
            );
        }
        for j in attr_for_prop {
            let attr_name = block.attrs.get(j).map_or("", |a| a.name.as_str());
            let field = attr_slot_field.get(&bp.a_s[j]).map_or("n", String::as_str);
            let _ = write!(out, "      _la(r.{field},");
            push_js_string(out, attr_name);
            let _ = writeln!(out, ",_v{pi},_s{pi},r.ps{pi});");
        }
        let _ = writeln!(out, "      r.ps{pi}=_q{pi};\n    }}\n  }}");
    }
    if uses_lt {
        imports.need("_lt");
    }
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
                    let field = attr_slot_field.get(&bp.a_s[j]).map_or("n", String::as_str);
                    let _ = write!(out, "    _lb(r.{field},");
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
                    let field = attr_slot_field.get(&bp.a_s[j]).map_or("n", String::as_str);
                    let _ = write!(out, "    _lb(r.{field},");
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
    for (i, &slot) in bp.tx_s.iter().enumerate() {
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

fn emit_bp_walk_vars(out: &mut String, ops: &[isize]) {
    for (s, &op) in ops.iter().enumerate() {
        let dst = s + 1;
        if op < 0 {
            let src = !op;
            let _ = writeln!(out, "  const _n{dst}=_n{src}.nextElementSibling;");
        } else {
            let _ = writeln!(out, "  const _n{dst}=_n{op}.firstElementChild;");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::parse_meta::{AttrBindingMeta, AttrOperand, TemplateSlot, TextRunMeta};
    use std::collections::BTreeMap;

    #[test]
    fn leaf_row_emits_cached_clone_and_inline_string_text_fast_path() {
        let block = BlockMeta {
            html: "<tr><td></td></tr>".to_owned(),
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
        };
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
        assert!(emit_leaf_row_block(&mut out, (0, 0), &block, &bp, &mut imports).is_ok());

        assert!(
            out.contains("const _n0=(_le0_0||_lt0_0()).cloneNode(true);"),
            "expected cached prototype lookup in _lm: {out}"
        );
        assert!(
            out.contains("if(_v0!==r.ps0)r.ps0=typeof _v0===\"string\"&&typeof r.ps0===\"string\"?(r.t0.data=_v0):_lt(r.t0,_v0,r.ps0);"),
            "expected inline string-to-string fast path in _lp: {out}"
        );
        assert!(
            !out.contains("typeof _v0===\"object\"&&_v0!==null")
                && !out.contains("typeof _v1===\"object\"&&_v1!==null"),
            "redundant non-null object guard should be omitted because ps slots never hold objects: {out}"
        );
    }
}
