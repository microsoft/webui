// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Build-time CSS `@layer` lowering.
//!
//! Dynamically toggling `<link>` stylesheets containing `@layer` rules triggers
//! full-document style and compositor tile invalidations in Chromium Blink
//! (`kCascadeLayersChanged`). Lowering declared `@layer` blocks at build time:
//!
//! 1. Validates `@layer` statements and blocks against a declared global layer
//!    order (lowest priority first, highest priority last).
//! 2. Sorts layered rules by `(layer_rank, selector_specificity, source_order)`
//!    and lowers each layered selector via `:where(...)` (keeping pseudo-elements
//!    outside `:where(...)`), so unlayered rules always outrank lowered layers
//!    and higher-specificity rules within a layer retain priority over
//!    lower-specificity rules.
//! 3. Leaves unlayered rules intact after all lowered layers, coalesces adjacent
//!    identical conditional wrappers (`@media`, `@supports`, `@container`, …),
//!    and fails explicitly on constructs whose semantics cannot be preserved
//!    statically (`!important` inside a lowered layer, `revert-layer`,
//!    anonymous `@layer`, `@import ... layer(...)`, undeclared or conflicting
//!    layer orders, and nested style rules inside a lowered layer).
//!
//! The scanner and rewriter are strictly iterative with zero recursion and zero
//! regular expressions.

mod selector;
#[cfg(test)]
mod tests;

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;

use crate::scan::{
    block_comment_end, css_escape_end, css_identifier_eq, find_css_line_comment_end, ident_end,
    is_css_line_comment_start, is_ident_start_byte, is_legal_css_comment, next_char_boundary,
    quoted_end, unquoted_url_end,
};

pub use selector::{compute_specificity, SelectorSpecificity};
use selector::{skip_bracketed, skip_parens, split_selector_list, wrap_selector_in_where};

/// Options controlling build-time `@layer` lowering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayerLowerOptions<'a> {
    /// Declared cascade layer names in ascending priority order (lowest
    /// priority first, highest priority last). Unlayered rules always sort
    /// after all declared layers.
    pub layers: &'a [String],
}

/// Explicit failure returned when a stylesheet contains an `@layer` construct
/// that cannot be safely lowered without altering CSS Cascade Level 5 semantics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LayerLowerError {
    /// Stylesheet contains unmatched `{` or `}` delimiters.
    UnbalancedBraces,
    /// `@import ... layer(...)` requires external import resolution.
    LayeredImport,
    /// Anonymous `@layer { ... }` has no stable cross-stylesheet name.
    AnonymousLayer,
    /// A `@layer` rule names a layer absent from `lower_cascade_layers`.
    UndeclaredLayer {
        /// The undeclared layer name.
        name: String,
    },
    /// A `@layer a, b;` declaration contradicts the configured layer order.
    ConflictingLayerOrder {
        /// The layer listed earlier in the stylesheet statement.
        earlier: String,
        /// The layer listed later in the stylesheet statement.
        later: String,
    },
    /// `!important` inside a lowered `@layer` would invert cascade priority.
    ImportantInLayer {
        /// The layer containing the `!important` declaration.
        layer: String,
    },
    /// `revert-layer` depends on runtime cascade layers.
    RevertLayerKeyword,
    /// Nested style or at-rules inside a lowered style rule cannot be
    /// specificity-sorted independently.
    NestedRuleInLayer {
        /// The layer containing the nested rule.
        layer: String,
        /// The enclosing selector text.
        selector: String,
    },
    /// A selector inside a lowered `@layer` retains residual specificity that
    /// could beat higher-layer or unlayered rules (for example `:host .title`,
    /// `:host:hover`, `:host(.a):host(.b)`, or a pseudo-class after a
    /// pseudo-element).
    UnsupportedSelectorInLayer {
        /// The layer containing the unsupported selector.
        layer: String,
        /// The offending selector text.
        selector: String,
    },
}

impl fmt::Display for LayerLowerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnbalancedBraces => {
                write!(f, "cannot lower @layer rules: unbalanced braces in CSS")
            }
            Self::LayeredImport => write!(
                f,
                "cannot lower `@import ... layer(...)`: resolve or inline layered imports before lowering @layer"
            ),
            Self::AnonymousLayer => write!(
                f,
                "cannot lower anonymous `@layer {{ ... }}`: give the layer an explicit name and list it in `lowerCascadeLayers`"
            ),
            Self::UndeclaredLayer { name } => write!(
                f,
                "cannot lower undeclared `@layer {name}`: add \"{name}\" to `lowerCascadeLayers` in its desired cascade position"
            ),
            Self::ConflictingLayerOrder { earlier, later } => write!(
                f,
                "stylesheet declares `@layer {earlier}, {later};` which contradicts `lowerCascadeLayers` order"
            ),
            Self::ImportantInLayer { layer } => write!(
                f,
                "cannot lower `!important` inside `@layer {layer}` because CSS Cascade Level 5 reverses layer priority for `!important` declarations"
            ),
            Self::RevertLayerKeyword => write!(
                f,
                "cannot lower CSS containing `revert-layer` because `revert-layer` depends on runtime cascade layers"
            ),
            Self::NestedRuleInLayer { layer, selector } => write!(
                f,
                "cannot lower nested rule inside `@layer {layer}` selector `{selector}`: flatten nested rules inside lowered layers"
            ),
            Self::UnsupportedSelectorInLayer { layer, selector } => write!(
                f,
                "cannot lower selector `{selector}` inside `@layer {layer}` without preserving residual specificity that can beat higher-layer or unlayered rules"
            ),
        }
    }
}

/// Result of [`lower_cascade_layers_detailed`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoweredCss<'a> {
    /// Lowered stylesheet text (borrowed unchanged on the zero-allocation fast
    /// path).
    pub css: Cow<'a, str>,
    /// Whether the stylesheet contained at least one rule lowered out of a
    /// `@layer { ... }` block (as opposed to only `@layer a, b;` statements or
    /// unlayered rules).
    pub had_layered_rules: bool,
}

impl std::error::Error for LayerLowerError {}

enum WalkFrame {
    Root,
    Layer { prev_layer: Option<String> },
    Conditional,
}

struct LoweredEntry<'a> {
    layer_rank: Option<usize>,
    specificity: SelectorSpecificity,
    source_order: usize,
    conditionals: Vec<&'a str>,
    body: Cow<'a, str>,
}

/// Lower declared `@layer` statements and blocks in `source` into
/// specificity-sorted `:where(...)` rules.
///
/// Returns `Ok(Cow::Borrowed(source))` with zero allocations when
/// `options.layers` is empty or `source` contains no `@layer` / `revert-layer`
/// tokens.
///
/// # Errors
///
/// Returns [`LayerLowerError`] when `source` contains an unsupported or
/// contradictory `@layer` construct.
pub fn lower_cascade_layers<'a>(
    source: &'a str,
    options: &LayerLowerOptions<'_>,
) -> Result<Cow<'a, str>, LayerLowerError> {
    lower_cascade_layers_detailed(source, options).map(|result| result.css)
}

/// Lower declared `@layer` statements and blocks in `source` and report whether
/// any layered rules were emitted.
///
/// # Errors
///
/// Returns [`LayerLowerError`] when `source` contains an unsupported or
/// contradictory `@layer` construct.
pub fn lower_cascade_layers_detailed<'a>(
    source: &'a str,
    options: &LayerLowerOptions<'_>,
) -> Result<LoweredCss<'a>, LayerLowerError> {
    if options.layers.is_empty() || !needs_layer_pass(source) {
        return Ok(LoweredCss {
            css: Cow::Borrowed(source),
            had_layered_rules: false,
        });
    }

    let layer_ranks: HashMap<&str, usize> = options
        .layers
        .iter()
        .enumerate()
        .map(|(rank, name)| (name.as_str(), rank))
        .collect();

    let mut state = LowerState::new(source, &layer_ranks);
    state.walk()?;
    let had_layered_rules = state.had_layered_rules;
    Ok(LoweredCss {
        css: Cow::Owned(state.emit()),
        had_layered_rules,
    })
}

struct LowerState<'a, 'r> {
    source: &'a str,
    layer_ranks: &'r HashMap<&'r str, usize>,
    frames: Vec<WalkFrame>,
    current_layer: Option<String>,
    cond_stack: Vec<&'a str>,
    leading_at_stmts: Vec<&'a str>,
    entries: Vec<LoweredEntry<'a>>,
    next_order: usize,
    had_layered_rules: bool,
}

impl<'a, 'r> LowerState<'a, 'r> {
    fn new(source: &'a str, layer_ranks: &'r HashMap<&'r str, usize>) -> Self {
        Self {
            source,
            layer_ranks,
            frames: vec![WalkFrame::Root],
            current_layer: None,
            cond_stack: Vec::new(),
            leading_at_stmts: Vec::new(),
            entries: Vec::new(),
            next_order: 0,
            had_layered_rules: false,
        }
    }

    fn current_layer_rank(&self) -> Option<usize> {
        self.current_layer
            .as_deref()
            .and_then(|name| self.layer_ranks.get(name).copied())
    }

    fn push_entry(
        &mut self,
        layer_rank: Option<usize>,
        specificity: SelectorSpecificity,
        body: Cow<'a, str>,
    ) {
        let source_order = self.next_order;
        self.next_order += 1;
        self.entries.push(LoweredEntry {
            layer_rank,
            specificity,
            source_order,
            conditionals: self.cond_stack.clone(),
            body,
        });
    }

    fn walk(&mut self) -> Result<(), LayerLowerError> {
        let bytes = self.source.as_bytes();
        let mut i = 0usize;

        while i < bytes.len() {
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= bytes.len() {
                break;
            }

            if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                let end = block_comment_end(self.source, i);
                let comment = &self.source[i..end];
                if is_legal_css_comment(comment) {
                    let rank = self.current_layer_rank();
                    self.push_entry(rank, SelectorSpecificity::default(), Cow::Borrowed(comment));
                }
                i = end;
                continue;
            }

            if is_css_line_comment_start(self.source, i) {
                let end = find_css_line_comment_end(self.source, i + 2);
                let with_nl = if bytes.get(end) == Some(&b'\n') {
                    end + 1
                } else {
                    end
                };
                let comment = &self.source[i..with_nl];
                if is_legal_css_comment(comment) {
                    let rank = self.current_layer_rank();
                    self.push_entry(rank, SelectorSpecificity::default(), Cow::Borrowed(comment));
                }
                i = with_nl;
                continue;
            }

            if bytes[i] == b';' {
                i += 1;
                continue;
            }

            if bytes[i] == b'}' {
                match self.frames.pop() {
                    Some(WalkFrame::Layer { prev_layer }) => {
                        self.current_layer = prev_layer;
                    }
                    Some(WalkFrame::Conditional) => {
                        self.cond_stack.pop();
                    }
                    Some(WalkFrame::Root) | None => {
                        return Err(LayerLowerError::UnbalancedBraces);
                    }
                }
                i += 1;
                continue;
            }

            if bytes[i] == b'@' {
                i = self.parse_at_rule(i)?;
                continue;
            }

            i = self.parse_style_rule(i)?;
        }

        if self.frames.len() != 1 {
            return Err(LayerLowerError::UnbalancedBraces);
        }
        Ok(())
    }

    fn parse_at_rule(&mut self, start: usize) -> Result<usize, LayerLowerError> {
        let bytes = self.source.as_bytes();
        let name_end = ident_end(bytes, start + 1, bytes.len());
        let name = &self.source[start + 1..name_end];
        let (delim_pos, delim) = scan_to_rule_delimiter(self.source, name_end)?;
        let prelude = &self.source[name_end..delim_pos];

        if css_identifier_eq(name, "layer") {
            return self.handle_layer_at_rule(prelude, delim_pos, delim);
        }
        if css_identifier_eq(name, "import") {
            if import_prelude_has_layer(prelude) {
                return Err(LayerLowerError::LayeredImport);
            }
            let stmt = &self.source[start..=delim_pos];
            if self.current_layer.is_none() && self.cond_stack.is_empty() {
                self.leading_at_stmts.push(stmt);
            } else {
                let rank = self.current_layer_rank();
                self.push_entry(rank, SelectorSpecificity::default(), Cow::Borrowed(stmt));
            }
            return Ok(delim_pos + 1);
        }
        if (css_identifier_eq(name, "charset") || css_identifier_eq(name, "namespace"))
            && delim == b';'
        {
            let stmt = &self.source[start..=delim_pos];
            if self.current_layer.is_none() && self.cond_stack.is_empty() {
                self.leading_at_stmts.push(stmt);
            } else {
                let rank = self.current_layer_rank();
                self.push_entry(rank, SelectorSpecificity::default(), Cow::Borrowed(stmt));
            }
            return Ok(delim_pos + 1);
        }

        if delim == b'{' && is_conditional_grouping_at_rule(name) {
            let header = self.source[start..delim_pos].trim_end();
            self.cond_stack.push(header);
            self.frames.push(WalkFrame::Conditional);
            return Ok(delim_pos + 1);
        }

        let end = if delim == b'{' {
            matching_brace_end(self.source, delim_pos)?
        } else {
            delim_pos + 1
        };
        let raw = &self.source[start..end];
        if contains_revert_layer_keyword(raw) {
            return Err(LayerLowerError::RevertLayerKeyword);
        }
        let rank = self.current_layer_rank();
        if rank.is_some() {
            self.had_layered_rules = true;
        }
        self.push_entry(rank, SelectorSpecificity::default(), Cow::Borrowed(raw));
        Ok(end)
    }

    fn handle_layer_at_rule(
        &mut self,
        prelude: &'a str,
        delim_pos: usize,
        delim: u8,
    ) -> Result<usize, LayerLowerError> {
        let cleaned = strip_comments(prelude);
        let trimmed = cleaned.trim();
        if delim == b';' {
            if trimmed.is_empty() {
                return Err(LayerLowerError::AnonymousLayer);
            }
            let mut prev: Option<(String, usize)> = None;
            for part in trimmed.split(',') {
                let segment = part.trim();
                if segment.is_empty() {
                    continue;
                }
                let full_name = self.resolve_layer_name(segment);
                let rank = self.lookup_layer_rank(&full_name)?;
                if let Some((earlier_name, earlier_rank)) = &prev {
                    if *earlier_rank > rank {
                        return Err(LayerLowerError::ConflictingLayerOrder {
                            earlier: earlier_name.clone(),
                            later: full_name,
                        });
                    }
                }
                prev = Some((full_name, rank));
            }
            return Ok(delim_pos + 1);
        }

        if trimmed.is_empty() {
            return Err(LayerLowerError::AnonymousLayer);
        }
        let full_name = self.resolve_layer_name(trimmed);
        let _ = self.lookup_layer_rank(&full_name)?;
        let prev_layer = self.current_layer.replace(full_name);
        self.frames.push(WalkFrame::Layer { prev_layer });
        Ok(delim_pos + 1)
    }

    fn resolve_layer_name(&self, name: &str) -> String {
        match &self.current_layer {
            Some(outer) => {
                let mut combined = String::with_capacity(outer.len() + 1 + name.len());
                combined.push_str(outer);
                combined.push('.');
                combined.push_str(name);
                combined
            }
            None => name.to_string(),
        }
    }

    fn lookup_layer_rank(&self, name: &str) -> Result<usize, LayerLowerError> {
        self.layer_ranks
            .get(name)
            .copied()
            .ok_or_else(|| LayerLowerError::UndeclaredLayer {
                name: name.to_string(),
            })
    }

    fn parse_style_rule(&mut self, start: usize) -> Result<usize, LayerLowerError> {
        let (brace_pos, delim) = scan_to_rule_delimiter(self.source, start)?;
        if delim != b'{' {
            return Err(LayerLowerError::UnbalancedBraces);
        }
        let block_end = matching_brace_end(self.source, brace_pos)?;
        let inner = &self.source[brace_pos + 1..block_end - 1];
        if contains_revert_layer_keyword(inner) {
            return Err(LayerLowerError::RevertLayerKeyword);
        }

        let Some(layer_name) = self.current_layer.clone() else {
            let raw = &self.source[start..block_end];
            self.push_entry(None, SelectorSpecificity::default(), Cow::Borrowed(raw));
            return Ok(block_end);
        };

        let selector_raw = self.source[start..brace_pos].trim();
        if contains_nested_block(inner) {
            return Err(LayerLowerError::NestedRuleInLayer {
                layer: layer_name,
                selector: selector_raw.to_string(),
            });
        }
        if contains_important_decl(inner) {
            return Err(LayerLowerError::ImportantInLayer { layer: layer_name });
        }

        let rank = self.lookup_layer_rank(&layer_name)?;
        let block_text = &self.source[brace_pos..block_end];
        let selectors = split_selector_list(selector_raw);
        for sel in selectors {
            let spec = compute_specificity(sel);
            let mut lowered = String::with_capacity(sel.len() + 16 + block_text.len());
            wrap_selector_in_where(sel, &layer_name, &mut lowered)?;
            lowered.push_str(block_text);
            self.had_layered_rules = true;
            self.push_entry(Some(rank), spec, Cow::Owned(lowered));
        }
        Ok(block_end)
    }

    fn emit(mut self) -> String {
        self.entries.sort_by(|a, b| {
            let key = |entry: &LoweredEntry<'_>| match entry.layer_rank {
                Some(rank) => (0u8, rank, entry.specificity, entry.source_order),
                None => (
                    1u8,
                    0usize,
                    SelectorSpecificity::default(),
                    entry.source_order,
                ),
            };
            key(a).cmp(&key(b))
        });

        let mut out = String::with_capacity(self.source.len() + 64);
        for stmt in &self.leading_at_stmts {
            out.push_str(stmt);
            out.push('\n');
        }

        let mut open_conds: Vec<&str> = Vec::new();
        for entry in &self.entries {
            let common = open_conds
                .iter()
                .zip(entry.conditionals.iter())
                .take_while(|(left, right)| left == right)
                .count();
            while open_conds.len() > common {
                open_conds.pop();
                out.push('}');
            }
            for &cond in &entry.conditionals[common..] {
                out.push_str(cond);
                out.push('{');
                open_conds.push(cond);
            }
            out.push_str(&entry.body);
        }
        while open_conds.pop().is_some() {
            out.push('}');
        }
        out
    }
}

/// Fast zero-allocation check for whether a stylesheet mentions `@layer`,
/// `@import ... layer`, or `revert-layer`.
fn needs_layer_pass(source: &str) -> bool {
    let bytes = source.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => i = quoted_end(source, i),
            b'/' if bytes.get(i + 1) == Some(&b'*') => i = block_comment_end(source, i),
            b'\\' => i = css_escape_end(bytes, i, bytes.len()),
            b'@' => {
                let end = ident_end(bytes, i + 1, bytes.len());
                let name = &source[i + 1..end];
                if css_identifier_eq(name, "layer") || css_identifier_eq(name, "import") {
                    return true;
                }
                i = end;
            }
            b if is_ident_start_byte(b) => {
                if let Some(url_end) = unquoted_url_end(bytes, i) {
                    i = url_end;
                    continue;
                }
                let end = ident_end(bytes, i, bytes.len());
                if css_identifier_eq(&source[i..end], "revert-layer") {
                    return true;
                }
                i = end;
            }
            _ => i = next_char_boundary(source, i),
        }
    }
    false
}

fn is_conditional_grouping_at_rule(name: &str) -> bool {
    css_identifier_eq(name, "media")
        || css_identifier_eq(name, "supports")
        || css_identifier_eq(name, "container")
        || css_identifier_eq(name, "starting-style")
        || css_identifier_eq(name, "scope")
        || css_identifier_eq(name, "document")
        || css_identifier_eq(name, "-moz-document")
}

fn scan_to_rule_delimiter(source: &str, mut i: usize) -> Result<(usize, u8), LayerLowerError> {
    let bytes = source.as_bytes();
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => i = quoted_end(source, i),
            b'/' if bytes.get(i + 1) == Some(&b'*') => i = block_comment_end(source, i),
            b'\\' => i = css_escape_end(bytes, i, bytes.len()),
            b'(' => {
                paren_depth += 1;
                i += 1;
            }
            b')' => {
                paren_depth = paren_depth.saturating_sub(1);
                i += 1;
            }
            b'[' => {
                bracket_depth += 1;
                i += 1;
            }
            b']' => {
                bracket_depth = bracket_depth.saturating_sub(1);
                i += 1;
            }
            b'{' | b';' if paren_depth == 0 && bracket_depth == 0 => return Ok((i, bytes[i])),
            b'}' if paren_depth == 0 && bracket_depth == 0 => {
                return Err(LayerLowerError::UnbalancedBraces);
            }
            _ => i = next_char_boundary(source, i),
        }
    }
    Err(LayerLowerError::UnbalancedBraces)
}

fn matching_brace_end(source: &str, open_brace: usize) -> Result<usize, LayerLowerError> {
    let bytes = source.as_bytes();
    let mut i = open_brace + 1;
    let mut depth = 1usize;
    while i < bytes.len() && depth > 0 {
        match bytes[i] {
            b'"' | b'\'' => i = quoted_end(source, i),
            b'/' if bytes.get(i + 1) == Some(&b'*') => i = block_comment_end(source, i),
            b'\\' => i = css_escape_end(bytes, i, bytes.len()),
            b'{' => {
                depth += 1;
                i += 1;
            }
            b'}' => {
                depth -= 1;
                i += 1;
            }
            _ => i = next_char_boundary(source, i),
        }
    }
    if depth == 0 {
        Ok(i)
    } else {
        Err(LayerLowerError::UnbalancedBraces)
    }
}

fn import_prelude_has_layer(prelude: &str) -> bool {
    let bytes = prelude.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => i = quoted_end(prelude, i),
            b'/' if bytes.get(i + 1) == Some(&b'*') => i = block_comment_end(prelude, i),
            b'\\' => i = css_escape_end(bytes, i, bytes.len()),
            b if is_ident_start_byte(b) => {
                if let Some(url_end) = unquoted_url_end(bytes, i) {
                    i = url_end;
                    continue;
                }
                let end = ident_end(bytes, i, bytes.len());
                if css_identifier_eq(&prelude[i..end], "layer") {
                    return true;
                }
                i = end;
            }
            _ => i = next_char_boundary(prelude, i),
        }
    }
    false
}

fn strip_comments(slice: &str) -> Cow<'_, str> {
    if !slice.contains("/*") {
        return Cow::Borrowed(slice);
    }
    let bytes = slice.as_bytes();
    let mut out = String::with_capacity(slice.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i = block_comment_end(slice, i);
        } else if matches!(bytes[i], b'"' | b'\'') {
            let end = quoted_end(slice, i);
            out.push_str(&slice[i..end]);
            i = end;
        } else {
            let next = next_char_boundary(slice, i);
            out.push_str(&slice[i..next]);
            i = next;
        }
    }
    Cow::Owned(out)
}

fn contains_nested_block(body: &str) -> bool {
    let bytes = body.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => i = quoted_end(body, i),
            b'/' if bytes.get(i + 1) == Some(&b'*') => i = block_comment_end(body, i),
            b'\\' => i = css_escape_end(bytes, i, bytes.len()),
            b'(' => i = skip_parens(body, i),
            b'[' => i = skip_bracketed(body, i),
            b'{' => return true,
            _ => i = next_char_boundary(body, i),
        }
    }
    false
}

fn contains_important_decl(body: &str) -> bool {
    let bytes = body.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => i = quoted_end(body, i),
            b'/' if bytes.get(i + 1) == Some(&b'*') => i = block_comment_end(body, i),
            b'\\' => i = css_escape_end(bytes, i, bytes.len()),
            b'!' => {
                i += 1;
                while i < bytes.len() {
                    if bytes[i].is_ascii_whitespace() {
                        i += 1;
                    } else if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                        i = block_comment_end(body, i);
                    } else {
                        break;
                    }
                }
                if i < bytes.len() && is_ident_start_byte(bytes[i]) {
                    let end = ident_end(bytes, i, bytes.len());
                    if css_identifier_eq(&body[i..end], "important") {
                        return true;
                    }
                    i = end;
                }
            }
            _ => i = next_char_boundary(body, i),
        }
    }
    false
}

fn contains_revert_layer_keyword(body: &str) -> bool {
    let bytes = body.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => i = quoted_end(body, i),
            b'/' if bytes.get(i + 1) == Some(&b'*') => i = block_comment_end(body, i),
            b'\\' => i = css_escape_end(bytes, i, bytes.len()),
            b if is_ident_start_byte(b) => {
                if let Some(url_end) = unquoted_url_end(bytes, i) {
                    i = url_end;
                    continue;
                }
                let end = ident_end(bytes, i, bytes.len());
                if css_identifier_eq(&body[i..end], "revert-layer") {
                    return true;
                }
                i = end;
            }
            _ => i = next_char_boundary(body, i),
        }
    }
    false
}
