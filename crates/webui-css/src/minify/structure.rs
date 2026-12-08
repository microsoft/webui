// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Stage B & C iterative structural optimizer: flat-arena CSS block tree,
//! empty-rule elimination (preserving empty `@layer`), safe duplicate/shorthand
//! optimization, cascade-safe same-selector / same-body / at-rule merging, and
//! canonical Brotli-friendly ordering. Zero recursion, zero regex.

use super::classify::{
    is_conditional_group_at_rule, is_declaration_start, is_declarations_only_at_rule,
    is_keyframes_at_rule, skip_lookahead_trivia,
};
use super::props::{properties_overlap, property_overlap_mask, unmasked_bloom_key, GROUP_ALL};
use super::selectors::{
    canonicalize_selector_list, has_unmergeable_selector_pseudo, optimize_selector,
    push_ascii_lower,
};
use super::shorthands::{
    dedup_declarations, merge_shorthands, sort_declarations_cascade_safe, Decl,
};
use super::values::optimize_declaration_value;
use super::CssMinifyOptions;
use crate::scan::{
    block_comment_end, css_escape_end, css_identifier_eq, find_css_line_comment_end, ident_end,
    is_css_line_comment_start, next_char_boundary, quoted_end, unquoted_url_end,
};

use std::borrow::Cow;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ArenaBlockMode {
    RuleList,
    StyleRule,
    Keyframes,
    DeclarationsOnly,
    PropertyRule,
}

#[derive(Clone)]
enum BlockHeader<'a> {
    Root,
    StyleRule {
        selector: Cow<'a, str>,
    },
    AtBlock {
        name_lower: Cow<'a, str>,
        prelude: Cow<'a, str>,
    },
}

enum RuleItem<'a> {
    Decl(Decl<'a>),
    BlockRef(usize),
    AtStmt(Cow<'a, str>),
    Raw(Cow<'a, str>),
}

struct Block<'a> {
    header: BlockHeader<'a>,
    mode: ArenaBlockMode,
    in_keyframes: bool,
    items: Vec<RuleItem<'a>>,
}

impl Block<'_> {
    fn is_droppable_empty(&self) -> bool {
        if !self.items.is_empty() {
            return false;
        }
        match &self.header {
            BlockHeader::Root => false,
            BlockHeader::StyleRule { .. } => true,
            BlockHeader::AtBlock { name_lower, .. } => matches!(
                name_lower.as_ref(),
                "media"
                    | "supports"
                    | "container"
                    | "scope"
                    | "starting-style"
                    | "document"
                    | "-moz-document"
            ),
        }
    }

    fn is_mergeable_style_rule(&self) -> bool {
        matches!(self.header, BlockHeader::StyleRule { .. })
            && !self.items.is_empty()
            && self
                .items
                .iter()
                .all(|item| matches!(item, RuleItem::Decl(_)))
    }
}

/// Run Stages A/B/C over an already Pass-1 lexically minified stylesheet,
/// writing directly into `out`.
///
/// Returns `false` if the input is structurally unbalanced (malformed CSS),
/// allowing the caller to fall back to the already-valid Pass-1 output.
pub(super) fn optimize_pass2_into(
    pass1: &str,
    options: CssMinifyOptions,
    out: &mut String,
) -> bool {
    let Some(mut blocks) = parse_arena(pass1, options) else {
        return false;
    };

    for id in (0..blocks.len()).rev() {
        optimize_block(id, &mut blocks, options);
    }

    emit_arena(&blocks, out);
    true
}

fn parse_arena<'a>(source: &'a str, options: CssMinifyOptions) -> Option<Vec<Block<'a>>> {
    let bytes = source.as_bytes();
    let mut blocks = Vec::with_capacity(32);
    blocks.push(Block {
        header: BlockHeader::Root,
        mode: ArenaBlockMode::RuleList,
        in_keyframes: false,
        items: Vec::with_capacity(16),
    });
    let mut stack: Vec<usize> = vec![0];
    let mut i = 0usize;

    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }

        let cur_id = *stack.last()?;

        // Preserved block comment (legal or signal comment): emit as Raw barrier.
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let end = block_comment_end(source, i);
            let mut raw = Cow::Borrowed(&source[i..end]);
            i = end;
            if bytes.get(i) == Some(&b';') {
                i += 1;
                if bytes.get(i) != Some(&b'}') {
                    raw = Cow::Borrowed(&source[end - raw.len()..i]);
                }
            }
            blocks[cur_id].items.push(RuleItem::Raw(raw));
            continue;
        }

        // Preserved legal line comment (when `allow_line_comments` is enabled).
        if options.allow_line_comments && is_css_line_comment_start(source, i) {
            let end = find_css_line_comment_end(source, i + 2);
            let with_nl = if bytes.get(end) == Some(&b'\n') {
                end + 1
            } else {
                end
            };
            blocks[cur_id]
                .items
                .push(RuleItem::Raw(Cow::Borrowed(&source[i..with_nl])));
            i = with_nl;
            continue;
        }

        if bytes[i] == b';' {
            i += 1;
            continue;
        }

        if bytes[i] == b'}' {
            if stack.len() <= 1 {
                return None;
            }
            stack.pop();
            i += 1;
            continue;
        }

        if bytes[i] == b'@' {
            i = parse_at_rule(source, i, cur_id, &mut blocks, &mut stack)?;
            continue;
        }

        let cur_mode = blocks[cur_id].mode;
        let is_decl = match cur_mode {
            ArenaBlockMode::RuleList | ArenaBlockMode::Keyframes => false,
            ArenaBlockMode::DeclarationsOnly | ArenaBlockMode::PropertyRule => true,
            ArenaBlockMode::StyleRule => {
                starts_custom_prop(source, i, options.allow_line_comments)
                    || (!matches!(
                        bytes[i],
                        b'&' | b'.' | b'#' | b'[' | b':' | b'*' | b'>' | b'+' | b'~'
                    ) && is_declaration_start(source, i, options.allow_line_comments))
            }
        };

        if is_decl {
            i = parse_declaration(source, i, cur_id, &mut blocks, options)?;
        } else {
            i = parse_style_rule(source, i, &mut blocks, &mut stack, options)?;
        }
    }

    if stack.len() != 1 {
        return None;
    }
    Some(blocks)
}

fn starts_custom_prop(source: &str, start: usize, allow_line_comments: bool) -> bool {
    let bytes = source.as_bytes();
    if bytes.get(start) != Some(&b'-') || bytes.get(start + 1) != Some(&b'-') {
        return false;
    }
    let end = ident_end(bytes, start + 2, bytes.len());
    if end == start + 2 {
        return false;
    }
    let after = skip_lookahead_trivia(source, end, allow_line_comments);
    bytes.get(after) == Some(&b':') && bytes.get(after + 1) != Some(&b':')
}

fn parse_at_rule<'a>(
    source: &'a str,
    start: usize,
    parent_id: usize,
    blocks: &mut Vec<Block<'a>>,
    stack: &mut Vec<usize>,
) -> Option<usize> {
    let bytes = source.as_bytes();
    let name_end = ident_end(bytes, start + 1, bytes.len());
    let raw_name = &source[start + 1..name_end];
    let name_is_lower = raw_name.bytes().all(|b| !b.is_ascii_uppercase());
    let name_lower: Cow<'a, str> = if name_is_lower {
        Cow::Borrowed(raw_name)
    } else {
        let mut lower = String::with_capacity(raw_name.len());
        push_ascii_lower(&mut lower, raw_name);
        Cow::Owned(lower)
    };

    let (delim_pos, delim_byte) = scan_until_top_level(source, start, b"{;}")?;
    if delim_byte == b'}' {
        return None;
    }

    let raw_prelude = source[start..delim_pos].trim();
    let prelude = canonicalize_at_prelude(raw_prelude, raw_name, &name_lower);

    if delim_byte == b';' {
        let stmt = if matches!(prelude, Cow::Borrowed(_)) && raw_prelude.len() == delim_pos - start
        {
            Cow::Borrowed(&source[start..=delim_pos])
        } else {
            let mut s = prelude.into_owned();
            s.push(';');
            Cow::Owned(s)
        };
        blocks[parent_id].items.push(RuleItem::AtStmt(stmt));
        return Some(delim_pos + 1);
    }

    let parent_mode = blocks[parent_id].mode;
    let parent_kf = blocks[parent_id].in_keyframes;
    let (child_mode, child_kf) = classify_at_block_mode(&name_lower, parent_mode, parent_kf);

    let child_id = blocks.len();
    blocks.push(Block {
        header: BlockHeader::AtBlock {
            name_lower,
            prelude,
        },
        mode: child_mode,
        in_keyframes: child_kf,
        items: Vec::with_capacity(4),
    });
    blocks[parent_id].items.push(RuleItem::BlockRef(child_id));
    stack.push(child_id);
    Some(delim_pos + 1)
}

fn canonicalize_at_prelude<'a>(
    raw_prelude: &'a str,
    raw_name: &str,
    name_lower: &str,
) -> Cow<'a, str> {
    if raw_name == name_lower {
        return Cow::Borrowed(raw_prelude);
    }
    if !raw_name.contains('\\') && raw_name.is_ascii() {
        let mut out = String::with_capacity(raw_prelude.len());
        out.push('@');
        out.push_str(name_lower);
        out.push_str(&raw_prelude[1 + raw_name.len()..]);
        Cow::Owned(out)
    } else {
        Cow::Borrowed(raw_prelude)
    }
}

fn classify_at_block_mode(
    name: &str,
    parent_mode: ArenaBlockMode,
    parent_kf: bool,
) -> (ArenaBlockMode, bool) {
    if is_keyframes_at_rule(name) {
        return (ArenaBlockMode::Keyframes, true);
    }
    if css_identifier_eq(name, "property") {
        return (ArenaBlockMode::PropertyRule, parent_kf);
    }
    if is_declarations_only_at_rule(name) {
        return (ArenaBlockMode::DeclarationsOnly, parent_kf);
    }
    if css_identifier_eq(name, "scope")
        || css_identifier_eq(name, "starting-style")
        || css_identifier_eq(name, "page")
    {
        return (ArenaBlockMode::StyleRule, parent_kf);
    }
    if is_conditional_group_at_rule(name) {
        let mode = if parent_mode == ArenaBlockMode::StyleRule {
            ArenaBlockMode::StyleRule
        } else {
            ArenaBlockMode::RuleList
        };
        return (mode, parent_kf);
    }
    (ArenaBlockMode::StyleRule, parent_kf)
}

fn parse_style_rule<'a>(
    source: &'a str,
    start: usize,
    blocks: &mut Vec<Block<'a>>,
    stack: &mut Vec<usize>,
    options: CssMinifyOptions,
) -> Option<usize> {
    let parent_id = *stack.last()?;
    let (delim_pos, delim_byte) = scan_until_top_level(source, start, b"{}")?;
    if delim_byte != b'{' {
        return None;
    }
    let raw_selector = source[start..delim_pos].trim();
    let parent_mode = blocks[parent_id].mode;
    let parent_kf = blocks[parent_id].in_keyframes;

    // Never touch selectors containing preserved comments (e.g. signal comments).
    let selector: Cow<'a, str> = if raw_selector.contains("/*") || !options.optimize_selectors {
        Cow::Borrowed(raw_selector)
    } else {
        optimize_selector(
            raw_selector,
            parent_mode == ArenaBlockMode::Keyframes,
            options.sort_declarations,
        )
    };

    let (child_mode, child_kf) = if parent_mode == ArenaBlockMode::Keyframes {
        (ArenaBlockMode::DeclarationsOnly, true)
    } else {
        (ArenaBlockMode::StyleRule, parent_kf)
    };

    let child_id = blocks.len();
    blocks.push(Block {
        header: BlockHeader::StyleRule { selector },
        mode: child_mode,
        in_keyframes: child_kf,
        items: Vec::with_capacity(4),
    });
    blocks[parent_id].items.push(RuleItem::BlockRef(child_id));
    stack.push(child_id);
    Some(delim_pos + 1)
}

fn parse_declaration<'a>(
    source: &'a str,
    start: usize,
    cur_id: usize,
    blocks: &mut [Block<'a>],
    options: CssMinifyOptions,
) -> Option<usize> {
    let bytes = source.as_bytes();
    let is_custom = bytes.get(start) == Some(&b'-') && bytes.get(start + 1) == Some(&b'-');
    let name_end = ident_end(bytes, start, bytes.len());
    let colon_pos = skip_lookahead_trivia(source, name_end, options.allow_line_comments);
    if bytes.get(colon_pos) != Some(&b':') {
        return None;
    }

    let val_start = colon_pos + 1;
    let (end_pos, end_byte) = if is_custom {
        scan_custom_prop_end(source, val_start)
    } else {
        scan_decl_end(source, val_start)
    };

    let raw_prop = &source[start..name_end];
    let prop: Cow<'a, str> = if is_custom
        || raw_prop.contains('\\')
        || !raw_prop.is_ascii()
        || raw_prop.bytes().all(|b| !b.is_ascii_uppercase())
    {
        Cow::Borrowed(raw_prop)
    } else {
        let mut lower = String::with_capacity(raw_prop.len());
        push_ascii_lower(&mut lower, raw_prop);
        Cow::Owned(lower)
    };

    let raw_val = &source[val_start..end_pos];
    let (val_no_imp, important) = strip_important_flag(raw_val);

    let in_property_rule = blocks[cur_id].mode == ArenaBlockMode::PropertyRule;
    let value: Cow<'a, str> = if is_custom || !options.optimize_values {
        Cow::Borrowed(val_no_imp)
    } else {
        optimize_declaration_value(&prop, val_no_imp, in_property_rule, options.shorten_colors)
    };

    blocks[cur_id].items.push(RuleItem::Decl(Decl {
        prop,
        value,
        important,
        is_custom,
    }));

    // Consume `;`, but leave `}` for the outer loop to pop the block!
    if end_byte == b';' {
        Some(end_pos + 1)
    } else {
        Some(end_pos)
    }
}

fn strip_important_flag(val: &str) -> (&str, bool) {
    let trimmed = val.trim_end();
    if trimmed.len() >= 10 {
        let split = trimmed.len() - 10;
        if trimmed.is_char_boundary(split) && trimmed[split..].eq_ignore_ascii_case("!important") {
            let before = &trimmed[..split];
            // Ensure `!important` is not inside quotes or parens.
            if !before.ends_with('\\') && balanced_delimiters(before) {
                return (before.trim_end(), true);
            }
        }
    }
    (val, false)
}

fn balanced_delimiters(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    let mut paren = 0usize;
    let mut brack = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => {
                let end = quoted_end(s, i);
                if end == bytes.len() && bytes[end - 1] != bytes[i] {
                    return false;
                }
                i = end;
            }
            b'\\' => i = css_escape_end(bytes, i, bytes.len()),
            b'(' => {
                paren += 1;
                i += 1;
            }
            b')' => {
                paren = paren.saturating_sub(1);
                i += 1;
            }
            b'[' => {
                brack += 1;
                i += 1;
            }
            b']' => {
                brack = brack.saturating_sub(1);
                i += 1;
            }
            _ => i += 1,
        }
    }
    paren == 0 && brack == 0
}

fn scan_until_top_level(source: &str, start: usize, targets: &[u8]) -> Option<(usize, u8)> {
    let bytes = source.as_bytes();
    let mut i = start;
    let mut paren = 0usize;
    let mut brack = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b'"' | b'\'' => i = quoted_end(source, i),
            b'/' if bytes.get(i + 1) == Some(&b'*') => i = block_comment_end(source, i),
            b'\\' => i = css_escape_end(bytes, i, bytes.len()),
            b'u' | b'U' => {
                if let Some(uend) = unquoted_url_end(bytes, i) {
                    i = uend;
                } else {
                    i = ident_end(bytes, i, bytes.len());
                }
            }
            b'(' => {
                paren += 1;
                i += 1;
            }
            b')' => {
                paren = paren.saturating_sub(1);
                i += 1;
            }
            b'[' => {
                brack += 1;
                i += 1;
            }
            b']' => {
                brack = brack.saturating_sub(1);
                i += 1;
            }
            _ if paren == 0 && brack == 0 && targets.contains(&b) => return Some((i, b)),
            _ => i = next_char_boundary(source, i),
        }
    }
    None
}

fn scan_decl_end(source: &str, start: usize) -> (usize, u8) {
    scan_until_top_level(source, start, b";}").unwrap_or((source.len(), 0))
}

fn scan_custom_prop_end(source: &str, start: usize) -> (usize, u8) {
    let bytes = source.as_bytes();
    let mut i = start;
    let mut paren = 0usize;
    let mut brack = 0usize;
    let mut brace = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => i = quoted_end(source, i),
            b'/' if bytes.get(i + 1) == Some(&b'*') => i = block_comment_end(source, i),
            b'\\' => i = css_escape_end(bytes, i, bytes.len()),
            b'u' | b'U' => {
                if let Some(uend) = unquoted_url_end(bytes, i) {
                    i = uend;
                } else {
                    i = ident_end(bytes, i, bytes.len());
                }
            }
            b'(' => {
                paren += 1;
                i += 1;
            }
            b')' => {
                paren = paren.saturating_sub(1);
                i += 1;
            }
            b'[' => {
                brack += 1;
                i += 1;
            }
            b']' => {
                brack = brack.saturating_sub(1);
                i += 1;
            }
            b'{' => {
                brace += 1;
                i += 1;
            }
            b'}' if brace > 0 => {
                brace -= 1;
                i += 1;
            }
            b @ (b';' | b'}') if paren == 0 && brack == 0 && brace == 0 => return (i, b),
            _ => i = next_char_boundary(source, i),
        }
    }
    (source.len(), 0)
}

fn optimize_block<'a>(id: usize, blocks: &mut [Block<'a>], options: CssMinifyOptions) {
    // 1. Remove empty child rules/at-rules (preserving empty `@layer`, `@keyframes`, etc.).
    if options.optimize_structure {
        let mut items = std::mem::take(&mut blocks[id].items);
        items.retain(|item| match item {
            RuleItem::BlockRef(cid) => !blocks[*cid].is_droppable_empty(),
            _ => true,
        });
        blocks[id].items = items;
    }

    // 2. Optimize contiguous declaration runs inside this block.
    optimize_decl_runs(&mut blocks[id].items, options);

    // 3. Merge child at-rules and style rules (never inside `@keyframes`).
    if options.optimize_structure && blocks[id].mode != ArenaBlockMode::Keyframes {
        let mut changed = merge_adjacent_at_blocks(id, blocks, options);
        changed |= merge_same_selector_rules(id, blocks, options);
        changed |= merge_same_body_rules(id, blocks, options);
        if changed {
            merge_adjacent_at_blocks(id, blocks, options);
            merge_same_selector_rules(id, blocks, options);
        }
    }
}

fn optimize_decl_runs<'a>(items: &mut Vec<RuleItem<'a>>, options: CssMinifyOptions) {
    if !options.optimize_structure && !options.sort_declarations {
        return;
    }
    let mut result = Vec::with_capacity(items.len());
    let mut run: Vec<Decl<'a>> = Vec::new();

    for item in items.drain(..) {
        match item {
            RuleItem::Decl(d) => run.push(d),
            other => {
                flush_decl_run(&mut run, &mut result, options);
                result.push(other);
            }
        }
    }
    flush_decl_run(&mut run, &mut result, options);
    *items = result;
}

fn flush_decl_run<'a>(
    run: &mut Vec<Decl<'a>>,
    out: &mut Vec<RuleItem<'a>>,
    options: CssMinifyOptions,
) {
    if run.is_empty() {
        return;
    }
    if options.optimize_structure {
        dedup_declarations(run);
        merge_shorthands(run);
        dedup_declarations(run);
    }
    if options.sort_declarations {
        sort_declarations_cascade_safe(run);
    }
    for decl in run.drain(..) {
        out.push(RuleItem::Decl(decl));
    }
}

fn can_merge_at_block_prelude(name_lower: &str, prelude: &str) -> bool {
    if matches!(
        name_lower,
        "media" | "supports" | "container" | "scope" | "starting-style"
    ) {
        return true;
    }
    // Named `@layer foo { ... }` blocks can merge when adjacent; NEVER merge
    // anonymous `@layer { ... }` blocks because each creates a distinct layer!
    name_lower == "layer" && prelude.trim().len() > "@layer".len()
}

fn merge_adjacent_at_blocks<'a>(
    id: usize,
    blocks: &mut [Block<'a>],
    options: CssMinifyOptions,
) -> bool {
    let mut items = std::mem::take(&mut blocks[id].items);
    let orig_len = items.len();
    let mut merged: Vec<RuleItem<'a>> = Vec::with_capacity(orig_len);

    for item in items.drain(..) {
        if let RuleItem::BlockRef(cid) = item {
            let can_merge_with_prev = merged.last().is_some_and(|prev| {
                let RuleItem::BlockRef(pid) = prev else {
                    return false;
                };
                match (&blocks[*pid].header, &blocks[cid].header) {
                    (
                        BlockHeader::AtBlock {
                            name_lower: pn,
                            prelude: pp,
                        },
                        BlockHeader::AtBlock {
                            name_lower: cn,
                            prelude: cp,
                        },
                    ) => pn == cn && pp == cp && can_merge_at_block_prelude(pn, pp),
                    _ => false,
                }
            });

            if can_merge_with_prev {
                if let Some(&RuleItem::BlockRef(pid)) = merged.last() {
                    let mut child_items = std::mem::take(&mut blocks[cid].items);
                    blocks[pid].items.append(&mut child_items);
                    optimize_decl_runs(&mut blocks[pid].items, options);
                    if blocks[pid].mode != ArenaBlockMode::Keyframes {
                        merge_same_selector_rules(pid, blocks, options);
                        merge_same_body_rules(pid, blocks, options);
                    }
                    continue;
                }
            }
        }
        merged.push(item);
    }

    let changed = merged.len() != orig_len;
    blocks[id].items = merged;
    changed
}

#[derive(Clone, Copy)]
struct RuleMeta {
    mask: u64,
    unmasked_bloom: u64,
    has_all: bool,
    has_standard: bool,
    body_hash: u64,
    unmergeable_sel: bool,
}

fn compute_rule_meta(block: &Block<'_>) -> RuleMeta {
    let mut mask = 0u64;
    let mut unmasked_bloom = 0u64;
    let mut has_all = false;
    let mut has_standard = false;
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for item in &block.items {
        let RuleItem::Decl(d) = item else {
            continue;
        };
        if !d.is_custom {
            has_standard = true;
        }
        let m = property_overlap_mask(&d.prop);
        if m == GROUP_ALL {
            has_all = true;
        }
        if m == 0 {
            let key = unmasked_bloom_key(&d.prop, d.is_custom);
            let bit = fnv_update(0xcbf2_9ce4_8422_2325, key.as_bytes()) & 63;
            unmasked_bloom |= 1u64 << bit;
        } else {
            mask |= m;
        }
        h = fnv_update(h, d.prop.as_bytes());
        h = fnv_update(h, b":");
        h = fnv_update(h, d.value.as_bytes());
        if d.important {
            h = fnv_update(h, b"!i");
        }
        h = fnv_update(h, b";");
    }
    let unmergeable_sel = match &block.header {
        BlockHeader::StyleRule { selector } => {
            selector.contains("/*") || has_unmergeable_selector_pseudo(selector)
        }
        _ => true,
    };
    RuleMeta {
        mask,
        unmasked_bloom,
        has_all,
        has_standard,
        body_hash: h,
        unmergeable_sel,
    }
}

fn fnv_update(mut hash: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// Maximum forward rule-merge scan distance per rule, keeping same-selector
/// and same-body merging linear in total rule count on large stylesheets.
const MAX_RULE_MERGE_WINDOW: usize = 256;

/// Maximum pairwise declaration comparisons in the unmasked bloom fallback of
/// `rules_are_property_disjoint`; larger pairs conservatively return `false`.
const MAX_DISJOINT_PAIR_CHECKS: usize = 16_384;

fn rules_are_property_disjoint(
    a: &[RuleItem<'_>],
    meta_a: RuleMeta,
    b: &[RuleItem<'_>],
    meta_b: RuleMeta,
) -> bool {
    if (meta_a.has_all && meta_b.has_standard) || (meta_b.has_all && meta_a.has_standard) {
        return false;
    }
    if (meta_a.mask & meta_b.mask) != 0 {
        return false;
    }
    if (meta_a.unmasked_bloom & meta_b.unmasked_bloom) == 0 {
        return true;
    }
    if a.len().saturating_mul(b.len()) > MAX_DISJOINT_PAIR_CHECKS {
        return false;
    }
    for ia in a {
        let RuleItem::Decl(da) = ia else {
            return false;
        };
        if property_overlap_mask(&da.prop) != 0 {
            continue;
        }
        for ib in b {
            let RuleItem::Decl(db) = ib else {
                return false;
            };
            if properties_overlap(&da.prop, &db.prop) {
                return false;
            }
        }
    }
    true
}

fn decl_bodies_equal(a: &[RuleItem<'_>], b: &[RuleItem<'_>]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b.iter()).all(|(ia, ib)| match (ia, ib) {
        (RuleItem::Decl(da), RuleItem::Decl(db)) => da == db,
        _ => false,
    })
}

fn merge_same_selector_rules<'a>(
    id: usize,
    blocks: &mut [Block<'a>],
    options: CssMinifyOptions,
) -> bool {
    let mut items = std::mem::take(&mut blocks[id].items);
    let orig_len = items.len();
    let mut metas: Vec<Option<RuleMeta>> = items
        .iter()
        .map(|item| match item {
            RuleItem::BlockRef(bid) if blocks[*bid].is_mergeable_style_rule() => {
                Some(compute_rule_meta(&blocks[*bid]))
            }
            _ => None,
        })
        .collect();
    let mut i = 0usize;

    while i < items.len() {
        let (RuleItem::BlockRef(aid), Some(mut meta_a)) = (&items[i], metas[i]) else {
            i += 1;
            continue;
        };
        let aid = *aid;
        let BlockHeader::StyleRule {
            selector: ref sel_a,
        } = blocks[aid].header
        else {
            i += 1;
            continue;
        };
        let sel_a = sel_a.clone();

        let mut advance = true;
        let mut j = i + 1;
        let mut scanned = 0usize;
        while j < items.len() && scanned < MAX_RULE_MERGE_WINDOW {
            scanned += 1;
            let (RuleItem::BlockRef(bid), Some(meta_b)) = (&items[j], metas[j]) else {
                break;
            };
            let bid = *bid;

            let same_sel = matches!(
                &blocks[bid].header,
                BlockHeader::StyleRule { selector } if selector == &sel_a
            );
            if !same_sel {
                j += 1;
                continue;
            }

            let can_pull_back = ((i + 1)..j).all(|m| match (&items[m], metas[m]) {
                (RuleItem::BlockRef(mid_id), Some(mm)) => rules_are_property_disjoint(
                    &blocks[*mid_id].items,
                    mm,
                    &blocks[bid].items,
                    meta_b,
                ),
                _ => false,
            });
            if can_pull_back {
                let mut b_items = std::mem::take(&mut blocks[bid].items);
                blocks[aid].items.append(&mut b_items);
                optimize_decl_runs(&mut blocks[aid].items, options);
                let updated = compute_rule_meta(&blocks[aid]);
                metas[i] = Some(updated);
                meta_a = updated;
                items.remove(j);
                metas.remove(j);
                continue;
            }

            let can_push_forward = ((i + 1)..j).all(|m| match (&items[m], metas[m]) {
                (RuleItem::BlockRef(mid_id), Some(mm)) => rules_are_property_disjoint(
                    &blocks[*mid_id].items,
                    mm,
                    &blocks[aid].items,
                    meta_a,
                ),
                _ => false,
            });
            if can_push_forward {
                let mut combined = std::mem::take(&mut blocks[aid].items);
                let mut b_items = std::mem::take(&mut blocks[bid].items);
                combined.append(&mut b_items);
                optimize_decl_runs(&mut combined, options);
                blocks[bid].items = combined;
                metas[j] = Some(compute_rule_meta(&blocks[bid]));
                items.remove(i);
                metas.remove(i);
                advance = false;
                break;
            }

            break;
        }
        if advance {
            i += 1;
        }
    }

    let changed = items.len() != orig_len;
    blocks[id].items = items;
    changed
}

fn merge_same_body_rules<'a>(
    id: usize,
    blocks: &mut [Block<'a>],
    options: CssMinifyOptions,
) -> bool {
    let mut items = std::mem::take(&mut blocks[id].items);
    let orig_len = items.len();
    let mut metas: Vec<Option<RuleMeta>> = items
        .iter()
        .map(|item| match item {
            RuleItem::BlockRef(bid) if blocks[*bid].is_mergeable_style_rule() => {
                Some(compute_rule_meta(&blocks[*bid]))
            }
            _ => None,
        })
        .collect();
    let mut i = 0usize;

    while i < items.len() {
        let (RuleItem::BlockRef(aid), Some(meta_a)) = (&items[i], metas[i]) else {
            i += 1;
            continue;
        };
        if meta_a.unmergeable_sel {
            i += 1;
            continue;
        }
        let aid = *aid;

        let mut j = i + 1;
        let mut scanned = 0usize;
        while j < items.len() && scanned < MAX_RULE_MERGE_WINDOW {
            scanned += 1;
            let (RuleItem::BlockRef(bid), Some(meta_b)) = (&items[j], metas[j]) else {
                break;
            };
            let bid = *bid;

            if meta_b.unmergeable_sel {
                if !rules_are_property_disjoint(
                    &blocks[bid].items,
                    meta_b,
                    &blocks[aid].items,
                    meta_a,
                ) {
                    break;
                }
                j += 1;
                continue;
            }

            if meta_b.body_hash == meta_a.body_hash
                && decl_bodies_equal(&blocks[bid].items, &blocks[aid].items)
            {
                let can_merge = ((i + 1)..j).all(|m| match (&items[m], metas[m]) {
                    (RuleItem::BlockRef(mid_id), Some(mm)) => rules_are_property_disjoint(
                        &blocks[*mid_id].items,
                        mm,
                        &blocks[aid].items,
                        meta_a,
                    ),
                    _ => false,
                });
                if can_merge {
                    let sel_b_owned = match &blocks[bid].header {
                        BlockHeader::StyleRule { selector } => selector.clone(),
                        _ => break,
                    };
                    if let BlockHeader::StyleRule { selector } = &mut blocks[aid].header {
                        let s = selector.to_mut();
                        s.push(',');
                        s.push_str(&sel_b_owned);
                        if options.sort_declarations {
                            *s = canonicalize_selector_list(s);
                        }
                    }
                    items.remove(j);
                    metas.remove(j);
                    continue;
                }
                break;
            }

            if !rules_are_property_disjoint(&blocks[bid].items, meta_b, &blocks[aid].items, meta_a)
            {
                break;
            }
            j += 1;
        }
        i += 1;
    }

    let changed = items.len() != orig_len;
    blocks[id].items = items;
    changed
}

fn emit_arena(blocks: &[Block<'_>], out: &mut String) {
    // Explicit iterative frame stack: `(block_id, next_item_idx, pending_semi)`.
    let mut stack: Vec<(usize, usize, bool)> = Vec::with_capacity(16);
    stack.push((0, 0, false));

    while let Some((block_id, idx, pending_semi)) = stack.last_mut() {
        let bid = *block_id;
        let items = &blocks[bid].items;
        if *idx >= items.len() {
            let is_root = matches!(blocks[bid].header, BlockHeader::Root);
            if !is_root {
                // Drop trailing `;` before `}`!
                out.push('}');
            } else if *pending_semi {
                out.push(';');
            }
            stack.pop();
            continue;
        }

        let item = &items[*idx];
        *idx += 1;
        match item {
            RuleItem::Decl(d) => {
                if *pending_semi {
                    out.push(';');
                }
                out.push_str(&d.prop);
                out.push(':');
                out.push_str(&d.value);
                if d.important {
                    out.push_str("!important");
                }
                *pending_semi = true;
            }
            RuleItem::AtStmt(stmt) => {
                if *pending_semi {
                    out.push(';');
                    *pending_semi = false;
                }
                out.push_str(stmt);
            }
            RuleItem::Raw(raw) => {
                if *pending_semi {
                    out.push(';');
                    *pending_semi = false;
                }
                out.push_str(raw);
            }
            RuleItem::BlockRef(cid) => {
                if *pending_semi {
                    out.push(';');
                    *pending_semi = false;
                }
                match &blocks[*cid].header {
                    BlockHeader::StyleRule { selector } => out.push_str(selector),
                    BlockHeader::AtBlock { prelude, .. } => out.push_str(prelude),
                    BlockHeader::Root => {}
                }
                out.push('{');
                stack.push((*cid, 0, false));
            }
        }
    }
}
