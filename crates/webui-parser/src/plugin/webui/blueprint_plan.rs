// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Build-time compiled fast-row blueprint for single-root, effect-free,
//! custom-element-free `fs === 3` repeat body blocks.
//!
//! Moves blueprint eligibility, DOM navigation step encoding
//! (`firstElementChild` / `nextElementSibling`), static-attribute collision
//! checking, and 2-segment scoped property extraction out of the browser
//! runtime into `webui build`.

use super::{
    condition_plan, emit_js_string, CompiledAttrBinding, CompiledAttrPart, FragmentElement,
    FragmentNode, MarkupNamespace, TemplateSectionMeta,
};
use crate::html_parser::is_void_element;
use std::collections::HashSet;
use std::fmt::Write as _;

/// Minimal static DOM topology captured during section finalization for
/// single-root HTML sections with no custom elements or special containers.
pub(super) struct BlueprintDom {
    /// 1-based pre-order element index -> parent element index (`0` for root `1`).
    parent_of: Vec<usize>,
    /// 1-based pre-order element index -> previous element sibling index (`0` if first).
    prev_sib_of: Vec<usize>,
    /// 1-based pre-order element index -> lowercased static attribute names on that element.
    static_attrs: Vec<Vec<String>>,
}

impl BlueprintDom {
    /// Analyze finalized fragment nodes iteratively. Returns `None` if the section
    /// is not a single-root plain HTML element free of custom/special elements.
    pub(super) fn capture(nodes: &[FragmentNode], ns: MarkupNamespace) -> Option<Self> {
        if ns != MarkupNamespace::Html || nodes.len() != 1 {
            return None;
        }
        let FragmentNode::Element(root) = &nodes[0] else {
            return None;
        };

        let mut parent_of = vec![0usize];
        let mut prev_sib_of = vec![0usize];
        let mut static_attrs: Vec<Vec<String>> = vec![Vec::new()];

        // Explicit DFS stack: (element, parent_el_index, prev_elem_sibling_index).
        // Children are pushed in reverse so pop visits in pre-order.
        let mut stack: Vec<(&FragmentElement, usize, usize)> = vec![(root, 0, 0)];
        // Track the last popped child index per parent to wire `prev_sib_of` in O(1).
        let mut last_child_of: Vec<usize> = vec![0usize];

        while let Some((el, parent_idx, _)) = stack.pop() {
            if is_ineligible_element(el) {
                return None;
            }
            let idx = parent_of.len();
            let prev = last_child_of.get(parent_idx).copied().unwrap_or(0);
            if let Some(slot) = last_child_of.get_mut(parent_idx) {
                *slot = idx;
            }
            parent_of.push(parent_idx);
            prev_sib_of.push(prev);
            last_child_of.push(0);

            let attrs = el
                .attrs
                .iter()
                .map(|a| a.name.to_ascii_lowercase())
                .collect();
            static_attrs.push(attrs);

            for child in el.children.iter().rev() {
                if let FragmentNode::Element(child_el) = child {
                    stack.push((child_el, idx, 0));
                }
            }
        }

        Some(Self {
            parent_of,
            prev_sib_of,
            static_attrs,
        })
    }
}

fn is_p_auto_closing_tag(tag: &str) -> bool {
    matches!(
        tag.to_ascii_lowercase().as_str(),
        "address"
            | "article"
            | "aside"
            | "blockquote"
            | "details"
            | "dialog"
            | "div"
            | "dl"
            | "fieldset"
            | "figcaption"
            | "figure"
            | "footer"
            | "form"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "header"
            | "hgroup"
            | "hr"
            | "main"
            | "menu"
            | "nav"
            | "ol"
            | "p"
            | "pre"
            | "search"
            | "section"
            | "table"
            | "ul"
    )
}

fn is_ineligible_element(el: &FragmentElement) -> bool {
    let tag = el.tag_name.as_str();
    if tag.contains('-')
        || (el.self_closing && !is_void_element(tag))
        || tag.eq_ignore_ascii_case("template")
        || tag.eq_ignore_ascii_case("svg")
        || tag.eq_ignore_ascii_case("math")
        || tag.eq_ignore_ascii_case("script")
        || tag.eq_ignore_ascii_case("style")
    {
        return true;
    }
    if tag.eq_ignore_ascii_case("p")
        && el.children.iter().any(
            |child| matches!(child, FragmentNode::Element(c) if is_p_auto_closing_tag(&c.tag_name)),
        )
    {
        return true;
    }
    el.attrs.iter().any(|a| a.name.eq_ignore_ascii_case("is"))
}

/// Build-time compiled blueprint tuple emitted as `TemplateBlockMeta.bp`:
/// `[ops, txS, aS, tk, ak, am]`.
pub(super) struct CompiledBlueprint {
    /// Element walk ops for slots `1..sc`: `>= 0` = `slots[o].firstElementChild`,
    /// `< 0` = `slots[~o].nextElementSibling`.
    ops: Vec<isize>,
    /// Slot index for each `meta.tx[i]` parent (`targets[i] = slots[tx_s[i]].firstChild`).
    tx_s: Vec<usize>,
    /// Slot index for each `meta.a[j]` element (`targets[txLen + j] = slots[a_s[j]]`).
    a_s: Vec<usize>,
    /// Item property name for each `meta.tx[i]`.
    tk: Vec<String>,
    /// Item property name for each `meta.a[j]`.
    ak: Vec<String>,
    /// Attribute mode per `meta.a[j]`: `0` = string attr, `1` = bool attr, `2` = inverted bool.
    am: Vec<u8>,
}

impl CompiledBlueprint {
    pub(super) fn build(meta: &TemplateSectionMeta, item_var: &str) -> Option<Self> {
        let dom = meta.blueprint_dom.as_deref()?;
        if !is_section_eligible(meta) {
            return None;
        }
        let (tk, tx_els) = extract_text_plan(meta, item_var, dom.parent_of.len())?;
        let (ak, am, attr_els) = extract_attr_plan(meta, dom, item_var)?;
        let (ops, slot_of) = build_nav_ops(dom, &tx_els, &attr_els)?;

        let mut tx_s = Vec::with_capacity(tx_els.len());
        for &el_idx in &tx_els {
            let slot = *slot_of.get(el_idx)?;
            if slot == usize::MAX {
                return None;
            }
            tx_s.push(slot);
        }

        let mut a_s = Vec::with_capacity(attr_els.len());
        for &el_idx in &attr_els {
            let slot = *slot_of.get(el_idx)?;
            if slot == usize::MAX {
                return None;
            }
            a_s.push(slot);
        }

        Some(Self {
            ops,
            tx_s,
            a_s,
            tk,
            ak,
            am,
        })
    }

    pub(super) fn emit(&self, out: &mut String) {
        out.push_str(",\"bp\":[[");
        for (i, &op) in self.ops.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let _ = write!(out, "{op}");
        }
        out.push_str("],[");
        emit_usize_list(&self.tx_s, out);
        out.push_str("],[");
        emit_usize_list(&self.a_s, out);
        out.push_str("],[");
        emit_string_list(&self.tk, out);
        out.push_str("],[");
        emit_string_list(&self.ak, out);
        out.push_str("],[");
        for (i, &mode) in self.am.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let _ = write!(out, "{mode}");
        }
        out.push_str("]]");
    }
}

fn is_section_eligible(meta: &TemplateSectionMeta) -> bool {
    meta.conditionals.is_empty()
        && meta.repeats.is_empty()
        && meta.virtual_plans.is_empty()
        && meta.events.is_empty()
        && meta.refs.is_empty()
        && !meta.has_form_controls
        && meta.inert_conditionals.is_empty()
        && (!meta.text_runs.is_empty() || !meta.attr_bindings.is_empty())
}

fn item_prop<'a>(path: &'a str, item_var: &str) -> Option<&'a str> {
    let rest = path.strip_prefix(item_var)?.strip_prefix('.')?;
    // `.length` on primitive string items uses UTF-8 byte length via `dotWalk`.
    if rest.is_empty() || rest == "length" || rest.as_bytes().contains(&b'.') {
        return None;
    }
    Some(rest)
}

fn extract_text_plan(
    meta: &TemplateSectionMeta,
    item_var: &str,
    el_limit: usize,
) -> Option<(Vec<String>, Vec<usize>)> {
    let mut tk = Vec::with_capacity(meta.text_runs.len());
    let mut tx_els = Vec::with_capacity(meta.text_runs.len());
    let mut seen_parents = HashSet::with_capacity(meta.text_runs.len());

    for (slot, parts, raw) in &meta.text_runs {
        if *raw
            || slot.parent_index == 0
            || slot.parent_index >= el_limit
            || slot.before_index != 0
            || slot.order != 0
            || parts.len() != 1
            || !seen_parents.insert(slot.parent_index)
        {
            return None;
        }
        let CompiledAttrPart::Dynamic(path) = &parts[0] else {
            return None;
        };
        let prop = item_prop(path, item_var)?;
        tk.push(prop.to_owned());
        tx_els.push(slot.parent_index);
    }
    Some((tk, tx_els))
}

fn is_non_live_html_attr(name: &str) -> bool {
    // WebIDL identifiers cannot contain '-', and `class` maps to `className`,
    // so these names are guaranteed absent from standard HTMLElement prototypes.
    name == "class" || name.as_bytes().contains(&b'-')
}

fn extract_attr_plan(
    meta: &TemplateSectionMeta,
    dom: &BlueprintDom,
    item_var: &str,
) -> Option<(Vec<String>, Vec<u8>, Vec<usize>)> {
    let a_len = meta.attr_bindings.len();
    let mut attr_els = vec![0usize; a_len];
    for &(el_idx, start, count) in &meta.attr_groups {
        if el_idx == 0 || el_idx >= dom.parent_of.len() || start + count > a_len {
            return None;
        }
        for slot in &mut attr_els[start..start + count] {
            *slot = el_idx;
        }
    }

    let mut ak = Vec::with_capacity(a_len);
    let mut am = Vec::with_capacity(a_len);
    let mut seen_attrs: HashSet<(usize, String)> = HashSet::with_capacity(a_len);
    for (j, binding) in meta.attr_bindings.iter().enumerate() {
        let el_idx = attr_els[j];
        if el_idx == 0 {
            return None;
        }
        let (name, prop, mode) = match binding {
            CompiledAttrBinding::Simple { name, value } => {
                (name.as_str(), item_prop(value, item_var)?, 0u8)
            }
            CompiledAttrBinding::Boolean { name, condition } => {
                let (path, inverted) = condition_plan::simple_identifier(condition)?;
                (
                    name.as_str(),
                    item_prop(path, item_var)?,
                    if inverted { 2u8 } else { 1u8 },
                )
            }
            _ => return None,
        };
        if !is_non_live_html_attr(name) {
            return None;
        }
        let lower = name.to_ascii_lowercase();
        if dom.static_attrs[el_idx].iter().any(|s| s == &lower)
            || !seen_attrs.insert((el_idx, lower))
        {
            return None;
        }
        ak.push(prop.to_owned());
        am.push(mode);
    }
    Some((ak, am, attr_els))
}

fn build_nav_ops(
    dom: &BlueprintDom,
    tx_els: &[usize],
    attr_els: &[usize],
) -> Option<(Vec<isize>, Vec<usize>)> {
    let count = dom.parent_of.len();
    let mut needed = vec![false; count];
    needed[1] = true;

    let mut queue: Vec<usize> = Vec::with_capacity(tx_els.len() + attr_els.len());
    for &idx in tx_els.iter().chain(attr_els.iter()) {
        if idx == 0 || idx >= count {
            return None;
        }
        if !needed[idx] {
            needed[idx] = true;
            queue.push(idx);
        }
    }

    // Mark every ancestor and preceding element sibling so each needed element
    // is reachable in one `firstElementChild` or `nextElementSibling` step.
    while let Some(idx) = queue.pop() {
        let prev = dom.prev_sib_of[idx];
        if prev != 0 && !needed[prev] {
            needed[prev] = true;
            queue.push(prev);
        }
        let parent = dom.parent_of[idx];
        if parent != 0 && !needed[parent] {
            needed[parent] = true;
            queue.push(parent);
        }
    }

    let mut slot_of = vec![usize::MAX; count];
    slot_of[1] = 0;
    let mut next_slot = 1usize;
    let mut ops = Vec::new();
    for idx in 2..count {
        if !needed[idx] {
            continue;
        }
        let prev = dom.prev_sib_of[idx];
        if prev != 0 {
            let ps = slot_of[prev];
            if ps == usize::MAX {
                return None;
            }
            ops.push(!isize::try_from(ps).ok()?);
        } else {
            let pp = slot_of[dom.parent_of[idx]];
            if pp == usize::MAX {
                return None;
            }
            ops.push(isize::try_from(pp).ok()?);
        }
        slot_of[idx] = next_slot;
        next_slot += 1;
    }

    Some((ops, slot_of))
}

fn emit_usize_list(values: &[usize], out: &mut String) {
    for (i, &v) in values.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(out, "{v}");
    }
}

fn emit_string_list(values: &[String], out: &mut String) {
    for (i, v) in values.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        emit_js_string(v, out);
    }
}

#[cfg(test)]
mod tests {
    use crate::plugin::webui::tests::generate_compiled_template;

    #[test]
    fn emits_compact_blueprint_for_pure_table_row_repeat() {
        let html = r#"<table><tbody><for each="row in rows" key="{{row.id}}">
  <tr class="bench-row" data-row-id="{{row.id}}" ?data-selected="{{row.selected}}">
    <td class="col-id">{{row.id}}</td>
    <td class="col-label"><a class="row-link">{{row.label}}</a></td>
    <td class="col-action"><button type="button" data-remove-id="{{row.id}}">x</button></td>
  </tr>
</for></tbody></table>"#;
        let json = generate_compiled_template("bench-row", html);
        assert!(
            json.contains(
                r#""bp":[[0,-2,2,-3,4],[1,3],[0,0,5],["id","label"],["id","selected","id"],[0,1,0]]"#
            ),
            "expected exact compiled blueprint tuple in: {json}"
        );
    }

    #[test]
    fn omits_blueprint_for_custom_elements_events_and_native_live_attrs() {
        let ce = generate_compiled_template(
            "t-ce",
            r#"<ul><for each="row in rows"><li><my-badge>{{row.name}}</my-badge></li></for></ul>"#,
        );
        assert!(
            !ce.contains(r#""bp":"#),
            "custom element must omit bp: {ce}"
        );

        let ev = generate_compiled_template(
            "t-ev",
            r#"<ul><for each="row in rows"><li @click="{pick(row.id)}">{{row.name}}</li></for></ul>"#,
        );
        assert!(!ev.contains(r#""bp":"#), "event binding must omit bp: {ev}");

        let live = generate_compiled_template(
            "t-live",
            r#"<ul><for each="row in rows"><li title="{{row.name}}">{{row.name}}</li></for></ul>"#,
        );
        assert!(
            !live.contains(r#""bp":"#),
            "native IDL property attr must omit bp: {live}"
        );

        let outer = generate_compiled_template(
            "t-outer",
            r#"<ul><for each="row in rows"><li><span>{{row.name}}</span><em>{{theme}}</em></li></for></ul>"#,
        );
        assert!(
            !outer.contains(r#""bp":"#),
            "outer-scope binding must omit bp: {outer}"
        );

        let colliding_tx = generate_compiled_template(
            "t-col-tx",
            r#"<ul><for each="row in rows"><li><span>{{row.a}}{{row.b}}</span></li></for></ul>"#,
        );
        assert!(
            !colliding_tx.contains(r#""bp":"#),
            "colliding text slots on one parent must omit bp: {colliding_tx}"
        );

        let inverted = generate_compiled_template(
            "t-inv",
            r#"<ul><for each="row in rows"><li ?data-hidden="{{!row.visible}}">{{row.name}}</li></for></ul>"#,
        );
        assert!(
            inverted.contains(r#""bp":[[],[0],[0],["name"],["visible"],[2]]"#),
            "inverted boolean attribute must emit mode 2 in bp: {inverted}"
        );

        let str_len = generate_compiled_template(
            "t-len",
            r#"<ul><for each="word in words"><li>{{word.length}}</li></for></ul>"#,
        );
        assert!(
            !str_len.contains(r#""bp":"#),
            ".length binding must omit bp for string UTF-8 length parity: {str_len}"
        );

        let dup_attr = generate_compiled_template(
            "t-dup-attr",
            r#"<ul><for each="row in rows"><li data-x="{{row.a}}" ?data-x="{{row.b}}">{{row.a}}</li></for></ul>"#,
        );
        assert!(
            !dup_attr.contains(r#""bp":"#),
            "duplicate dynamic attribute names on one element must omit bp: {dup_attr}"
        );

        let non_void_sc = generate_compiled_template(
            "t-sc",
            r#"<ul><for each="row in rows"><li><i class="icon"/><span>{{row.name}}</span></li></for></ul>"#,
        );
        assert!(
            !non_void_sc.contains(r#""bp":"#),
            "non-void self-closing HTML tag must omit bp: {non_void_sc}"
        );

        let p_div = generate_compiled_template(
            "t-p-div",
            r#"<div><for each="row in rows"><p><div>{{row.x}}</div></p></for></div>"#,
        );
        assert!(
            !p_div.contains(r#""bp":"#),
            "<p> containing auto-closing block child must omit bp: {p_div}"
        );
    }
}
