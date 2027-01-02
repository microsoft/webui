// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Strongly-typed parser for compiled v8 `TemplateMeta` JSON stored in `WebUIProtocol`,
//! plus iterative static DOM layout analysis for unrolled client slot walks.

use std::collections::{BTreeMap, HashMap};

use serde_json::Value;
use webui_protocol::i18n::{MessageScope, MessageUse, MessageValue, MAX_MESSAGE_ARGS};

use crate::client::layout::LayoutTree;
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

/// Compiled localized message part inside `tx`, template `a`, or static `il`.
#[derive(Debug, Clone)]
pub(crate) struct MessagePart {
    pub(crate) message: MessageUse,
    /// Resolved indices into `ComponentMeta.paths` for each `MessageValue::Path`
    /// operand in order. Empty for static messages and `il` entries.
    pub(crate) path_refs: Vec<usize>,
}

/// Static literal, path-table reference, or localized message inside a text run or template attribute.
#[derive(Debug, Clone)]
pub(crate) enum AttrPart {
    Static(String),
    Path(usize),
    Message(Box<MessagePart>),
}

/// Target of a static pre-clone localized init entry (`il[i][1]`).
#[derive(Debug, Clone)]
pub(crate) enum StaticI18nTarget {
    /// Replace `childNodes[idx].data` on the target element (or fragment when `parent == 0`).
    ChildNode(usize),
    /// Set inert text attribute `name` on the target element.
    Attr(String),
}

/// One static pre-clone localized initialization entry (`il[i]`).
#[derive(Debug, Clone)]
pub(crate) struct StaticI18nInit {
    pub(crate) parent: usize,
    pub(crate) target: StaticI18nTarget,
    pub(crate) parts: Vec<AttrPart>,
}

/// One element in a compiled `ConditionPlan`.
#[derive(Debug, Clone)]
pub(crate) enum PlanAtom {
    Int(i64),
    Uint(u64),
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

impl TextRunMeta {
    fn is_static_label(&self) -> bool {
        let mut localized = false;
        for part in &self.parts {
            match part {
                AttrPart::Static(_) => {}
                AttrPart::Message(mp) if mp.message.is_static() => localized = true,
                _ => return false,
            }
        }
        localized
    }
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

/// Target of a compiled `<if>` or `<for>` block reference:
/// - `Local(idx)`: block inside this module's own `b[idx]`
/// - `Owner(idx)`: owner component's eager `b[idx]` (inside lazy fragments with `"o": owner`)
/// - `External(id)`: another `client_fragments[id]` entry (either a nested `<if lazy>` when
///   `entry == true` or a shared/private eager sub-block like `"owner::b0"` when `entry == false`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BlockRef {
    Local(usize),
    Owner(usize),
    External(String),
}

/// Compiled `<if>` block metadata (`c[i]`).
#[derive(Debug, Clone)]
pub(crate) struct CondMeta {
    pub(crate) cond: PlannedCond,
    pub(crate) target: BlockRef,
    pub(crate) slot: TemplateSlot,
    /// Lazy trigger kind (`1` = intent, `2` = idle, `3` = eager, `4` = demand/default).
    pub(crate) trigger: u8,
}

/// Compiled virtualized `<for>` plan metadata (`vp[i]`).
#[derive(Debug, Clone)]
pub(crate) struct VirtualPlanMeta {
    pub(crate) repeat_index: usize,
    pub(crate) scroll_root_elem: Option<usize>,
    pub(crate) sticky: Option<PlannedCond>,
    pub(crate) raw_json: String,
}

/// Compiled `<for>` block metadata (`r[i]`).
#[derive(Debug, Clone)]
pub(crate) struct RepeatMeta {
    pub(crate) collection: usize,
    pub(crate) item_var: String,
    pub(crate) target: BlockRef,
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

/// Compiled event binding on one target element (or global sentinel:
/// `-2` = `host.ownerDocument`, `-3` = `host.ownerDocument.defaultView`).
#[derive(Debug, Clone)]
pub(crate) struct EventBindingMeta {
    pub(crate) handler: String,
    pub(crate) args: Vec<EventArg>,
    pub(crate) target: isize,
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
    pub(crate) virtual_plans: Vec<VirtualPlanMeta>,
    pub(crate) events: Vec<EventGroupMeta>,
    pub(crate) deps: BTreeMap<String, Vec<isize>>,
    pub(crate) has_form_controls: bool,
    pub(crate) skip_mode: u8,
    pub(crate) blueprint: Option<BlueprintMeta>,
    pub(crate) i18n_inits: Vec<StaticI18nInit>,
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
    pub(crate) fn has_dom_events(&self) -> bool {
        self.events
            .iter()
            .any(|eg| eg.bindings.iter().any(|b| b.target >= 0))
    }

    #[must_use]
    pub(crate) fn has_global_events(&self) -> bool {
        self.events
            .iter()
            .any(|eg| eg.bindings.iter().any(|b| b.target < 0))
    }

    #[must_use]
    pub(crate) fn has_dom_bindings(&self) -> bool {
        !self.texts.is_empty()
            || !self.attrs.is_empty()
            || !self.conds.is_empty()
            || !self.repeats.is_empty()
            || self.has_dom_events()
            || !self.refs.is_empty()
    }

    #[must_use]
    pub(crate) fn is_empty_global_event_block(&self) -> bool {
        is_only_i18n_placeholders(&self.html)
            && self.conds.is_empty()
            && self.repeats.is_empty()
            && self.has_global_events()
            && self.i18n_inits.iter().all(|init| {
                matches!(init.target, StaticI18nTarget::ChildNode(_))
                    && init
                        .parts
                        .iter()
                        .all(|p| !matches!(p, AttrPart::Static(s) if !s.is_empty()))
            })
            && self.texts.iter().all(|t| {
                !t.raw
                    && t.parts
                        .iter()
                        .all(|p| !matches!(p, AttrPart::Static(s) if !s.is_empty()))
            })
    }

    #[must_use]
    pub(crate) fn has_raw_text(&self) -> bool {
        self.texts.iter().any(|t| t.raw)
    }

    // Labels next to raw HTML are separate text runs, not prototype initializers.
    // Remove them before slot allocation. DOM coordinates and negative child
    // descents stay fixed; direct dependencies index texts, then all other slots.
    fn elide_adopted_labels(&mut self) -> Result<(), CodegenError> {
        if !self.texts.iter().any(TextRunMeta::is_static_label) {
            return Ok(());
        }
        let mut shifts = Vec::with_capacity(self.texts.len());
        let mut removed = 0isize;
        self.texts.retain(|run| {
            let elide = run.is_static_label();
            shifts.push((!elide).then_some(removed));
            removed += isize::from(elide);
            !elide
        });
        for slot in self.deps.values_mut().flatten() {
            let Ok(index) = usize::try_from(*slot) else {
                continue;
            };
            *slot -= match shifts.get(index) {
                Some(Some(shift)) => *shift,
                None => removed,
                Some(None) => return Err(CodegenError::InvalidProtocol(format!(
                    "reactive dependency targets static message slot {index}; rebuild the application"
                ))),
            };
        }
        Ok(())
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
    pub(crate) owner: Option<String>,
    pub(crate) i18n: MessageScope,
    pub(crate) has_message_updates: bool,
}

impl ComponentMeta {
    /// Assign deterministic message slots to all emitted client `MessageUse`
    /// sites in this component (or lazy fragment), suppressing root `il`
    /// entries and constant-only root `tx` runs when `ssr_only_html` is true
    /// (elided SSR-only root HTML).
    pub(crate) fn assign_messages(&mut self, ssr_only_html: bool) -> Result<(), CodegenError> {
        if ssr_only_html {
            self.root.elide_adopted_labels()?;
        }
        let mut uses: Vec<&mut MessageUse> = Vec::new();
        collect_block_message_uses(&mut self.root, !ssr_only_html, &mut uses);
        for block in &mut self.blocks {
            collect_block_message_uses(block, true, &mut uses);
        }
        self.has_message_updates = uses.iter().any(|site| !site.is_static());
        self.i18n = MessageScope::assign(uses)?;
        Ok(())
    }
}

fn collect_parts_message_uses<'a>(parts: &'a mut [AttrPart], out: &mut Vec<&'a mut MessageUse>) {
    for part in parts {
        if let AttrPart::Message(mp) = part {
            out.push(&mut mp.message);
        }
    }
}

fn collect_block_message_uses<'a>(
    block: &'a mut BlockMeta,
    include_inits: bool,
    out: &mut Vec<&'a mut MessageUse>,
) {
    if include_inits {
        for init in &mut block.i18n_inits {
            collect_parts_message_uses(&mut init.parts, out);
        }
    }
    for tx in &mut block.texts {
        collect_parts_message_uses(&mut tx.parts, out);
    }
    for attr in &mut block.attrs {
        if let AttrOperand::Parts(parts) = &mut attr.operand {
            collect_parts_message_uses(parts, out);
        }
    }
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

    let owner = obj
        .get("o")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let is_lazy_fragment = owner.is_some();

    let mut root = parse_block(tag, "root", obj, is_lazy_fragment)?;

    let mut blocks = Vec::new();
    if let Some(arr) = obj.get("b").and_then(Value::as_array) {
        blocks.reserve(arr.len());
        for (i, item) in arr.iter().enumerate() {
            let bobj = item.as_object().ok_or_else(|| {
                CodegenError::InvalidProtocol(format!(
                    "block b[{i}] for <{tag}> must be a JSON object"
                ))
            })?;
            blocks.push(parse_block(
                tag,
                &format!("b[{i}]"),
                bobj,
                is_lazy_fragment,
            )?);
        }
    }

    let mut paths = parse_path_table(tag, obj.get("p"))?;
    resolve_component_message_paths(tag, &mut root, &mut blocks, &mut paths)?;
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

    if let Some(wp) = work_policy.filter(|&w| w > 4) {
        return Err(CodegenError::InvalidProtocol(format!(
            "unsupported `wp` work policy value `{wp}` for <{tag}>: expected 0..=4"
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
        owner,
        i18n: MessageScope::default(),
        has_message_updates: false,
    })
}

fn path_spec_key(spec: &PathSpec) -> String {
    match spec {
        PathSpec::Single(s) => s.clone(),
        PathSpec::Multi(segs) => segs.join("."),
    }
}

fn path_spec_from_raw(raw: &str) -> PathSpec {
    if raw.contains('.') {
        PathSpec::Multi(raw.split('.').map(str::to_owned).collect())
    } else {
        PathSpec::Single(raw.to_owned())
    }
}

fn block_has_dynamic_message(block: &BlockMeta) -> bool {
    let parts_have = |parts: &[AttrPart]| {
        parts
            .iter()
            .any(|p| matches!(p, AttrPart::Message(mp) if !mp.message.is_static()))
    };
    block.texts.iter().any(|t| parts_have(&t.parts))
        || block.attrs.iter().any(|a| match &a.operand {
            AttrOperand::Parts(parts) => parts_have(parts),
            _ => false,
        })
}

fn resolve_parts_message_paths(
    tag: &str,
    parts: &mut [AttrPart],
    paths: &mut Vec<PathSpec>,
    index: &mut HashMap<String, usize>,
) -> Result<(), CodegenError> {
    for part in parts {
        let AttrPart::Message(mp) = part else {
            continue;
        };
        mp.path_refs.clear();
        for arg in &mp.message.args {
            let MessageValue::Path(raw) = &arg.value else {
                continue;
            };
            if raw.is_empty() {
                return Err(CodegenError::InvalidProtocol(format!(
                    "empty path argument in message `{}` for <{tag}>",
                    mp.message.key
                )));
            }
            let idx = if let Some(&existing) = index.get(raw.as_str()) {
                existing
            } else {
                let next = paths.len();
                paths.push(path_spec_from_raw(raw));
                index.insert(raw.clone(), next);
                next
            };
            mp.path_refs.push(idx);
        }
    }
    Ok(())
}

fn resolve_block_message_paths(
    tag: &str,
    block: &mut BlockMeta,
    paths: &mut Vec<PathSpec>,
    index: &mut HashMap<String, usize>,
) -> Result<(), CodegenError> {
    for tx in &mut block.texts {
        resolve_parts_message_paths(tag, &mut tx.parts, paths, index)?;
    }
    for attr in &mut block.attrs {
        if let AttrOperand::Parts(parts) = &mut attr.operand {
            resolve_parts_message_paths(tag, parts, paths, index)?;
        }
    }
    Ok(())
}

fn resolve_component_message_paths(
    tag: &str,
    root: &mut BlockMeta,
    blocks: &mut [BlockMeta],
    paths: &mut Vec<PathSpec>,
) -> Result<(), CodegenError> {
    if !block_has_dynamic_message(root) && !blocks.iter().any(block_has_dynamic_message) {
        return Ok(());
    }
    let mut index: HashMap<String, usize> = HashMap::with_capacity(paths.len());
    for (i, spec) in paths.iter().enumerate() {
        index.entry(path_spec_key(spec)).or_insert(i);
    }
    resolve_block_message_paths(tag, root, paths, &mut index)?;
    for block in blocks {
        resolve_block_message_paths(tag, block, paths, &mut index)?;
    }
    Ok(())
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
                let target_opt = match &blocks[cur].conds[*next_edge].target {
                    BlockRef::Local(idx) => Some(*idx),
                    BlockRef::Owner(_) | BlockRef::External(_) => None,
                };
                *next_edge += 1;
                if let Some(target) = target_opt {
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
        for vp in &block.virtual_plans {
            if let Some(sr) = vp.scroll_root_elem {
                check_el(sr, "virtual scroll root")?;
            }
        }
        for &(_, target) in &block.refs {
            check_el(target, "ref")?;
        }
        for eg in &block.events {
            for b in &eg.bindings {
                if let Ok(idx) = usize::try_from(b.target) {
                    check_el(idx, "event")?;
                }
            }
        }
        for init in &block.i18n_inits {
            check_el(init.parent, "i18n init")?;
        }
    }
    for vp in &block.virtual_plans {
        if vp.repeat_index >= block.repeats.len() {
            return Err(CodegenError::InvalidProtocol(format!(
                "virtual plan repeat index {} out of bounds ({}) in <{tag}> ({label})",
                vp.repeat_index,
                block.repeats.len()
            )));
        }
    }
    for c in &block.conds {
        if let BlockRef::Local(bi) = c.target {
            if bi >= block_count {
                return Err(CodegenError::InvalidProtocol(format!(
                    "cond block_index {bi} out of bounds ({block_count}) in <{tag}> ({label})"
                )));
            }
        }
    }
    for r in &block.repeats {
        if let BlockRef::Local(bi) = r.target {
            if bi >= block_count {
                return Err(CodegenError::InvalidProtocol(format!(
                    "repeat block_index {bi} out of bounds ({block_count}) in <{tag}> ({label})"
                )));
            }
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
    is_lazy_fragment: bool,
) -> Result<BlockMeta, CodegenError> {
    let virtual_plans = parse_virtual_plans(tag, label, obj.get("vp"))?;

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
    let conds = parse_conds(tag, label, obj.get("c"), is_lazy_fragment)?;
    let repeats = parse_repeats(tag, label, obj.get("r"), is_lazy_fragment)?;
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
    let i18n_inits = parse_i18n_inits(tag, label, obj.get("il"))?;

    Ok(BlockMeta {
        html,
        layout,
        refs,
        texts,
        attrs,
        attr_groups,
        conds,
        repeats,
        virtual_plans,
        events,
        deps,
        has_form_controls,
        skip_mode,
        blueprint,
        i18n_inits,
    })
}

fn parse_virtual_plans(
    tag: &str,
    label: &str,
    val: Option<&Value>,
) -> Result<Vec<VirtualPlanMeta>, CodegenError> {
    let Some(val) = val else {
        return Ok(Vec::new());
    };
    let arr = val.as_array().ok_or_else(|| {
        CodegenError::InvalidProtocol(format!("expected `vp` array in <{tag}> ({label})"))
    })?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let obj = item.as_object().ok_or_else(|| {
            CodegenError::InvalidProtocol(format!("expected `vp` object in <{tag}> ({label})"))
        })?;
        let repeat_index = obj
            .get("r")
            .ok_or_else(|| {
                CodegenError::InvalidProtocol(format!("missing `r` in `vp` for <{tag}> ({label})"))
            })
            .and_then(|v| as_usize(v, "vp.r"))?;
        let scroll_root_elem = match obj.get("sr").and_then(Value::as_array) {
            Some(a) if !a.is_empty() => Some(as_usize(&a[0], "vp.sr[0]")?),
            _ => None,
        };
        let sticky = obj
            .get("sk")
            .map(|v| parse_condition(v, "vp.sk"))
            .transpose()?;
        let raw_json = serde_json::to_string(item).map_err(|e| {
            CodegenError::InvalidProtocol(format!("failed to serialize `vp` for <{tag}>: {e}"))
        })?;
        out.push(VirtualPlanMeta {
            repeat_index,
            scroll_root_elem,
            sticky,
            raw_json,
        });
    }
    Ok(out)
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

fn is_only_i18n_placeholders(mut html: &str) -> bool {
    while !html.is_empty() {
        if let Some(rest) = html
            .strip_prefix("&#x200b;")
            .or_else(|| html.strip_prefix('\u{200b}'))
            .or_else(|| html.strip_prefix("<!---->"))
        {
            html = rest;
        } else {
            return false;
        }
    }
    true
}

fn as_event_target(v: &Value, ctx: &str) -> Result<isize, CodegenError> {
    let target = as_isize(v, ctx)?;
    if target >= 0 || target == -2 || target == -3 {
        Ok(target)
    } else {
        Err(CodegenError::InvalidProtocol(format!(
            "invalid event target {target} in {ctx}"
        )))
    }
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
            Value::Object(map) => {
                let m_val = map.get("m").filter(|_| map.len() == 1).ok_or_else(|| {
                    CodegenError::InvalidProtocol(format!("invalid message part object in {ctx}"))
                })?;
                let message: MessageUse = serde_json::from_value(m_val.clone()).map_err(|err| {
                    CodegenError::InvalidProtocol(format!("invalid message use in {ctx}: {err}"))
                })?;
                if message.key.is_empty() {
                    return Err(CodegenError::InvalidProtocol(format!(
                        "empty message key in {ctx}"
                    )));
                }
                if message.args.len() > MAX_MESSAGE_ARGS {
                    return Err(CodegenError::InvalidProtocol(format!(
                        "message `{}` exceeds maximum {MAX_MESSAGE_ARGS} arguments in {ctx}",
                        message.key
                    )));
                }
                out.push(AttrPart::Message(Box::new(MessagePart {
                    message,
                    path_refs: Vec::new(),
                })));
            }
            _ => {
                return Err(CodegenError::InvalidProtocol(format!(
                    "invalid part entry in {ctx}"
                )));
            }
        }
    }
    Ok(out)
}

fn parse_i18n_inits(
    tag: &str,
    label: &str,
    val: Option<&Value>,
) -> Result<Vec<StaticI18nInit>, CodegenError> {
    let Some(val) = val else {
        return Ok(Vec::new());
    };
    let arr = val.as_array().ok_or_else(|| {
        CodegenError::InvalidProtocol(format!("expected `il` array in <{tag}> ({label})"))
    })?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let tuple = item.as_array().ok_or_else(|| {
            CodegenError::InvalidProtocol(format!("expected `il` entry tuple in <{tag}> ({label})"))
        })?;
        if tuple.len() < 3 {
            return Err(CodegenError::InvalidProtocol(format!(
                "`il` entry tuple too short in <{tag}> ({label})"
            )));
        }
        let parent = as_usize(&tuple[0], "il.parent")?;
        let target = match &tuple[1] {
            Value::Number(_) => StaticI18nTarget::ChildNode(as_usize(&tuple[1], "il.target")?),
            Value::String(name) => {
                if name.is_empty() {
                    return Err(CodegenError::InvalidProtocol(format!(
                        "empty attribute name in `il` for <{tag}> ({label})"
                    )));
                }
                StaticI18nTarget::Attr(name.clone())
            }
            _ => {
                return Err(CodegenError::InvalidProtocol(format!(
                    "invalid `il` target in <{tag}> ({label})"
                )));
            }
        };
        let parts = parse_parts(&tuple[2], "il.parts")?;
        for part in &parts {
            match part {
                AttrPart::Static(_) => {}
                AttrPart::Message(mp) if mp.message.is_static() => {}
                AttrPart::Path(_) | AttrPart::Message(_) => {
                    return Err(CodegenError::InvalidProtocol(format!(
                        "non-static part in `il` for <{tag}> ({label})"
                    )));
                }
            }
        }
        out.push(StaticI18nInit {
            parent,
            target,
            parts,
        });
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
                } else if let Some(u) = n.as_u64() {
                    plan.push(PlanAtom::Uint(u));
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
        if raw && parts.iter().any(|p| matches!(p, AttrPart::Message(_))) {
            return Err(CodegenError::InvalidProtocol(format!(
                "localized message not allowed in raw HTML text run in <{tag}> ({label})"
            )));
        }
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

fn parse_block_ref(
    val: &Value,
    is_lazy_fragment: bool,
    ctx: &str,
) -> Result<BlockRef, CodegenError> {
    if let Some(id) = val.as_str() {
        return Ok(BlockRef::External(id.to_owned()));
    }
    if let Some(n) = val.as_i64() {
        if n < 0 && is_lazy_fragment {
            let local = usize::try_from(-(n + 1)).map_err(|_| {
                CodegenError::InvalidProtocol(format!("negative block index out of range in {ctx}"))
            })?;
            return Ok(BlockRef::Local(local));
        }
        if n >= 0 {
            let idx = usize::try_from(n)
                .map_err(|_| CodegenError::InvalidProtocol(format!("integer overflow in {ctx}")))?;
            return Ok(if is_lazy_fragment {
                BlockRef::Owner(idx)
            } else {
                BlockRef::Local(idx)
            });
        }
    }
    Err(CodegenError::InvalidProtocol(format!(
        "expected valid block reference in {ctx}"
    )))
}

fn parse_conds(
    tag: &str,
    label: &str,
    val: Option<&Value>,
    is_lazy_fragment: bool,
) -> Result<Vec<CondMeta>, CodegenError> {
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
        let target = parse_block_ref(&tuple[1], is_lazy_fragment, "c.blockIndex")?;
        let trigger = tuple
            .get(3)
            .and_then(Value::as_u64)
            .and_then(|v| u8::try_from(v).ok())
            .unwrap_or(4);
        out.push(CondMeta {
            cond: parse_condition(&tuple[0], "c.cond")?,
            target,
            slot: parse_slot(&tuple[2], "c.slot")?,
            trigger,
        });
    }
    Ok(out)
}

fn parse_repeats(
    tag: &str,
    label: &str,
    val: Option<&Value>,
    is_lazy_fragment: bool,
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
            target: parse_block_ref(&tuple[2], is_lazy_fragment, "r.blockIndex")?,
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
            let target = as_event_target(&bt[2], "eg.target")?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_il_and_message_parts_and_assigns_slots_respecting_ssr_only_html() {
        let json = r#"{
            "v": 8,
            "h": "<div>\u200b<span></span></div>",
            "l": [2, 2, 0],
            "p": ["count", ["user", "name"]],
            "il": [
                [1, 0, [{"m": {"key": "root.heading", "args": []}}]],
                [1, "aria-label", ["Prefix ", {"m": {"key": "root.aria", "args": [{"name": "", "value": {"Text": "x"}}]}}]]
            ],
            "tx": [
                [[2, 0, 0], [{"m": {"key": "results", "args": [
                    {"name": "count", "value": {"Path": "count"}},
                    {"name": "name", "value": {"Path": "user.name"}}
                ]}}]]
            ],
            "b": [
                {
                    "h": "<p>\u200b</p>",
                    "l": [2, 0],
                    "il": [[1, 0, [{"m": {"key": "child.label", "args": []}}]]]
                }
            ]
        }"#;
        let Ok(mut meta_csr) = parse_component_meta("demo-card", json) else {
            panic!("expected valid localized metadata");
        };
        assert_eq!(meta_csr.root.i18n_inits.len(), 2);
        assert!(meta_csr.i18n.id.is_empty());

        let AttrPart::Message(ref mp) = meta_csr.root.texts[0].parts[0] else {
            panic!("expected message part in root.texts[0]");
        };
        assert_eq!(mp.path_refs, vec![0, 1]);

        assert!(meta_csr.assign_messages(false).is_ok());
        assert!(!meta_csr.i18n.id.is_empty());
        assert_eq!(meta_csr.i18n.messages.len(), 4);

        // When ssr_only_html is true, root `il` entries must be excluded while
        // dynamic root `tx` and local block `il` entries remain in the client scope.
        let Ok(mut meta_ssr) = parse_component_meta("demo-card", json) else {
            panic!("expected valid localized metadata");
        };
        assert!(meta_ssr.assign_messages(true).is_ok());
        assert_eq!(meta_ssr.i18n.messages.len(), 2);
        let keys: Vec<&str> = meta_ssr
            .i18n
            .messages
            .iter()
            .map(|m| m.key.as_str())
            .collect();
        assert_eq!(keys, vec!["child.label", "results"]);
    }

    #[test]
    fn ssr_only_root_with_only_static_il_produces_empty_client_scope() {
        let json = r#"{
            "v": 8,
            "h": "<h1>\u200b</h1>",
            "l": [2, 0],
            "il": [[1, 0, [{"m": {"key": "page.title", "args": []}}]]]
        }"#;
        let Ok(mut meta) = parse_component_meta("static-hero", json) else {
            panic!("expected valid metadata");
        };
        assert!(meta.assign_messages(true).is_ok());
        assert!(meta.i18n.id.is_empty());
        assert!(meta.i18n.messages.is_empty());
    }

    #[test]
    fn assign_messages_elides_constant_root_tx_only_for_ssr_only_html() {
        // Root has: constant-only tx before & after raw, a mixed live tx, a path message tx,
        // and an inactive local block with a constant-only tx adjacent to raw.
        let json = r#"{
            "v": 8,
            "h": "<div><span></span><em></em></div>",
            "l": [2, 4, 0, 0],
            "p": ["raw", "count", "user", "show"],
            "tx": [
                [[1, 0, 0], [{"m": {"key": "before", "args": []}}]],
                [[1, 0, 1], [0], 1],
                [[1, 0, 2], [" ", {"m": {"key": "after", "args": [{"name": "", "value": {"Number": "2"}}]}}]],
                [[2, 0, 0], [{"m": {"key": "mixed.label", "args": []}}, " ", 1]],
                [[3, 0, 0], [{"m": {"key": "greet", "args": [{"name": "name", "value": {"Path": "user"}}]}}]]
            ],
            "c": [[[[0], [3]], 0, [1, 2, 0], 4]],
            "dp": {"raw": [1, -1], "count": [3], "user": [4], "show": [5]},
            "b": [
                {
                    "h": "<p></p>",
                    "l": [2, 0],
                    "tx": [
                        [[1, 0, 0], [0], 1],
                        [[1, 0, 1], [{"m": {"key": "block.after", "args": []}}]]
                    ]
                }
            ]
        }"#;

        let Ok(mut meta_ssr) = parse_component_meta("raw-mix", json) else {
            panic!("expected valid metadata");
        };
        assert!(meta_ssr.assign_messages(true).is_ok());
        assert!(meta_ssr.has_message_updates);
        assert_eq!(meta_ssr.root.deps["raw"], [0, -1]);
        assert_eq!(meta_ssr.root.deps["count"], [1]);
        assert_eq!(meta_ssr.root.deps["user"], [2]);
        assert_eq!(meta_ssr.root.deps["show"], [3]);
        let ssr_keys: Vec<&str> = meta_ssr
            .i18n
            .messages
            .iter()
            .map(|m| m.key.as_str())
            .collect();
        assert_eq!(ssr_keys, vec!["block.after", "greet", "mixed.label"]);

        let Ok(mut meta_csr) = parse_component_meta("raw-mix", json) else {
            panic!("expected valid metadata");
        };
        assert!(meta_csr.assign_messages(false).is_ok());
        assert!(meta_csr.has_message_updates);
        assert_eq!(meta_csr.root.deps["raw"], [1, -1]);
        assert_eq!(meta_csr.root.deps["show"], [5]);
        let csr_keys: Vec<&str> = meta_csr
            .i18n
            .messages
            .iter()
            .map(|m| m.key.as_str())
            .collect();
        assert_eq!(
            csr_keys,
            vec!["after", "before", "block.after", "greet", "mixed.label"]
        );

        let Ok(mut malformed) = parse_component_meta("raw-mix", json) else {
            panic!("expected valid metadata");
        };
        malformed.root.deps.insert("raw".into(), vec![2]);
        assert!(matches!(
            malformed.assign_messages(true),
            Err(CodegenError::InvalidProtocol(_))
        ));
    }

    #[test]
    fn rejects_non_static_il_and_raw_html_messages() {
        let non_static_il = r#"{
            "v": 8,
            "h": "<p>\u200b</p>",
            "l": [2, 0],
            "p": ["n"],
            "il": [[1, 0, [{"m": {"key": "files", "args": [{"name": "", "value": {"Path": "n"}}]}}]]]
        }"#;
        assert!(parse_component_meta("bad-il", non_static_il).is_err());

        let raw_msg = r#"{
            "v": 8,
            "h": "<div></div>",
            "l": [2, 0],
            "tx": [[[1, 0, 0], [{"m": {"key": "unsafe", "args": []}}], 1]]
        }"#;
        assert!(parse_component_meta("bad-raw", raw_msg).is_err());
    }

    #[test]
    fn parses_global_event_targets_and_rejects_invalid_negative_targets() {
        let valid = r#"{
            "v": 8,
            "h": "<div></div>",
            "eg": [
                ["resize", [["onResize", [["e"]], -3, 1]], 2],
                ["keydown", [["onKey", [["e"]], -2, 1]], 1]
            ]
        }"#;
        let Ok(meta) = parse_component_meta("global-host", valid) else {
            panic!("expected -2/-3 global event targets to parse");
        };
        assert_eq!(meta.root.events.len(), 2);
        assert_eq!(meta.root.events[0].bindings[0].target, -3);
        assert_eq!(meta.root.events[0].flags, 2);
        assert_eq!(meta.root.events[1].bindings[0].target, -2);
        assert_eq!(meta.root.events[1].flags, 1);
        assert!(meta.root.has_inner_bindings());
        assert!(!meta.root.has_dom_bindings());

        for bad_target in [-1, -4, -99] {
            let invalid = format!(
                r#"{{"v":8,"h":"<div></div>","eg":[["resize",[["onResize",[],{bad_target}]]]]}}"#
            );
            assert!(
                parse_component_meta("bad-target", &invalid).is_err(),
                "expected invalid negative target {bad_target} to be rejected"
            );
        }
    }
}
