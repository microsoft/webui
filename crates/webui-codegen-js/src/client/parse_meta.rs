// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Strongly-typed parser for compiled v8 `TemplateMeta` JSON stored in `WebUIProtocol`,
//! plus iterative static DOM layout analysis for unrolled client slot walks.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::CodegenError;

pub(crate) const TEMPLATE_META_VERSION: u64 = 8;

/// Single-segment or multi-segment compiled path from `TemplateMeta.p`.
#[derive(Debug, Clone)]
pub(crate) enum PathSpec {
    Single(String),
    Multi(Vec<String>),
}

impl PathSpec {
    #[must_use]
    pub(crate) fn segments(&self) -> Vec<&str> {
        match self {
            Self::Single(s) => s.split('.').collect(),
            Self::Multi(segs) => segs.iter().map(String::as_str).collect(),
        }
    }
}

/// Dynamic insertion slot `[parentIndex, beforeIndex, order]`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct TemplateSlot {
    pub(crate) parent: usize,
    pub(crate) before: usize,
    pub(crate) order: usize,
}

/// Static literal or path-table reference inside a text run or template attribute.
#[derive(Debug, Clone)]
pub(crate) enum AttrPart {
    Static(String),
    Path(usize),
}

/// One element in a compiled `ConditionPlan`.
#[derive(Debug, Clone)]
pub(crate) enum PlanAtom {
    Int(i64),
    Float(f64),
    Str(String),
    Bool(bool),
}

/// Compiled condition `[plan, path_refs]`.
#[derive(Debug, Clone)]
pub(crate) struct PlannedCond {
    pub(crate) plan: Vec<PlanAtom>,
    pub(crate) paths: Vec<usize>,
}

/// Compiled text run (`tx[i]`).
#[derive(Debug, Clone)]
pub(crate) struct TextRunMeta {
    pub(crate) slot: TemplateSlot,
    pub(crate) parts: Vec<AttrPart>,
    pub(crate) raw: bool,
    pub(crate) static_successor: usize,
}

/// Compiled attribute operand (`a[i][2]`).
#[derive(Debug, Clone)]
pub(crate) enum AttrOperand {
    Path(usize),
    Condition(PlannedCond),
    Parts(Vec<AttrPart>),
}

/// Compiled attribute binding (`a[i]`).
#[derive(Debug, Clone)]
pub(crate) struct AttrBindingMeta {
    pub(crate) name: String,
    pub(crate) kind: u8,
    pub(crate) operand: AttrOperand,
}

/// Compiled attribute target group (`ag[i]`).
#[derive(Debug, Clone, Copy)]
pub(crate) struct AttrGroupMeta {
    pub(crate) target: usize,
    pub(crate) start: usize,
    pub(crate) count: usize,
}

/// Compiled `<if>` block metadata (`c[i]`).
#[derive(Debug, Clone)]
pub(crate) struct CondMeta {
    pub(crate) cond: PlannedCond,
    pub(crate) block_index: usize,
    pub(crate) slot: TemplateSlot,
}

/// Compiled `<for>` block metadata (`r[i]`).
#[derive(Debug, Clone)]
pub(crate) struct RepeatMeta {
    pub(crate) collection: usize,
    pub(crate) item_var: String,
    pub(crate) block_index: usize,
    pub(crate) slot: TemplateSlot,
    pub(crate) key_path: Option<usize>,
}

/// Compiled event handler argument (`CompiledEventArg`).
#[derive(Debug, Clone)]
pub(crate) enum EventArg {
    Event,
    Path(String),
    Str(String),
    Num(f64),
    Bool(bool),
    Null,
}

/// Compiled event binding on one target element.
#[derive(Debug, Clone)]
pub(crate) struct EventBindingMeta {
    pub(crate) handler: String,
    pub(crate) args: Vec<EventArg>,
    pub(crate) target: usize,
}

/// Compiled grouped element event (`eg[i]`).
#[derive(Debug, Clone)]
pub(crate) struct EventGroupMeta {
    pub(crate) name: String,
    pub(crate) bindings: Vec<EventBindingMeta>,
    pub(crate) flags: u8,
}

/// Compiled root event attached to the custom-element host (`re[i]`).
#[derive(Debug, Clone)]
pub(crate) struct RootEventMeta {
    pub(crate) name: String,
    pub(crate) handler: String,
    pub(crate) args: Vec<EventArg>,
    pub(crate) flags: u8,
}

/// Build-time compiled fast-row blueprint (`bp`).
#[derive(Debug, Clone)]
pub(crate) struct BlueprintMeta {
    pub(crate) ops: Vec<isize>,
    pub(crate) tx_s: Vec<usize>,
    pub(crate) a_s: Vec<usize>,
    pub(crate) tk: Vec<String>,
    pub(crate) ak: Vec<String>,
    pub(crate) am: Vec<u8>,
}

/// One compiled template section (component root or local `<if>`/`<for>` block).
#[derive(Debug, Clone)]
pub(crate) struct BlockMeta {
    pub(crate) html: String,
    pub(crate) layout: Vec<usize>,
    pub(crate) refs: Vec<(String, usize)>,
    pub(crate) texts: Vec<TextRunMeta>,
    pub(crate) attrs: Vec<AttrBindingMeta>,
    pub(crate) attr_groups: Vec<AttrGroupMeta>,
    pub(crate) conds: Vec<CondMeta>,
    pub(crate) repeats: Vec<RepeatMeta>,
    pub(crate) events: Vec<EventGroupMeta>,
    pub(crate) deps: BTreeMap<String, Vec<isize>>,
    pub(crate) has_form_controls: bool,
    pub(crate) skip_mode: u8,
    pub(crate) blueprint: Option<BlueprintMeta>,
}

impl BlockMeta {
    #[must_use]
    pub(crate) fn has_inner_bindings(&self) -> bool {
        !self.texts.is_empty()
            || !self.attrs.is_empty()
            || !self.conds.is_empty()
            || !self.repeats.is_empty()
            || !self.events.is_empty()
            || !self.refs.is_empty()
    }

    #[must_use]
    pub(crate) fn has_raw_text(&self) -> bool {
        self.texts.iter().any(|t| t.raw)
    }
}

/// Descendant bootstrap state capture specification (`ds`).
#[derive(Debug, Clone)]
pub(crate) enum DescendantState {
    None,
    All,
    Keys(Vec<String>),
}

/// Shadow DOM configuration (`sd`).
#[derive(Debug, Clone)]
pub(crate) enum ShadowDomConfig {
    None,
    Open,
    Init(Value),
}

/// Complete compiled v8 component template metadata.
#[derive(Debug, Clone)]
pub(crate) struct ComponentMeta {
    pub(crate) root: BlockMeta,
    pub(crate) blocks: Vec<BlockMeta>,
    pub(crate) paths: Vec<PathSpec>,
    pub(crate) root_events: Vec<RootEventMeta>,
    pub(crate) template_roots: Vec<String>,
    pub(crate) template_attrs: Option<Vec<String>>,
    pub(crate) descendant_state: DescendantState,
    pub(crate) shadow: ShadowDomConfig,
    pub(crate) static_host: bool,
    pub(crate) work_policy: Option<u8>,
}

/// Static element tree reconstructed iteratively from `CompiledSSRLayout`.
#[derive(Debug, Clone)]
pub(crate) struct LayoutTree {
    /// For element index `i` (`1..len`), its parent element index (`0` = root).
    pub(crate) parent_of: Vec<usize>,
    /// For element index `i` (`1..len`), its previous element sibling index (`0` = first child).
    pub(crate) prev_sib_of: Vec<usize>,
}

impl LayoutTree {
    /// Reconstruct parent/sibling relationships iteratively from `l`.
    #[must_use]
    pub(crate) fn from_ssr_layout(layout: &[usize]) -> Option<Self> {
        if layout.is_empty() {
            return None;
        }
        let n = layout.len();
        let mut parent_of = vec![0usize; n];
        let mut prev_sib_of = vec![0usize; n];
        let mut last_child_of = vec![0usize; n];
        // Stack frames: (parent_idx, remaining_direct_children).
        let mut stack: Vec<(usize, usize)> = Vec::with_capacity(16);
        let root_children = layout[0] >> 1;
        if root_children > 0 {
            stack.push((0, root_children));
        }

        for (idx, &shape) in layout.iter().enumerate().skip(1) {
            let (parent_idx, rem) = stack.last_mut()?;
            let p = *parent_idx;
            *rem -= 1;
            if *rem == 0 {
                stack.pop();
            }
            parent_of[idx] = p;
            prev_sib_of[idx] = last_child_of[p];
            last_child_of[p] = idx;
            let child_count = shape >> 1;
            if child_count > 0 {
                stack.push((idx, child_count));
            }
        }

        if !stack.is_empty() {
            return None;
        }

        Some(Self {
            parent_of,
            prev_sib_of,
        })
    }
}

/// Deterministic ASCII check: whether `html` may contain a custom element (`-` in tag
/// name) or a customized built-in (`is=` attribute).
#[must_use]
pub(crate) fn html_may_have_custom_elements(html: &str) -> bool {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    while i < len {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        let start = i + 1;
        if start >= len || bytes[start] == b'/' || bytes[start] == b'!' || bytes[start] == b'?' {
            i += 1;
            continue;
        }
        let mut name_end = start;
        let mut has_dash = false;
        while name_end < len
            && !bytes[name_end].is_ascii_whitespace()
            && bytes[name_end] != b'>'
            && bytes[name_end] != b'/'
        {
            if bytes[name_end] == b'-' {
                has_dash = true;
            }
            name_end += 1;
        }
        if has_dash {
            return true;
        }
        // Scan attributes for `is=` or bare `is`
        let mut cursor = name_end;
        let mut quote: Option<u8> = None;
        while cursor < len {
            let b = bytes[cursor];
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                }
                cursor += 1;
                continue;
            }
            if b == b'"' || b == b'\'' {
                quote = Some(b);
                cursor += 1;
                continue;
            }
            if b == b'>' {
                cursor += 1;
                break;
            }
            if cursor > name_end
                && bytes[cursor - 1].is_ascii_whitespace()
                && cursor + 2 <= len
                && bytes[cursor].eq_ignore_ascii_case(&b'i')
                && bytes[cursor + 1].eq_ignore_ascii_case(&b's')
                && (cursor + 2 == len
                    || bytes[cursor + 2] == b'='
                    || bytes[cursor + 2].is_ascii_whitespace()
                    || bytes[cursor + 2] == b'>'
                    || bytes[cursor + 2] == b'/')
            {
                return true;
            }
            cursor += 1;
        }
        i = cursor;
    }
    false
}

fn is_html_void_tag(tag: &str) -> bool {
    matches!(
        tag.to_ascii_lowercase().as_str(),
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

fn auto_close_class(tag: &str) -> u8 {
    if tag.eq_ignore_ascii_case("a") {
        1
    } else if tag.eq_ignore_ascii_case("button") {
        2
    } else if tag.eq_ignore_ascii_case("li") {
        3
    } else if tag.eq_ignore_ascii_case("dd") || tag.eq_ignore_ascii_case("dt") {
        4
    } else if tag.len() == 2
        && tag.as_bytes()[0].eq_ignore_ascii_case(&b'h')
        && matches!(tag.as_bytes()[1], b'1'..=b'6')
    {
        5
    } else if tag.eq_ignore_ascii_case("form") {
        6
    } else if tag.eq_ignore_ascii_case("nobr") {
        7
    } else {
        0
    }
}

/// Deterministic ASCII check: whether `html` parses into the exact element tree
/// described by `layout` without HTML parser foster-parenting, auto-closing,
/// self-closing non-void ambiguity, or foreign namespaces.
#[must_use]
pub(crate) fn can_unroll_mount_html(html: &str, layout: &[usize]) -> bool {
    if layout.len() <= 1 {
        return true;
    }
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut start_tags = 0usize;
    let mut open_tags: Vec<(&str, u8)> = Vec::new();
    let mut open_mask: u8 = 0;
    while i < len {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if i + 3 < len && &bytes[i..i + 4] == b"<!--" {
            i += 4;
            while i + 2 < len && &bytes[i..i + 3] != b"-->" {
                i += 1;
            }
            i = (i + 3).min(len);
            continue;
        }
        if i + 1 < len && bytes[i + 1] == b'/' {
            let start = i + 2;
            let mut end = start;
            while end < len && !bytes[end].is_ascii_whitespace() && bytes[end] != b'>' {
                end += 1;
            }
            let close_tag = &html[start..end];
            if let Some(pos) = open_tags
                .iter()
                .rposition(|(name, _)| name.eq_ignore_ascii_case(close_tag))
            {
                for (_, cls) in open_tags.drain(pos..) {
                    if cls != 0 {
                        open_mask &= !(1u8 << cls);
                    }
                }
            }
            while end < len && bytes[end] != b'>' {
                end += 1;
            }
            i = (end + 1).min(len);
            continue;
        }
        let start = i + 1;
        if start >= len || !bytes[start].is_ascii_alphabetic() {
            i += 1;
            continue;
        }
        let mut end = start;
        while end < len
            && !bytes[end].is_ascii_whitespace()
            && bytes[end] != b'>'
            && bytes[end] != b'/'
        {
            end += 1;
        }
        let tag = &html[start..end];
        if tag.eq_ignore_ascii_case("svg")
            || tag.eq_ignore_ascii_case("math")
            || tag.eq_ignore_ascii_case("template")
            || tag.eq_ignore_ascii_case("noscript")
            || tag.eq_ignore_ascii_case("script")
            || tag.eq_ignore_ascii_case("style")
            || tag.eq_ignore_ascii_case("textarea")
            || tag.eq_ignore_ascii_case("title")
            || tag.eq_ignore_ascii_case("table")
            || tag.eq_ignore_ascii_case("p")
            || tag.eq_ignore_ascii_case("select")
            || tag.eq_ignore_ascii_case("optgroup")
            || tag.eq_ignore_ascii_case("option")
            || tag.eq_ignore_ascii_case("colgroup")
            || tag.eq_ignore_ascii_case("rb")
            || tag.eq_ignore_ascii_case("rt")
            || tag.eq_ignore_ascii_case("rtc")
            || tag.eq_ignore_ascii_case("rp")
            || tag.eq_ignore_ascii_case("outlet")
        {
            return false;
        }
        let cls = auto_close_class(tag);
        if cls != 0 && (open_mask & (1u8 << cls)) != 0 {
            return false;
        }
        start_tags += 1;
        let mut cursor = end;
        let mut quote: Option<u8> = None;
        let mut last_non_ws = 0u8;
        while cursor < len {
            let b = bytes[cursor];
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                }
            } else if b == b'"' || b == b'\'' {
                quote = Some(b);
                last_non_ws = b;
            } else if b == b'>' {
                if last_non_ws == b'/' && !is_html_void_tag(tag) {
                    return false;
                }
                cursor += 1;
                break;
            } else if !b.is_ascii_whitespace() {
                last_non_ws = b;
            }
            cursor += 1;
        }
        if !is_html_void_tag(tag) {
            if cls != 0 {
                open_mask |= 1u8 << cls;
            }
            open_tags.push((tag, cls));
        }
        i = cursor;
    }
    start_tags == layout.len() - 1
}

const CLIENT_UNSUPPORTED_HELP: &str =
    "help: Omit --emit-js-client / emitJsClient and use the standard @microsoft/webui-framework browser runtime for this template.";

#[cold]
#[inline(never)]
pub(crate) fn unsupported_client_feature(msg: String) -> CodegenError {
    CodegenError::UnsupportedFeature(format!("{msg}\n{CLIENT_UNSUPPORTED_HELP}"))
}

/// Parse one component's `template_json` string into a validated [`ComponentMeta`].
pub(crate) fn parse_component_meta(tag: &str, json: &str) -> Result<ComponentMeta, CodegenError> {
    let value: Value = serde_json::from_str(json).map_err(|err| {
        CodegenError::InvalidProtocol(format!("invalid template_json for <{tag}>: {err}"))
    })?;
    let obj = value.as_object().ok_or_else(|| {
        CodegenError::InvalidProtocol(format!("template_json for <{tag}> must be an object"))
    })?;

    let version = obj.get("v").and_then(Value::as_u64).unwrap_or(0);
    if version != TEMPLATE_META_VERSION {
        return Err(CodegenError::InvalidProtocol(format!(
            "unsupported template_json version {version} for <{tag}> (expected {TEMPLATE_META_VERSION})"
        )));
    }

    if obj
        .get("lp")
        .and_then(Value::as_object)
        .is_some_and(|m| !m.is_empty())
    {
        return Err(unsupported_client_feature(format!(
            "component <{tag}> uses lazy <if> packs (`lp`), which are not yet supported by AOT client codegen"
        )));
    }

    let root = parse_block(tag, "root", obj)?;

    let mut blocks = Vec::new();
    if let Some(arr) = obj.get("b").and_then(Value::as_array) {
        blocks.reserve(arr.len());
        for (i, item) in arr.iter().enumerate() {
            let bobj = item.as_object().ok_or_else(|| {
                CodegenError::InvalidProtocol(format!(
                    "block b[{i}] for <{tag}> must be a JSON object"
                ))
            })?;
            blocks.push(parse_block(tag, &format!("b[{i}]"), bobj)?);
        }
    }

    let paths = parse_path_table(tag, obj.get("p"))?;
    let root_events = parse_root_events(tag, obj.get("re"))?;
    let template_roots = parse_string_vec(tag, "tr", obj.get("tr"))?;
    let template_attrs = obj
        .get("ta")
        .map(|v| parse_string_vec(tag, "ta", Some(v)))
        .transpose()?;

    let descendant_state = match obj.get("ds") {
        None => DescendantState::None,
        Some(Value::Number(n)) if n.as_u64() == Some(1) => DescendantState::All,
        Some(Value::Array(arr)) => DescendantState::Keys(parse_string_array(tag, "ds", arr)?),
        Some(_) => {
            return Err(CodegenError::InvalidProtocol(format!(
                "invalid `ds` field for <{tag}>"
            )));
        }
    };

    let shadow = match obj.get("sd") {
        None => ShadowDomConfig::None,
        Some(Value::Number(n)) if n.as_u64() == Some(1) => ShadowDomConfig::Open,
        Some(v @ Value::Object(_)) => ShadowDomConfig::Init(v.clone()),
        Some(_) => {
            return Err(CodegenError::InvalidProtocol(format!(
                "invalid `sd` field for <{tag}>"
            )));
        }
    };

    let static_host = match obj.get("th") {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_u64() == Some(1),
        _ => false,
    };

    let work_policy = match obj.get("wp") {
        None => None,
        Some(v) => {
            let raw = v
                .as_u64()
                .and_then(|n| u8::try_from(n).ok())
                .ok_or_else(|| {
                    CodegenError::InvalidProtocol(format!(
                        "invalid `wp` work policy for <{tag}>: expected u8 integer"
                    ))
                })?;
            Some(raw)
        }
    };

    if let Some(wp) = work_policy.filter(|&w| w != 0) {
        return Err(unsupported_client_feature(format!(
            "component <{tag}> uses deferred hydration/render work policy (`wp: {wp}`), which is not yet supported by AOT client codegen"
        )));
    }

    validate_block_refs(tag, "root", &root, blocks.len())?;
    for (bi, block) in blocks.iter().enumerate() {
        validate_block_refs(tag, &format!("b[{bi}]"), block, blocks.len())?;
    }
    validate_cond_cycles(tag, &blocks)?;

    Ok(ComponentMeta {
        root,
        blocks,
        paths,
        root_events,
        template_roots,
        template_attrs,
        descendant_state,
        shadow,
        static_host,
        work_policy,
    })
}

fn validate_cond_cycles(tag: &str, blocks: &[BlockMeta]) -> Result<(), CodegenError> {
    let n = blocks.len();
    // 0 = unvisited, 1 = on current DFS stack, 2 = fully checked (acyclic).
    let mut color = vec![0u8; n];
    let mut stack: Vec<(usize, usize)> = Vec::new();
    for start in 0..n {
        if color[start] != 0 {
            continue;
        }
        color[start] = 1;
        stack.push((start, 0));
        while let Some((bi, next_edge)) = stack.last_mut() {
            let cur = *bi;
            if *next_edge < blocks[cur].conds.len() {
                let target = blocks[cur].conds[*next_edge].block_index;
                *next_edge += 1;
                if target < n {
                    if color[target] == 1 {
                        return Err(CodegenError::InvalidProtocol(format!(
                            "cyclic conditional block reference involving b[{target}] in <{tag}>"
                        )));
                    }
                    if color[target] == 0 {
                        color[target] = 1;
                        stack.push((target, 0));
                    }
                }
            } else {
                color[cur] = 2;
                stack.pop();
            }
        }
    }
    Ok(())
}

fn validate_block_refs(
    tag: &str,
    label: &str,
    block: &BlockMeta,
    block_count: usize,
) -> Result<(), CodegenError> {
    if !block.layout.is_empty() {
        let max_el = block.layout.len();
        let check_el = |idx: usize, kind: &str| -> Result<(), CodegenError> {
            if idx >= max_el {
                return Err(CodegenError::InvalidProtocol(format!(
                    "{kind} element ordinal {idx} out of bounds ({max_el}) in <{tag}> ({label})"
                )));
            }
            Ok(())
        };
        for tx in &block.texts {
            check_el(tx.slot.parent, "text")?;
        }
        for g in &block.attr_groups {
            check_el(g.target, "attr group")?;
        }
        for c in &block.conds {
            check_el(c.slot.parent, "cond")?;
        }
        for r in &block.repeats {
            check_el(r.slot.parent, "repeat")?;
        }
        for &(_, target) in &block.refs {
            check_el(target, "ref")?;
        }
        for eg in &block.events {
            for b in &eg.bindings {
                check_el(b.target, "event")?;
            }
        }
    }
    for c in &block.conds {
        if c.block_index >= block_count {
            return Err(CodegenError::InvalidProtocol(format!(
                "cond block_index {} out of bounds ({block_count}) in <{tag}> ({label})",
                c.block_index
            )));
        }
    }
    for r in &block.repeats {
        if r.block_index >= block_count {
            return Err(CodegenError::InvalidProtocol(format!(
                "repeat block_index {} out of bounds ({block_count}) in <{tag}> ({label})",
                r.block_index
            )));
        }
    }
    for g in &block.attr_groups {
        if g.start.saturating_add(g.count) > block.attrs.len() {
            return Err(CodegenError::InvalidProtocol(format!(
                "attr group range {}..{} exceeds attrs len {} in <{tag}> ({label})",
                g.start,
                g.start.saturating_add(g.count),
                block.attrs.len()
            )));
        }
    }
    if let Some(bp) = &block.blueprint {
        let slot_count = bp.ops.len() + 1;
        if bp.tx_s.len() != bp.tk.len()
            || bp.tx_s.len() != block.texts.len()
            || bp.a_s.len() != bp.ak.len()
            || bp.a_s.len() != bp.am.len()
            || bp.a_s.len() != block.attrs.len()
        {
            return Err(CodegenError::InvalidProtocol(format!(
                "mismatched blueprint tuple lengths in <{tag}> ({label})"
            )));
        }
        for (i, &op) in bp.ops.iter().enumerate() {
            let src = if op < 0 { !op } else { op };
            if src < 0 || usize::try_from(src).map_or(true, |s| s > i) {
                return Err(CodegenError::InvalidProtocol(format!(
                    "invalid blueprint nav op {op} at step {i} in <{tag}> ({label})"
                )));
            }
        }
        if bp.tx_s.iter().any(|&s| s >= slot_count) || bp.a_s.iter().any(|&s| s >= slot_count) {
            return Err(CodegenError::InvalidProtocol(format!(
                "blueprint slot index out of bounds in <{tag}> ({label})"
            )));
        }
    }
    let direct_limit = block
        .texts
        .len()
        .saturating_add(block.attrs.len())
        .saturating_add(block.conds.len().saturating_mul(2))
        .saturating_add(block.repeats.len());
    let descent_limit = block.conds.len().saturating_add(block.repeats.len());
    for (root_key, slots) in &block.deps {
        for &slot in slots {
            if slot < 0 {
                let k = usize::try_from(!slot).unwrap_or(usize::MAX);
                if k >= descent_limit {
                    return Err(CodegenError::InvalidProtocol(format!(
                        "dp[{root_key}] descent slot {slot} out of bounds ({descent_limit}) in <{tag}> ({label})"
                    )));
                }
            } else {
                let s = usize::try_from(slot).unwrap_or(usize::MAX);
                if s >= direct_limit {
                    return Err(CodegenError::InvalidProtocol(format!(
                        "dp[{root_key}] direct slot {slot} out of bounds ({direct_limit}) in <{tag}> ({label})"
                    )));
                }
            }
        }
    }
    Ok(())
}

fn parse_block(
    tag: &str,
    label: &str,
    obj: &serde_json::Map<String, Value>,
) -> Result<BlockMeta, CodegenError> {
    if obj
        .get("vp")
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty())
    {
        return Err(unsupported_client_feature(format!(
            "component <{tag}> ({label}) uses virtualized <for> (`vp`), which is not yet supported by AOT client codegen"
        )));
    }
    if obj.get("f").is_some() {
        return Err(unsupported_client_feature(format!(
            "component <{tag}> ({label}) references an external lazy fragment (`f`), which is not yet supported by AOT client codegen"
        )));
    }

    let html = obj
        .get("h")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CodegenError::InvalidProtocol(format!("missing `h` string in <{tag}> ({label})"))
        })?
        .to_owned();

    let layout = parse_usize_vec(tag, label, "l", obj.get("l"))?;
    if !layout.is_empty()
        && (layout.iter().any(|&shape| shape > 0x7FFF_FFFF)
            || LayoutTree::from_ssr_layout(&layout).is_none())
    {
        return Err(CodegenError::InvalidProtocol(format!(
            "invalid or incomplete SSR layout `l` in <{tag}> ({label})"
        )));
    }
    let refs = parse_refs(tag, label, obj.get("rf"))?;
    let texts = parse_texts(tag, label, obj.get("tx"))?;
    let attrs = parse_attrs(tag, label, obj.get("a"))?;
    let attr_groups = parse_attr_groups(tag, label, obj.get("ag"))?;
    let conds = parse_conds(tag, label, obj.get("c"))?;
    let repeats = parse_repeats(tag, label, obj.get("r"))?;
    let events = parse_event_groups(tag, label, obj.get("eg"))?;
    let deps = parse_deps(tag, label, obj.get("dp"))?;
    let has_form_controls = obj.get("fc").and_then(Value::as_u64) == Some(1);
    let skip_mode = obj
        .get("fs")
        .and_then(Value::as_u64)
        .and_then(|v| u8::try_from(v).ok())
        .unwrap_or(0);
    let blueprint = obj
        .get("bp")
        .map(|v| parse_blueprint(tag, label, v))
        .transpose()?;

    Ok(BlockMeta {
        html,
        layout,
        refs,
        texts,
        attrs,
        attr_groups,
        conds,
        repeats,
        events,
        deps,
        has_form_controls,
        skip_mode,
        blueprint,
    })
}

fn as_usize(v: &Value, ctx: &str) -> Result<usize, CodegenError> {
    let raw = v.as_u64().ok_or_else(|| {
        CodegenError::InvalidProtocol(format!("expected non-negative integer in {ctx}"))
    })?;
    usize::try_from(raw)
        .map_err(|_| CodegenError::InvalidProtocol(format!("integer overflow in {ctx}")))
}

fn as_isize(v: &Value, ctx: &str) -> Result<isize, CodegenError> {
    let raw = v.as_i64().ok_or_else(|| {
        CodegenError::InvalidProtocol(format!("expected signed integer in {ctx}"))
    })?;
    isize::try_from(raw)
        .map_err(|_| CodegenError::InvalidProtocol(format!("integer overflow in {ctx}")))
}

fn parse_usize_vec(
    tag: &str,
    label: &str,
    field: &str,
    val: Option<&Value>,
) -> Result<Vec<usize>, CodegenError> {
    let Some(val) = val else {
        return Ok(Vec::new());
    };
    let arr = val.as_array().ok_or_else(|| {
        CodegenError::InvalidProtocol(format!("expected array for `{field}` in <{tag}> ({label})"))
    })?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        out.push(as_usize(item, field)?);
    }
    Ok(out)
}

fn parse_string_vec(
    tag: &str,
    field: &str,
    val: Option<&Value>,
) -> Result<Vec<String>, CodegenError> {
    let Some(val) = val else {
        return Ok(Vec::new());
    };
    let arr = val.as_array().ok_or_else(|| {
        CodegenError::InvalidProtocol(format!("expected array for `{field}` in <{tag}>"))
    })?;
    parse_string_array(tag, field, arr)
}

fn parse_string_array(tag: &str, field: &str, arr: &[Value]) -> Result<Vec<String>, CodegenError> {
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item.as_str().ok_or_else(|| {
            CodegenError::InvalidProtocol(format!(
                "expected string element in `{field}` for <{tag}>"
            ))
        })?;
        out.push(s.to_owned());
    }
    Ok(out)
}

fn parse_path_table(tag: &str, val: Option<&Value>) -> Result<Vec<PathSpec>, CodegenError> {
    let Some(val) = val else {
        return Ok(Vec::new());
    };
    let arr = val.as_array().ok_or_else(|| {
        CodegenError::InvalidProtocol(format!("expected array for `p` in <{tag}>"))
    })?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        match item {
            Value::String(s) => out.push(PathSpec::Single(s.clone())),
            Value::Array(segs) => out.push(PathSpec::Multi(parse_string_array(tag, "p[]", segs)?)),
            _ => {
                return Err(CodegenError::InvalidProtocol(format!(
                    "invalid path entry in `p` for <{tag}>"
                )));
            }
        }
    }
    Ok(out)
}

const MAX_SLOT_ORDER: usize = 0x3FFF_FFFE;

fn parse_slot(val: &Value, ctx: &str) -> Result<TemplateSlot, CodegenError> {
    let arr = val
        .as_array()
        .ok_or_else(|| CodegenError::InvalidProtocol(format!("expected slot array in {ctx}")))?;
    if arr.len() < 2 {
        return Err(CodegenError::InvalidProtocol(format!(
            "slot tuple too short in {ctx}"
        )));
    }
    let order = arr
        .get(2)
        .map(|v| as_usize(v, ctx))
        .transpose()?
        .unwrap_or(0);
    if order > MAX_SLOT_ORDER {
        return Err(CodegenError::InvalidProtocol(format!(
            "slot order {order} exceeds maximum {MAX_SLOT_ORDER} in {ctx}"
        )));
    }
    Ok(TemplateSlot {
        parent: as_usize(&arr[0], ctx)?,
        before: as_usize(&arr[1], ctx)?,
        order,
    })
}

fn parse_parts(val: &Value, ctx: &str) -> Result<Vec<AttrPart>, CodegenError> {
    let arr = val
        .as_array()
        .ok_or_else(|| CodegenError::InvalidProtocol(format!("expected parts array in {ctx}")))?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        match item {
            Value::String(s) => out.push(AttrPart::Static(s.clone())),
            Value::Number(_) => out.push(AttrPart::Path(as_usize(item, ctx)?)),
            _ => {
                return Err(CodegenError::InvalidProtocol(format!(
                    "invalid part entry in {ctx}"
                )));
            }
        }
    }
    Ok(out)
}

fn parse_condition(val: &Value, ctx: &str) -> Result<PlannedCond, CodegenError> {
    let arr = val.as_array().ok_or_else(|| {
        CodegenError::InvalidProtocol(format!("expected condition tuple in {ctx}"))
    })?;
    if arr.len() < 2 {
        return Err(CodegenError::InvalidProtocol(format!(
            "condition tuple too short in {ctx}"
        )));
    }
    let plan_arr = arr[0].as_array().ok_or_else(|| {
        CodegenError::InvalidProtocol(format!("expected condition plan array in {ctx}"))
    })?;
    let mut plan = Vec::with_capacity(plan_arr.len());
    for item in plan_arr {
        match item {
            Value::Bool(b) => plan.push(PlanAtom::Bool(*b)),
            Value::String(s) => plan.push(PlanAtom::Str(s.clone())),
            Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    plan.push(PlanAtom::Int(i));
                } else if let Some(f) = n.as_f64() {
                    plan.push(PlanAtom::Float(f));
                } else {
                    return Err(CodegenError::InvalidProtocol(format!(
                        "non-finite number in condition plan in {ctx}"
                    )));
                }
            }
            _ => {
                return Err(CodegenError::InvalidProtocol(format!(
                    "invalid atom in condition plan in {ctx}"
                )));
            }
        }
    }
    let paths_arr = arr[1].as_array().ok_or_else(|| {
        CodegenError::InvalidProtocol(format!("expected condition paths array in {ctx}"))
    })?;
    let mut paths = Vec::with_capacity(paths_arr.len());
    for item in paths_arr {
        paths.push(as_usize(item, ctx)?);
    }
    Ok(PlannedCond { plan, paths })
}

fn parse_refs(
    tag: &str,
    label: &str,
    val: Option<&Value>,
) -> Result<Vec<(String, usize)>, CodegenError> {
    let Some(val) = val else {
        return Ok(Vec::new());
    };
    let arr = val.as_array().ok_or_else(|| {
        CodegenError::InvalidProtocol(format!("expected `rf` array in <{tag}> ({label})"))
    })?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let pair = item.as_array().ok_or_else(|| {
            CodegenError::InvalidProtocol(format!("expected ref pair in <{tag}> ({label})"))
        })?;
        if pair.len() < 2 {
            return Err(CodegenError::InvalidProtocol(format!(
                "ref pair too short in <{tag}> ({label})"
            )));
        }
        let name = pair[0].as_str().ok_or_else(|| {
            CodegenError::InvalidProtocol(format!("ref name must be string in <{tag}> ({label})"))
        })?;
        out.push((name.to_owned(), as_usize(&pair[1], "rf")?));
    }
    Ok(out)
}

fn parse_texts(
    tag: &str,
    label: &str,
    val: Option<&Value>,
) -> Result<Vec<TextRunMeta>, CodegenError> {
    let Some(val) = val else {
        return Ok(Vec::new());
    };
    let arr = val.as_array().ok_or_else(|| {
        CodegenError::InvalidProtocol(format!("expected `tx` array in <{tag}> ({label})"))
    })?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let tuple = item.as_array().ok_or_else(|| {
            CodegenError::InvalidProtocol(format!("expected text run tuple in <{tag}> ({label})"))
        })?;
        if tuple.len() < 2 {
            return Err(CodegenError::InvalidProtocol(format!(
                "text run tuple too short in <{tag}> ({label})"
            )));
        }
        let slot = parse_slot(&tuple[0], "tx.slot")?;
        let parts = parse_parts(&tuple[1], "tx.parts")?;
        let raw = tuple.get(2).and_then(Value::as_u64) == Some(1);
        let static_successor = tuple
            .get(3)
            .map(|v| as_usize(v, "tx.successor"))
            .transpose()?
            .unwrap_or(0);
        out.push(TextRunMeta {
            slot,
            parts,
            raw,
            static_successor,
        });
    }
    Ok(out)
}

fn parse_attrs(
    tag: &str,
    label: &str,
    val: Option<&Value>,
) -> Result<Vec<AttrBindingMeta>, CodegenError> {
    let Some(val) = val else {
        return Ok(Vec::new());
    };
    let arr = val.as_array().ok_or_else(|| {
        CodegenError::InvalidProtocol(format!("expected `a` array in <{tag}> ({label})"))
    })?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let tuple = item.as_array().ok_or_else(|| {
            CodegenError::InvalidProtocol(format!("expected attr tuple in <{tag}> ({label})"))
        })?;
        if tuple.len() < 3 {
            return Err(CodegenError::InvalidProtocol(format!(
                "attr tuple too short in <{tag}> ({label})"
            )));
        }
        let name = tuple[0]
            .as_str()
            .ok_or_else(|| {
                CodegenError::InvalidProtocol(format!(
                    "attr name must be string in <{tag}> ({label})"
                ))
            })?
            .to_owned();
        let kind_u64 = tuple[1].as_u64().ok_or_else(|| {
            CodegenError::InvalidProtocol(format!("attr kind must be integer in <{tag}> ({label})"))
        })?;
        let kind = u8::try_from(kind_u64).map_err(|_| {
            CodegenError::InvalidProtocol(format!("attr kind out of range in <{tag}> ({label})"))
        })?;
        let operand = match kind {
            0 | 1 | 4 => AttrOperand::Path(as_usize(&tuple[2], "a.path")?),
            2 | 5 | 6 => AttrOperand::Condition(parse_condition(&tuple[2], "a.cond")?),
            3 => AttrOperand::Parts(parse_parts(&tuple[2], "a.parts")?),
            _ => {
                return Err(CodegenError::InvalidProtocol(format!(
                    "unknown attr kind {kind} in <{tag}> ({label})"
                )));
            }
        };
        out.push(AttrBindingMeta {
            name,
            kind,
            operand,
        });
    }
    Ok(out)
}

fn parse_attr_groups(
    tag: &str,
    label: &str,
    val: Option<&Value>,
) -> Result<Vec<AttrGroupMeta>, CodegenError> {
    let Some(val) = val else {
        return Ok(Vec::new());
    };
    let arr = val.as_array().ok_or_else(|| {
        CodegenError::InvalidProtocol(format!("expected `ag` array in <{tag}> ({label})"))
    })?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let tuple = item.as_array().ok_or_else(|| {
            CodegenError::InvalidProtocol(format!("expected `ag` tuple in <{tag}> ({label})"))
        })?;
        if tuple.len() < 3 {
            return Err(CodegenError::InvalidProtocol(format!(
                "`ag` tuple too short in <{tag}> ({label})"
            )));
        }
        out.push(AttrGroupMeta {
            target: as_usize(&tuple[0], "ag.target")?,
            start: as_usize(&tuple[1], "ag.start")?,
            count: as_usize(&tuple[2], "ag.count")?,
        });
    }
    Ok(out)
}

fn parse_conds(tag: &str, label: &str, val: Option<&Value>) -> Result<Vec<CondMeta>, CodegenError> {
    let Some(val) = val else {
        return Ok(Vec::new());
    };
    let arr = val.as_array().ok_or_else(|| {
        CodegenError::InvalidProtocol(format!("expected `c` array in <{tag}> ({label})"))
    })?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let tuple = item.as_array().ok_or_else(|| {
            CodegenError::InvalidProtocol(format!("expected `c` tuple in <{tag}> ({label})"))
        })?;
        if tuple.len() < 3 {
            return Err(CodegenError::InvalidProtocol(format!(
                "`c` tuple too short in <{tag}> ({label})"
            )));
        }
        if tuple[1].is_string() {
            return Err(unsupported_client_feature(format!(
                "component <{tag}> ({label}) uses lazy <if> region, which is not yet supported by AOT client codegen"
            )));
        }
        out.push(CondMeta {
            cond: parse_condition(&tuple[0], "c.cond")?,
            block_index: as_usize(&tuple[1], "c.blockIndex")?,
            slot: parse_slot(&tuple[2], "c.slot")?,
        });
    }
    Ok(out)
}

fn parse_repeats(
    tag: &str,
    label: &str,
    val: Option<&Value>,
) -> Result<Vec<RepeatMeta>, CodegenError> {
    let Some(val) = val else {
        return Ok(Vec::new());
    };
    let arr = val.as_array().ok_or_else(|| {
        CodegenError::InvalidProtocol(format!("expected `r` array in <{tag}> ({label})"))
    })?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let tuple = item.as_array().ok_or_else(|| {
            CodegenError::InvalidProtocol(format!("expected `r` tuple in <{tag}> ({label})"))
        })?;
        if tuple.len() < 4 {
            return Err(CodegenError::InvalidProtocol(format!(
                "`r` tuple too short in <{tag}> ({label})"
            )));
        }
        let item_var = tuple[1]
            .as_str()
            .ok_or_else(|| {
                CodegenError::InvalidProtocol(format!(
                    "repeat itemVar must be string in <{tag}> ({label})"
                ))
            })?
            .to_owned();
        let key_path = tuple
            .get(4)
            .filter(|v| !v.is_null())
            .map(|v| as_usize(v, "r.keyPath"))
            .transpose()?;
        out.push(RepeatMeta {
            collection: as_usize(&tuple[0], "r.collection")?,
            item_var,
            block_index: as_usize(&tuple[2], "r.blockIndex")?,
            slot: parse_slot(&tuple[3], "r.slot")?,
            key_path,
        });
    }
    Ok(out)
}

fn parse_event_args(val: &Value, ctx: &str) -> Result<Vec<EventArg>, CodegenError> {
    let arr = val.as_array().ok_or_else(|| {
        CodegenError::InvalidProtocol(format!("expected event args array in {ctx}"))
    })?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let tuple = item.as_array().ok_or_else(|| {
            CodegenError::InvalidProtocol(format!("expected event arg tuple in {ctx}"))
        })?;
        let kind = tuple.first().and_then(Value::as_str).ok_or_else(|| {
            CodegenError::InvalidProtocol(format!("missing event arg tag in {ctx}"))
        })?;
        match kind {
            "e" => out.push(EventArg::Event),
            "z" => out.push(EventArg::Null),
            "p" => {
                let path = tuple.get(1).and_then(Value::as_str).ok_or_else(|| {
                    CodegenError::InvalidProtocol(format!("expected path string in {ctx}"))
                })?;
                out.push(EventArg::Path(path.to_owned()));
            }
            "s" => {
                let text = tuple.get(1).and_then(Value::as_str).ok_or_else(|| {
                    CodegenError::InvalidProtocol(format!("expected string arg in {ctx}"))
                })?;
                out.push(EventArg::Str(text.to_owned()));
            }
            "n" => {
                let num = tuple.get(1).and_then(Value::as_f64).ok_or_else(|| {
                    CodegenError::InvalidProtocol(format!("expected number arg in {ctx}"))
                })?;
                out.push(EventArg::Num(num));
            }
            "b" => {
                let b = tuple.get(1).and_then(Value::as_u64).unwrap_or(0) != 0;
                out.push(EventArg::Bool(b));
            }
            other => {
                return Err(CodegenError::InvalidProtocol(format!(
                    "unknown event arg kind `{other}` in {ctx}"
                )));
            }
        }
    }
    Ok(out)
}

fn parse_event_groups(
    tag: &str,
    label: &str,
    val: Option<&Value>,
) -> Result<Vec<EventGroupMeta>, CodegenError> {
    let Some(val) = val else {
        return Ok(Vec::new());
    };
    let arr = val.as_array().ok_or_else(|| {
        CodegenError::InvalidProtocol(format!("expected `eg` array in <{tag}> ({label})"))
    })?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let tuple = item.as_array().ok_or_else(|| {
            CodegenError::InvalidProtocol(format!("expected `eg` tuple in <{tag}> ({label})"))
        })?;
        if tuple.len() < 2 {
            return Err(CodegenError::InvalidProtocol(format!(
                "`eg` tuple too short in <{tag}> ({label})"
            )));
        }
        let name = tuple[0]
            .as_str()
            .ok_or_else(|| {
                CodegenError::InvalidProtocol(format!(
                    "event name must be string in <{tag}> ({label})"
                ))
            })?
            .to_owned();
        let bind_arr = tuple[1].as_array().ok_or_else(|| {
            CodegenError::InvalidProtocol(format!(
                "event bindings must be array in <{tag}> ({label})"
            ))
        })?;
        let mut bindings = Vec::with_capacity(bind_arr.len());
        for b in bind_arr {
            let bt = b.as_array().ok_or_else(|| {
                CodegenError::InvalidProtocol(format!(
                    "event binding must be tuple in <{tag}> ({label})"
                ))
            })?;
            if bt.len() < 3 {
                return Err(CodegenError::InvalidProtocol(format!(
                    "event binding tuple too short in <{tag}> ({label})"
                )));
            }
            let handler = bt[0]
                .as_str()
                .ok_or_else(|| {
                    CodegenError::InvalidProtocol(format!(
                        "event handler must be string in <{tag}> ({label})"
                    ))
                })?
                .to_owned();
            let args = parse_event_args(&bt[1], "eg.args")?;
            let target = as_usize(&bt[2], "eg.target")?;
            bindings.push(EventBindingMeta {
                handler,
                args,
                target,
            });
        }
        let flags = tuple
            .get(2)
            .and_then(Value::as_u64)
            .and_then(|v| u8::try_from(v).ok())
            .unwrap_or(0);
        out.push(EventGroupMeta {
            name,
            bindings,
            flags,
        });
    }
    Ok(out)
}

fn parse_root_events(tag: &str, val: Option<&Value>) -> Result<Vec<RootEventMeta>, CodegenError> {
    let Some(val) = val else {
        return Ok(Vec::new());
    };
    let arr = val
        .as_array()
        .ok_or_else(|| CodegenError::InvalidProtocol(format!("expected `re` array in <{tag}>")))?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let tuple = item.as_array().ok_or_else(|| {
            CodegenError::InvalidProtocol(format!("expected `re` tuple in <{tag}>"))
        })?;
        if tuple.len() < 3 {
            return Err(CodegenError::InvalidProtocol(format!(
                "`re` tuple too short in <{tag}>"
            )));
        }
        let name = tuple[0]
            .as_str()
            .ok_or_else(|| {
                CodegenError::InvalidProtocol(format!("root event name must be string in <{tag}>"))
            })?
            .to_owned();
        let handler = tuple[1]
            .as_str()
            .ok_or_else(|| {
                CodegenError::InvalidProtocol(format!(
                    "root event handler must be string in <{tag}>"
                ))
            })?
            .to_owned();
        let args = parse_event_args(&tuple[2], "re.args")?;
        let flags = tuple
            .get(3)
            .and_then(Value::as_u64)
            .and_then(|v| u8::try_from(v).ok())
            .unwrap_or(0);
        out.push(RootEventMeta {
            name,
            handler,
            args,
            flags,
        });
    }
    Ok(out)
}

fn parse_deps(
    tag: &str,
    label: &str,
    val: Option<&Value>,
) -> Result<BTreeMap<String, Vec<isize>>, CodegenError> {
    let Some(val) = val else {
        return Ok(BTreeMap::new());
    };
    let map = val.as_object().ok_or_else(|| {
        CodegenError::InvalidProtocol(format!("expected `dp` object in <{tag}> ({label})"))
    })?;
    let mut out = BTreeMap::new();
    for (k, v) in map {
        let arr = v.as_array().ok_or_else(|| {
            CodegenError::InvalidProtocol(format!("expected `dp[{k}]` array in <{tag}> ({label})"))
        })?;
        let mut slots = Vec::with_capacity(arr.len());
        for s in arr {
            slots.push(as_isize(s, "dp")?);
        }
        out.insert(k.clone(), slots);
    }
    Ok(out)
}

fn parse_blueprint(tag: &str, label: &str, val: &Value) -> Result<BlueprintMeta, CodegenError> {
    let arr = val.as_array().ok_or_else(|| {
        CodegenError::InvalidProtocol(format!("expected `bp` tuple in <{tag}> ({label})"))
    })?;
    if arr.len() < 6 {
        return Err(CodegenError::InvalidProtocol(format!(
            "`bp` tuple too short in <{tag}> ({label})"
        )));
    }
    let ops_arr = arr[0].as_array().ok_or_else(|| {
        CodegenError::InvalidProtocol(format!("invalid `bp.ops` in <{tag}> ({label})"))
    })?;
    let mut ops = Vec::with_capacity(ops_arr.len());
    for item in ops_arr {
        ops.push(as_isize(item, "bp.ops")?);
    }
    let tx_s = parse_usize_vec(tag, label, "bp.txS", Some(&arr[1]))?;
    let a_s = parse_usize_vec(tag, label, "bp.aS", Some(&arr[2]))?;
    let tk = parse_string_vec(tag, "bp.tk", Some(&arr[3]))?;
    let ak = parse_string_vec(tag, "bp.ak", Some(&arr[4]))?;
    let am_arr = arr[5].as_array().ok_or_else(|| {
        CodegenError::InvalidProtocol(format!("invalid `bp.am` in <{tag}> ({label})"))
    })?;
    let mut am = Vec::with_capacity(am_arr.len());
    for item in am_arr {
        let m = item
            .as_u64()
            .and_then(|v| u8::try_from(v).ok())
            .ok_or_else(|| {
                CodegenError::InvalidProtocol(format!("invalid `bp.am` entry in <{tag}> ({label})"))
            })?;
        am.push(m);
    }
    Ok(BlueprintMeta {
        ops,
        tx_s,
        a_s,
        tk,
        ak,
        am,
    })
}
