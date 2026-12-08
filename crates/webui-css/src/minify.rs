// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Zero-dependency, single-pass lexical CSS minifier.
//!
//! Operates iteratively over byte offsets with explicit block and parenthesis
//! stacks (zero recursion, zero regex, single pre-allocated output buffer).
//! Preserves WebUI CSS signal comments (`/*{{...}}*/`, `/*{{{...}}}*/`),
//! configurable legal comments, CSS escapes, custom property semantics,
//! `calc()`/math spacing, selector combinators, and CSS Nesting syntax.

mod classify;
mod colors;
mod props;
mod selectors;
mod shorthands;
mod structure;
mod values;

use crate::scan::{
    block_comment_end, css_escape_end, css_identifier_eq, find_css_line_comment_end, ident_end,
    is_css_line_comment_start, is_ident_start_byte, is_legal_css_comment, next_char_boundary,
    quoted_end,
};
use classify::{
    hex_pair_eq, is_conditional_group_at_rule, is_css_length_unit, is_declaration_start,
    is_declarations_only_at_rule, is_keyframes_at_rule, is_length_fn, is_math_fn, is_nth_fn,
    is_plain_css_ident, is_preserve_units_fn, is_selector_fn, is_var_fn, scan_number_parts,
    skip_lookahead_trivia, tokens_would_merge, NumberParts,
};
use props::{zero_length_mode, ZeroLengthMode};

/// How a custom comment classifier instructs the minifier to handle a comment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommentRetention {
    /// Strip the comment (ordinary CSS comment).
    Strip,
    /// Preserve verbatim as a passive comment (for example a legal/license header).
    Keep,
    /// Preserve verbatim as a value-bearing token slot (for example a template
    /// signal comment such as `/*{{color}}*/` that expands to CSS text at
    /// runtime), keeping required adjacent whitespace and preceding semicolons.
    KeepAsToken,
}

/// Options controlling lexical CSS minification.
#[derive(Debug, Clone, Copy)]
pub struct CssMinifyOptions {
    /// Preserve legal CSS comments (`/*! ... */`, `@license`, `@preserve`, and
    /// `//! ...` when `allow_line_comments` is enabled). Defaults to `true`.
    pub preserve_legal_comments: bool,
    /// Recognize `//` line comments outside strings and unquoted URLs.
    ///
    /// Defaults to `false` for standard CSS. Template/compiler hosts that
    /// support `//` line comments in authored CSS can set this to `true`.
    pub allow_line_comments: bool,
    /// Optional classifier evaluated on every block comment before applying
    /// `preserve_legal_comments`. Return `Some(CommentRetention)` to override
    /// handling, or `None` to fall back to the default legal-comment policy.
    pub classify_comment: Option<fn(&str) -> Option<CommentRetention>>,
    /// Normalize decimal numbers (`0.5` -> `.5`, `1.0` -> `1`) in standard declaration values.
    pub shorten_numbers: bool,
    /// Shorten 6- and 8-digit hex colors (`#aabbcc` -> `#abc`) in standard declaration values.
    pub shorten_hex_colors: bool,
    /// Strip length units from `0px`/`0rem`/etc. in spec-safe declaration value positions.
    pub strip_zero_length_units: bool,
    /// Unquote attribute selector values that are already valid CSS identifiers (`[a="b"]` -> `[a=b]`).
    pub unquote_attr_selectors: bool,
    /// Shorten colors (`rgb()`/`rgba()`/`hsl()`/`hsla()`, named <-> hex, static `color-mix(in srgb, ...)`, `background:0 0`).
    pub shorten_colors: bool,
    /// Apply Stage A value optimizations (time units, gradients, box collapse, `font-weight`, `flex`, `transition`, `url()` unquoting, quotes).
    pub optimize_values: bool,
    /// Apply Stage A selector optimizations (`::before` -> `:before`, single `:is(...)` unwrap, `@keyframes` `from`/`100%`).
    pub optimize_selectors: bool,
    /// Apply Stage B cascade-safe structural optimizations (empty rule drop, dedup, shorthand merging, rule & at-rule merging).
    pub optimize_structure: bool,
    /// Apply Stage C canonical selector-list and cascade-safe declaration sorting for Brotli compression.
    pub sort_declarations: bool,
}

impl Default for CssMinifyOptions {
    fn default() -> Self {
        Self {
            preserve_legal_comments: true,
            allow_line_comments: false,
            classify_comment: None,
            shorten_numbers: true,
            shorten_hex_colors: true,
            strip_zero_length_units: true,
            unquote_attr_selectors: true,
            shorten_colors: true,
            optimize_values: true,
            optimize_selectors: true,
            optimize_structure: true,
            sort_declarations: true,
        }
    }
}

impl CssMinifyOptions {
    fn needs_pass2(&self) -> bool {
        self.shorten_colors
            || self.optimize_values
            || self.optimize_selectors
            || self.optimize_structure
            || self.sort_declarations
    }
}

/// Minify CSS source in a single iterative lexical pass followed by optional
/// cascade-safe value, structural, and canonical ordering passes.
#[must_use]
pub fn minify_css(source: &str, options: CssMinifyOptions) -> String {
    let mut output = String::with_capacity(source.len());
    minify_css_into(source, options, &mut output);
    output
}

/// Minify CSS source into an existing output buffer without reallocating it
/// when sufficient capacity is already present.
pub fn minify_css_into(source: &str, options: CssMinifyOptions, output: &mut String) {
    output.reserve(source.len());
    if !options.needs_pass2() {
        let mut minifier = CssMinifier::new(source, options, output);
        minifier.run();
        return;
    }

    let mut pass1 = String::with_capacity(source.len());
    let mut minifier = CssMinifier::new(source, options, &mut pass1);
    minifier.run();

    if !structure::optimize_pass2_into(&pass1, options, output) {
        output.push_str(&pass1);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BlockKind {
    RuleList,
    StyleRule,
    Keyframes,
    DeclarationsOnly,
    PropertyRule,
}

#[derive(Clone, Copy)]
struct BlockFrame {
    kind: BlockKind,
    in_keyframes: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ParenKind {
    Normal,
    LengthFn,
    Math,
    Var,
    Selector,
    Nth,
    Feature,
    PreserveUnits,
}

#[derive(Clone, Copy)]
struct ParenFrame {
    kind: ParenKind,
    /// Inside `var(...)`: whether we have passed the fallback `,`.
    var_after_comma: bool,
    /// Inside `var(...)`: whether any non-trivia token appeared after `,`.
    var_fallback_has_token: bool,
    /// Inside `var(...)`: whether whitespace appeared after `,`.
    var_fallback_saw_ws: bool,
    /// Inside `:nth-*(...)`: whether we have passed the `of` keyword.
    nth_in_of_selector: bool,
    /// Inside `@supports (--foo: )`: whether a custom property test was started.
    feature_custom_prop: bool,
    /// Inside `@supports (--foo: )`: whether we passed `:`.
    feature_after_colon: bool,
    /// Inside `@supports (--foo: )`: whether any token appeared after `:`.
    feature_has_token: bool,
    /// Inside `@supports (--foo: )`: whether whitespace appeared after `:`.
    feature_saw_ws: bool,
}

impl ParenFrame {
    fn new(kind: ParenKind) -> Self {
        Self {
            kind,
            var_after_comma: false,
            var_fallback_has_token: false,
            var_fallback_saw_ws: false,
            nth_in_of_selector: false,
            feature_custom_prop: false,
            feature_after_colon: false,
            feature_has_token: false,
            feature_saw_ws: false,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StmtKind {
    Start,
    Selector,
    AtRule,
    DeclName,
    DeclValue,
    CustomPropValue,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TokenKind {
    None,
    Ident,
    AtKeyword,
    Hash,
    Number,
    Dimension,
    String,
    Url,
    OpenParen,
    CloseParen,
    OpenBrace,
    CloseBrace,
    OpenBrack,
    CloseBrack,
    Colon,
    Semicolon,
    Comma,
    Combinator,
    PlusMinus,
    Slash,
    Star,
    Dot,
    Bang,
    CmpOp,
    Amp,
    Other,
}

struct CssMinifier<'a, 'out> {
    source: &'a str,
    bytes: &'a [u8],
    options: CssMinifyOptions,
    output: &'out mut String,
    index: usize,
    blocks: Vec<BlockFrame>,
    parens: Vec<ParenFrame>,
    bracket_depth: usize,
    custom_prop_brace_depth: usize,
    stmt: StmtKind,
    at_rule_name: &'a str,
    is_custom_prop: bool,
    current_prop_zero_len: ZeroLengthMode,
    custom_prop_has_token: bool,
    custom_prop_saw_ws: bool,
    has_stmt_content: bool,
    pending_semi: bool,
    pending_ws: bool,
    saw_comment_sep: bool,
    last_token: TokenKind,
    last_byte: u8,
}

impl<'a, 'out> CssMinifier<'a, 'out> {
    fn new(source: &'a str, options: CssMinifyOptions, output: &'out mut String) -> Self {
        Self {
            source,
            bytes: source.as_bytes(),
            options,
            output,
            index: 0,
            blocks: Vec::with_capacity(8),
            parens: Vec::with_capacity(8),
            bracket_depth: 0,
            custom_prop_brace_depth: 0,
            stmt: StmtKind::Start,
            at_rule_name: "",
            is_custom_prop: false,
            current_prop_zero_len: ZeroLengthMode::None,
            custom_prop_has_token: false,
            custom_prop_saw_ws: false,
            has_stmt_content: false,
            pending_semi: false,
            pending_ws: false,
            saw_comment_sep: false,
            last_token: TokenKind::None,
            last_byte: 0,
        }
    }

    fn current_block(&self) -> BlockFrame {
        self.blocks.last().copied().unwrap_or(BlockFrame {
            kind: BlockKind::RuleList,
            in_keyframes: false,
        })
    }

    fn is_selector_context(&self) -> bool {
        if let Some(frame) = self.parens.last() {
            return frame.kind == ParenKind::Selector
                || (frame.kind == ParenKind::Nth && frame.nth_in_of_selector);
        }
        self.stmt == StmtKind::Selector
    }

    fn top_paren(&self) -> Option<ParenKind> {
        self.parens.last().map(|frame| frame.kind)
    }

    fn in_preserve_units_context(&self) -> bool {
        let block = self.current_block();
        if block.in_keyframes || block.kind == BlockKind::PropertyRule {
            return true;
        }
        self.parens.iter().any(|frame| {
            matches!(
                frame.kind,
                ParenKind::Math | ParenKind::Var | ParenKind::PreserveUnits
            )
        })
    }

    fn run(&mut self) {
        while self.index < self.bytes.len() {
            let byte = self.bytes[self.index];
            if byte.is_ascii_whitespace() {
                self.consume_whitespace();
                continue;
            }
            if byte == b'/' && self.try_handle_comment() {
                continue;
            }
            if self.stmt == StmtKind::Start && !matches!(byte, b'}' | b';') {
                self.begin_statement(byte);
            }
            self.dispatch_byte(byte);
        }
        if self.stmt == StmtKind::CustomPropValue
            && !self.custom_prop_has_token
            && self.custom_prop_saw_ws
        {
            self.output.push(' ');
        }
        if self.pending_semi {
            self.output.push(';');
            self.pending_semi = false;
        }
    }

    fn consume_whitespace(&mut self) {
        while self.index < self.bytes.len() && self.bytes[self.index].is_ascii_whitespace() {
            self.index += 1;
        }
        self.pending_ws = true;
        if self.stmt == StmtKind::CustomPropValue && !self.custom_prop_has_token {
            self.custom_prop_saw_ws = true;
        }
        if let Some(frame) = self.parens.last_mut() {
            if frame.kind == ParenKind::Var
                && frame.var_after_comma
                && !frame.var_fallback_has_token
            {
                frame.var_fallback_saw_ws = true;
            } else if frame.kind == ParenKind::Feature
                && frame.feature_custom_prop
                && frame.feature_after_colon
                && !frame.feature_has_token
            {
                frame.feature_saw_ws = true;
            }
        }
    }

    fn try_handle_comment(&mut self) -> bool {
        if self.bytes.get(self.index + 1) == Some(&b'*') {
            self.handle_block_comment();
            return true;
        }
        if self.options.allow_line_comments && is_css_line_comment_start(self.source, self.index) {
            self.handle_line_comment();
            return true;
        }
        false
    }

    fn handle_block_comment(&mut self) {
        let start = self.index;
        let end = block_comment_end(self.source, start);
        let comment = &self.source[start..end];
        self.index = end;

        let retention = self
            .options
            .classify_comment
            .and_then(|classify| classify(comment))
            .unwrap_or_else(|| {
                if self.options.preserve_legal_comments && is_legal_css_comment(comment) {
                    CommentRetention::Keep
                } else {
                    CommentRetention::Strip
                }
            });

        match retention {
            CommentRetention::KeepAsToken => {
                self.flush_pending_semi();
                if self.stmt == StmtKind::Start {
                    self.output.push_str(comment);
                    self.mark_emitted_token(TokenKind::CloseBrace, b'/');
                } else {
                    self.maybe_emit_separator(TokenKind::Ident, b'/');
                    self.output.push_str(comment);
                    self.mark_emitted_token(TokenKind::Ident, b'/');
                }
            }
            CommentRetention::Keep => {
                self.flush_pending_semi();
                if self.pending_ws && self.is_selector_context() && self.prev_can_descend() {
                    self.output.push(' ');
                    self.pending_ws = false;
                }
                self.output.push_str(comment);
                self.saw_comment_sep = false;
            }
            CommentRetention::Strip => {
                if !self.pending_ws {
                    self.saw_comment_sep = true;
                }
            }
        }
    }

    fn handle_line_comment(&mut self) {
        let start = self.index;
        let end = find_css_line_comment_end(self.source, start + 2);
        let comment = &self.source[start..end];
        self.index = end;

        if self.options.preserve_legal_comments && is_legal_css_comment(comment) {
            self.flush_pending_semi();
            self.output.push_str(comment);
            if self.index < self.bytes.len() {
                self.output.push('\n');
            }
            self.pending_ws = false;
            self.saw_comment_sep = false;
            return;
        }

        if !self.pending_ws {
            self.saw_comment_sep = true;
        }
    }

    fn can_strip_zero_length(&self) -> bool {
        if !self.options.strip_zero_length_units || self.in_preserve_units_context() {
            return false;
        }
        match self.current_prop_zero_len {
            ZeroLengthMode::None => false,
            ZeroLengthMode::TopLevelAndFn => {
                self.parens.iter().all(|f| f.kind == ParenKind::LengthFn)
            }
            ZeroLengthMode::FnOnly => {
                !self.parens.is_empty() && self.parens.iter().all(|f| f.kind == ParenKind::LengthFn)
            }
        }
    }

    fn begin_statement(&mut self, byte: u8) {
        self.is_custom_prop = false;
        self.current_prop_zero_len = ZeroLengthMode::None;
        self.at_rule_name = "";
        self.has_stmt_content = false;

        if byte == b'@' {
            self.stmt = StmtKind::AtRule;
            return;
        }

        match self.current_block().kind {
            BlockKind::RuleList | BlockKind::Keyframes => {
                self.stmt = StmtKind::Selector;
            }
            BlockKind::DeclarationsOnly | BlockKind::PropertyRule => {
                self.stmt = StmtKind::DeclName;
                self.is_custom_prop = self.starts_custom_property_decl();
            }
            BlockKind::StyleRule => {
                if self.starts_custom_property_decl() {
                    self.stmt = StmtKind::DeclName;
                    self.is_custom_prop = true;
                } else if matches!(
                    byte,
                    b'&' | b'.' | b'#' | b'[' | b':' | b'*' | b'>' | b'+' | b'~'
                ) {
                    self.stmt = StmtKind::Selector;
                } else if is_declaration_start(
                    self.source,
                    self.index,
                    self.options.allow_line_comments,
                ) {
                    self.stmt = StmtKind::DeclName;
                } else {
                    self.stmt = StmtKind::Selector;
                }
            }
        }
    }

    fn starts_custom_property_decl(&self) -> bool {
        if self.bytes.get(self.index) != Some(&b'-')
            || self.bytes.get(self.index + 1) != Some(&b'-')
        {
            return false;
        }
        let end = ident_end(self.bytes, self.index + 2, self.bytes.len());
        if end == self.index + 2 {
            return false;
        }
        let after = skip_lookahead_trivia(self.source, end, self.options.allow_line_comments);
        self.bytes.get(after) == Some(&b':') && self.bytes.get(after + 1) != Some(&b':')
    }

    fn dispatch_byte(&mut self, byte: u8) {
        match byte {
            b'"' | b'\'' => self.handle_string(),
            b'{' => self.handle_open_brace(),
            b'}' => self.handle_close_brace(),
            b';' => self.handle_semicolon(),
            b'(' => self.handle_open_paren(ParenKind::Normal),
            b')' => self.handle_close_paren(),
            b'[' => self.handle_open_bracket(),
            b']' => self.handle_close_bracket(),
            b':' => self.handle_colon(),
            b',' => self.handle_comma(),
            b'@' => self.handle_at_keyword(),
            b'#' => self.handle_hash(),
            b'0'..=b'9' => self.handle_number(),
            b'.' if self.starts_decimal_number() => self.handle_number(),
            b'+' | b'-' if self.starts_signed_number() => self.handle_number(),
            b'-' if self.starts_ident_after_dash() => self.handle_ident(),
            b'\\' => self.handle_ident(),
            b if is_ident_start_byte(b) && b != b'-' => self.handle_ident(),
            _ => self.handle_punct(byte),
        }
    }

    fn starts_decimal_number(&self) -> bool {
        !self.is_selector_context()
            && self
                .bytes
                .get(self.index + 1)
                .is_some_and(u8::is_ascii_digit)
    }

    fn starts_signed_number(&self) -> bool {
        if self.is_selector_context() && self.bracket_depth == 0 {
            return false;
        }
        match self.bytes.get(self.index + 1) {
            Some(b) if b.is_ascii_digit() => true,
            Some(b'.') => self
                .bytes
                .get(self.index + 2)
                .is_some_and(u8::is_ascii_digit),
            _ => false,
        }
    }

    fn starts_ident_after_dash(&self) -> bool {
        matches!(
            self.bytes.get(self.index + 1),
            Some(b) if is_ident_start_byte(*b)
        )
    }

    fn handle_string(&mut self) {
        let start = self.index;
        let end = quoted_end(self.source, start);
        self.index = end;
        self.flush_pending_semi();

        if self.options.unquote_attr_selectors
            && self.is_selector_context()
            && self.bracket_depth > 0
            && self.last_token == TokenKind::CmpOp
            && end >= start + 2
            && self.bytes[end - 1] == self.bytes[start]
            && self
                .bytes
                .get(end)
                .is_none_or(|b| *b == b']' || b.is_ascii_whitespace())
        {
            let inner = &self.source[start + 1..end - 1];
            if is_plain_css_ident(inner) {
                self.maybe_emit_separator(TokenKind::Ident, inner.as_bytes()[0]);
                self.output.push_str(inner);
                self.mark_emitted_token(TokenKind::Ident, inner.as_bytes()[inner.len() - 1]);
                return;
            }
        }

        self.maybe_emit_separator(TokenKind::String, self.bytes[start]);
        self.output.push_str(&self.source[start..end]);
        self.mark_emitted_token(TokenKind::String, self.bytes[end - 1]);
    }

    fn handle_at_keyword(&mut self) {
        let start = self.index;
        let end = if self
            .bytes
            .get(start + 1)
            .is_some_and(|b| is_ident_start_byte(*b))
        {
            ident_end(self.bytes, start + 1, self.bytes.len())
        } else {
            start + 1
        };
        self.index = end;

        if end > start + 1 {
            if self.stmt == StmtKind::AtRule && self.at_rule_name.is_empty() {
                self.at_rule_name = &self.source[start + 1..end];
            }
            self.flush_pending_semi();
            self.maybe_emit_separator(TokenKind::AtKeyword, b'@');
            self.push_escaped_slice(start, end);
            self.mark_emitted_token(TokenKind::AtKeyword, self.bytes[end - 1]);
        } else {
            self.flush_pending_semi();
            self.maybe_emit_separator(TokenKind::Other, b'@');
            self.output.push('@');
            self.mark_emitted_token(TokenKind::Other, b'@');
        }
    }

    fn handle_hash(&mut self) {
        let start = self.index;
        let end = ident_end(self.bytes, start + 1, self.bytes.len());
        self.index = end;

        self.flush_pending_semi();
        if end == start + 1 {
            self.maybe_emit_separator(TokenKind::Other, b'#');
            self.output.push('#');
            self.mark_emitted_token(TokenKind::Other, b'#');
            return;
        }

        self.maybe_emit_separator(TokenKind::Hash, b'#');
        if self.stmt == StmtKind::DeclValue
            && self.options.shorten_hex_colors
            && self.try_emit_short_hex(&self.bytes[start + 1..end])
        {
            self.mark_emitted_token(TokenKind::Hash, self.output_last_byte());
            return;
        }
        self.push_escaped_slice(start, end);
        self.mark_emitted_token(TokenKind::Hash, self.output_last_byte());
    }

    fn try_emit_short_hex(&mut self, hex: &[u8]) -> bool {
        if !matches!(hex.len(), 3 | 4 | 6 | 8) || !hex.iter().all(u8::is_ascii_hexdigit) {
            return false;
        }
        self.output.push('#');
        match hex.len() {
            6 if hex_pair_eq(hex[0], hex[1])
                && hex_pair_eq(hex[2], hex[3])
                && hex_pair_eq(hex[4], hex[5]) =>
            {
                self.output.push(char::from(hex[0].to_ascii_lowercase()));
                self.output.push(char::from(hex[2].to_ascii_lowercase()));
                self.output.push(char::from(hex[4].to_ascii_lowercase()));
            }
            8 if hex_pair_eq(hex[6], b'f') && hex_pair_eq(hex[7], b'f') => {
                if hex_pair_eq(hex[0], hex[1])
                    && hex_pair_eq(hex[2], hex[3])
                    && hex_pair_eq(hex[4], hex[5])
                {
                    self.output.push(char::from(hex[0].to_ascii_lowercase()));
                    self.output.push(char::from(hex[2].to_ascii_lowercase()));
                    self.output.push(char::from(hex[4].to_ascii_lowercase()));
                } else {
                    for &b in &hex[..6] {
                        self.output.push(char::from(b.to_ascii_lowercase()));
                    }
                }
            }
            8 if hex_pair_eq(hex[0], hex[1])
                && hex_pair_eq(hex[2], hex[3])
                && hex_pair_eq(hex[4], hex[5])
                && hex_pair_eq(hex[6], hex[7]) =>
            {
                self.output.push(char::from(hex[0].to_ascii_lowercase()));
                self.output.push(char::from(hex[2].to_ascii_lowercase()));
                self.output.push(char::from(hex[4].to_ascii_lowercase()));
                self.output.push(char::from(hex[6].to_ascii_lowercase()));
            }
            _ => {
                for &b in hex {
                    self.output.push(char::from(b.to_ascii_lowercase()));
                }
            }
        }
        true
    }

    fn handle_ident(&mut self) {
        let start = self.index;
        let end = ident_end(self.bytes, start, self.bytes.len());
        self.index = end;
        let ident = &self.source[start..end];

        if self.stmt == StmtKind::DeclName && !self.is_custom_prop {
            self.current_prop_zero_len = zero_length_mode(ident);
        }

        if let Some(frame) = self.parens.last_mut() {
            if frame.kind == ParenKind::Feature
                && !frame.feature_after_colon
                && ident.starts_with("--")
            {
                frame.feature_custom_prop = true;
            }
        }

        if self.bytes.get(self.index) == Some(&b'(') {
            if ident.eq_ignore_ascii_case("url")
                && self.can_start_url_token()
                && self.try_handle_unquoted_url(start, end)
            {
                return;
            }
            let paren_kind = self.classify_function_paren(ident);
            self.flush_pending_semi();
            self.maybe_emit_separator(TokenKind::Ident, self.bytes[start]);
            self.push_escaped_slice(start, end);
            self.output.push('(');
            self.index += 1;
            self.parens.push(ParenFrame::new(paren_kind));
            self.mark_emitted_token(TokenKind::OpenParen, b'(');
            return;
        }

        self.flush_pending_semi();
        self.maybe_emit_separator(TokenKind::Ident, self.bytes[start]);
        self.push_escaped_slice(start, end);
        self.mark_emitted_token(TokenKind::Ident, self.output_last_byte());

        if let Some(frame) = self.parens.last_mut() {
            if frame.kind == ParenKind::Nth
                && !frame.nth_in_of_selector
                && ident.eq_ignore_ascii_case("of")
            {
                frame.nth_in_of_selector = true;
            }
        }
    }

    fn can_start_url_token(&self) -> bool {
        !self.is_selector_context() && !matches!(self.last_token, TokenKind::Dot | TokenKind::Hash)
    }

    fn try_handle_unquoted_url(&mut self, fn_start: usize, fn_end: usize) -> bool {
        let mut cursor = self.index + 1;
        while cursor < self.bytes.len() && self.bytes[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        if matches!(self.bytes.get(cursor), Some(b'"' | b'\'')) {
            return false;
        }

        let body_start = cursor;
        let mut last_non_ws = body_start;
        while cursor < self.bytes.len() {
            match self.bytes[cursor] {
                b'\\' => {
                    cursor = css_escape_end(self.bytes, cursor, self.bytes.len());
                    last_non_ws = cursor;
                }
                b')' => {
                    self.flush_pending_semi();
                    self.maybe_emit_separator(TokenKind::Url, self.bytes[fn_start]);
                    self.output.push_str(&self.source[fn_start..fn_end]);
                    self.output.push('(');
                    self.output.push_str(&self.source[body_start..last_non_ws]);
                    self.output.push(')');
                    self.index = cursor + 1;
                    self.mark_emitted_token(TokenKind::Url, b')');
                    return true;
                }
                b if b.is_ascii_whitespace() => {
                    cursor += 1;
                }
                _ => {
                    cursor = next_char_boundary(self.source, cursor);
                    last_non_ws = cursor;
                }
            }
        }

        // Unterminated unquoted url(): preserve through EOF without dropping bytes.
        self.flush_pending_semi();
        self.maybe_emit_separator(TokenKind::Url, self.bytes[fn_start]);
        self.output.push_str(&self.source[fn_start..fn_end]);
        self.output.push('(');
        self.output.push_str(&self.source[body_start..last_non_ws]);
        self.index = self.bytes.len();
        self.mark_emitted_token(TokenKind::Url, self.output_last_byte());
        true
    }

    fn classify_function_paren(&self, ident: &str) -> ParenKind {
        if self.is_selector_context() {
            if is_selector_fn(ident) {
                return ParenKind::Selector;
            }
            if is_nth_fn(ident) {
                return ParenKind::Nth;
            }
            return ParenKind::Normal;
        }
        if is_var_fn(ident) {
            return ParenKind::Var;
        }
        if is_math_fn(ident) {
            return ParenKind::Math;
        }
        if is_preserve_units_fn(ident) {
            return ParenKind::PreserveUnits;
        }
        if self.stmt == StmtKind::AtRule && ident.eq_ignore_ascii_case("selector") {
            return ParenKind::Selector;
        }
        if self.stmt == StmtKind::DeclValue && is_length_fn(ident) {
            return ParenKind::LengthFn;
        }
        ParenKind::Normal
    }

    fn handle_number(&mut self) {
        let start = self.index;
        let parts = scan_number_parts(self.bytes, start);
        self.index = parts.end;

        let is_adjacent_ident =
            !self.pending_ws && !self.saw_comment_sep && self.last_token == TokenKind::Ident;
        let can_normalize = self.stmt == StmtKind::DeclValue && !is_adjacent_ident;

        if can_normalize {
            self.emit_normalized_number(start, parts);
        } else {
            let kind = if parts.unit_start < parts.end {
                TokenKind::Dimension
            } else {
                TokenKind::Number
            };
            self.flush_pending_semi();
            self.maybe_emit_separator(kind, self.bytes[start]);
            self.output.push_str(&self.source[start..parts.end]);
            self.mark_emitted_token(kind, self.output_last_byte());
        }
    }

    fn emit_normalized_number(&mut self, start: usize, parts: NumberParts) {
        if parts.has_exp || (!self.options.shorten_numbers && !self.options.strip_zero_length_units)
        {
            let kind = if parts.unit_start < parts.end {
                TokenKind::Dimension
            } else {
                TokenKind::Number
            };
            self.flush_pending_semi();
            self.maybe_emit_separator(kind, self.bytes[start]);
            self.output.push_str(&self.source[start..parts.end]);
            self.mark_emitted_token(kind, self.output_last_byte());
            return;
        }

        let sign = &self.source[start..parts.int_start];
        let int_part = &self.source[parts.int_start..parts.int_end];
        let raw_frac = if parts.frac_start < parts.frac_end {
            &self.source[parts.frac_start..parts.frac_end]
        } else {
            ""
        };
        let frac = if self.options.shorten_numbers {
            raw_frac.trim_end_matches('0')
        } else {
            raw_frac
        };
        let unit = &self.source[parts.unit_start..parts.end];
        let int_is_zero = int_part.is_empty() || int_part.bytes().all(|b| b == b'0');
        let is_zero = int_is_zero && frac.is_empty();

        if is_zero && sign.is_empty() && self.can_strip_zero_length() && is_css_length_unit(unit) {
            self.flush_pending_semi();
            self.maybe_emit_separator(TokenKind::Number, b'0');
            self.output.push('0');
            self.mark_emitted_token(TokenKind::Number, b'0');
            return;
        }

        let drop_leading_zero = self.options.shorten_numbers && int_is_zero && !frac.is_empty();
        let first_byte = if !sign.is_empty() {
            sign.as_bytes()[0]
        } else if drop_leading_zero || int_part.is_empty() {
            b'.'
        } else {
            int_part.as_bytes()[0]
        };
        let kind = if unit.is_empty() {
            TokenKind::Number
        } else {
            TokenKind::Dimension
        };

        self.flush_pending_semi();
        self.maybe_emit_separator(kind, first_byte);
        self.output.push_str(sign);
        if drop_leading_zero {
            self.output.push('.');
            self.output.push_str(frac);
        } else if is_zero && self.options.shorten_numbers {
            self.output.push('0');
        } else {
            self.output.push_str(int_part);
            if !frac.is_empty() {
                self.output.push('.');
                self.output.push_str(frac);
            }
        }
        self.output.push_str(unit);
        self.mark_emitted_token(kind, self.output_last_byte());
    }

    fn handle_open_brace(&mut self) {
        self.index += 1;
        if self.stmt == StmtKind::CustomPropValue {
            self.custom_prop_brace_depth += 1;
            self.maybe_emit_separator(TokenKind::OpenBrace, b'{');
            self.output.push('{');
            self.mark_emitted_token(TokenKind::OpenBrace, b'{');
            return;
        }

        self.flush_pending_semi();
        self.maybe_emit_separator(TokenKind::OpenBrace, b'{');
        self.output.push('{');
        let next_block = self.next_block_frame();
        self.blocks.push(next_block);
        self.stmt = StmtKind::Start;
        self.at_rule_name = "";
        self.has_stmt_content = false;
        self.pending_semi = false;
        self.pending_ws = false;
        self.saw_comment_sep = false;
        self.last_token = TokenKind::OpenBrace;
        self.last_byte = b'{';
    }

    fn next_block_frame(&self) -> BlockFrame {
        let parent = self.current_block();
        if self.stmt == StmtKind::AtRule {
            let name = self.at_rule_name;
            if is_keyframes_at_rule(name) {
                return BlockFrame {
                    kind: BlockKind::Keyframes,
                    in_keyframes: true,
                };
            }
            if css_identifier_eq(name, "property") {
                return BlockFrame {
                    kind: BlockKind::PropertyRule,
                    in_keyframes: parent.in_keyframes,
                };
            }
            if is_declarations_only_at_rule(name) {
                return BlockFrame {
                    kind: BlockKind::DeclarationsOnly,
                    in_keyframes: parent.in_keyframes,
                };
            }
            if css_identifier_eq(name, "scope")
                || css_identifier_eq(name, "starting-style")
                || css_identifier_eq(name, "page")
            {
                return BlockFrame {
                    kind: BlockKind::StyleRule,
                    in_keyframes: parent.in_keyframes,
                };
            }
            if is_conditional_group_at_rule(name) {
                let kind = if parent.kind == BlockKind::StyleRule {
                    BlockKind::StyleRule
                } else {
                    BlockKind::RuleList
                };
                return BlockFrame {
                    kind,
                    in_keyframes: parent.in_keyframes,
                };
            }
            return BlockFrame {
                kind: BlockKind::StyleRule,
                in_keyframes: parent.in_keyframes,
            };
        }

        if parent.kind == BlockKind::Keyframes {
            BlockFrame {
                kind: BlockKind::DeclarationsOnly,
                in_keyframes: true,
            }
        } else {
            BlockFrame {
                kind: BlockKind::StyleRule,
                in_keyframes: parent.in_keyframes,
            }
        }
    }

    fn handle_close_brace(&mut self) {
        self.index += 1;
        if self.stmt == StmtKind::CustomPropValue && self.custom_prop_brace_depth > 0 {
            self.custom_prop_brace_depth -= 1;
            self.maybe_emit_separator(TokenKind::CloseBrace, b'}');
            self.output.push('}');
            self.mark_emitted_token(TokenKind::CloseBrace, b'}');
            return;
        }

        if self.stmt == StmtKind::CustomPropValue
            && !self.custom_prop_has_token
            && self.custom_prop_saw_ws
        {
            self.output.push(' ');
        }

        // Drop any trailing semicolon immediately before `}`.
        self.pending_semi = false;
        self.output.push('}');
        self.blocks.pop();
        self.parens.clear();
        self.bracket_depth = 0;
        self.custom_prop_brace_depth = 0;
        self.stmt = StmtKind::Start;
        self.at_rule_name = "";
        self.has_stmt_content = false;
        self.pending_ws = false;
        self.saw_comment_sep = false;
        self.last_token = TokenKind::CloseBrace;
        self.last_byte = b'}';
    }

    fn handle_semicolon(&mut self) {
        self.index += 1;
        if !self.parens.is_empty() || self.bracket_depth > 0 || self.custom_prop_brace_depth > 0 {
            self.maybe_emit_separator(TokenKind::Semicolon, b';');
            self.output.push(';');
            self.mark_emitted_token(TokenKind::Semicolon, b';');
            return;
        }

        if self.stmt == StmtKind::CustomPropValue
            && !self.custom_prop_has_token
            && self.custom_prop_saw_ws
        {
            self.output.push(' ');
        }

        if self.stmt != StmtKind::Start || self.has_stmt_content {
            self.pending_semi = true;
        }
        self.stmt = StmtKind::Start;
        self.at_rule_name = "";
        self.has_stmt_content = false;
        self.pending_ws = false;
        self.saw_comment_sep = false;
        self.last_token = TokenKind::Semicolon;
        self.last_byte = b';';
    }

    fn handle_open_paren(&mut self, default_kind: ParenKind) {
        self.index += 1;
        let kind = if default_kind != ParenKind::Normal {
            default_kind
        } else if let Some(top) = self.top_paren() {
            match top {
                ParenKind::Math => ParenKind::Math,
                ParenKind::Selector => ParenKind::Selector,
                ParenKind::Feature => ParenKind::Feature,
                _ => ParenKind::Normal,
            }
        } else if self.stmt == StmtKind::AtRule {
            if css_identifier_eq(self.at_rule_name, "scope") {
                ParenKind::Selector
            } else {
                ParenKind::Feature
            }
        } else {
            ParenKind::Normal
        };

        self.flush_pending_semi();
        self.maybe_emit_separator(TokenKind::OpenParen, b'(');
        self.output.push('(');
        self.parens.push(ParenFrame::new(kind));
        self.mark_emitted_token(TokenKind::OpenParen, b'(');
    }

    fn handle_close_paren(&mut self) {
        self.index += 1;
        if let Some(frame) = self.parens.pop() {
            let needs_ws_fallback = (frame.kind == ParenKind::Var
                && frame.var_after_comma
                && !frame.var_fallback_has_token
                && frame.var_fallback_saw_ws)
                || (frame.kind == ParenKind::Feature
                    && frame.feature_custom_prop
                    && frame.feature_after_colon
                    && !frame.feature_has_token
                    && frame.feature_saw_ws);
            if needs_ws_fallback {
                self.output.push(' ');
            }
        }
        self.output.push(')');
        self.mark_emitted_token(TokenKind::CloseParen, b')');
    }

    fn handle_open_bracket(&mut self) {
        self.index += 1;
        self.flush_pending_semi();
        self.maybe_emit_separator(TokenKind::OpenBrack, b'[');
        self.output.push('[');
        self.bracket_depth += 1;
        self.mark_emitted_token(TokenKind::OpenBrack, b'[');
    }

    fn handle_close_bracket(&mut self) {
        self.index += 1;
        self.bracket_depth = self.bracket_depth.saturating_sub(1);
        self.output.push(']');
        self.mark_emitted_token(TokenKind::CloseBrack, b']');
    }

    fn handle_colon(&mut self) {
        self.index += 1;
        self.flush_pending_semi();
        if self.stmt == StmtKind::DeclName {
            self.output.push(':');
            self.stmt = if self.is_custom_prop {
                self.custom_prop_has_token = false;
                self.custom_prop_saw_ws = false;
                StmtKind::CustomPropValue
            } else {
                StmtKind::DeclValue
            };
            self.pending_ws = false;
            self.saw_comment_sep = false;
            self.last_token = TokenKind::Colon;
            self.last_byte = b':';
            return;
        }

        if let Some(frame) = self.parens.last_mut() {
            if frame.kind == ParenKind::Feature && frame.feature_custom_prop {
                frame.feature_after_colon = true;
            }
        }

        self.maybe_emit_separator(TokenKind::Colon, b':');
        self.output.push(':');
        self.mark_emitted_token(TokenKind::Colon, b':');
    }

    fn handle_comma(&mut self) {
        self.index += 1;
        self.flush_pending_semi();
        self.maybe_emit_separator(TokenKind::Comma, b',');
        self.output.push(',');
        self.mark_emitted_token(TokenKind::Comma, b',');
        if let Some(frame) = self.parens.last_mut() {
            if frame.kind == ParenKind::Var && !frame.var_after_comma {
                frame.var_after_comma = true;
                frame.var_fallback_has_token = false;
                frame.var_fallback_saw_ws = false;
            }
        }
    }

    fn handle_punct(&mut self, byte: u8) {
        let next_idx = next_char_boundary(self.source, self.index);
        let slice = &self.source[self.index..next_idx];
        self.index = next_idx;

        let kind = match byte {
            b'>' | b'~' | b'+' if self.is_selector_context() && self.bracket_depth == 0 => {
                TokenKind::Combinator
            }
            b'+' | b'-' => TokenKind::PlusMinus,
            b'/' => TokenKind::Slash,
            b'*' => TokenKind::Star,
            b'.' => TokenKind::Dot,
            b'!' => TokenKind::Bang,
            b'<' | b'>' | b'=' => TokenKind::CmpOp,
            b'&' => TokenKind::Amp,
            _ => TokenKind::Other,
        };

        self.flush_pending_semi();
        self.maybe_emit_separator(kind, byte);
        self.output.push_str(slice);
        self.mark_emitted_token(kind, byte);
    }

    fn push_escaped_slice(&mut self, start: usize, end: usize) {
        let slice = &self.source[start..end];
        if !slice.contains('\\') {
            self.output.push_str(slice);
            return;
        }
        let mut cursor = start;
        while cursor < end {
            if self.bytes[cursor] != b'\\' {
                let next = next_char_boundary(self.source, cursor).min(end);
                self.output.push_str(&self.source[cursor..next]);
                cursor = next;
                continue;
            }
            let esc_end = css_escape_end(self.bytes, cursor, end);
            let esc = &self.source[cursor..esc_end];
            if esc_end > cursor + 2 && self.bytes[esc_end - 1].is_ascii_whitespace() {
                let trimmed = esc.trim_end_matches(|ch: char| ch.is_ascii_whitespace());
                self.output.push_str(trimmed);
                self.output.push(' ');
            } else {
                self.output.push_str(esc);
            }
            cursor = esc_end;
        }
    }

    fn flush_pending_semi(&mut self) {
        if self.pending_semi {
            self.output.push(';');
            self.pending_semi = false;
        }
    }

    fn mark_emitted_token(&mut self, kind: TokenKind, last_byte: u8) {
        self.last_token = kind;
        self.last_byte = last_byte;
        self.pending_ws = false;
        self.saw_comment_sep = false;
        self.has_stmt_content = true;

        if self.stmt == StmtKind::CustomPropValue {
            self.custom_prop_has_token = true;
        }
        if let Some(frame) = self.parens.last_mut() {
            if frame.kind == ParenKind::Var && frame.var_after_comma && kind != TokenKind::Comma {
                frame.var_fallback_has_token = true;
            } else if frame.kind == ParenKind::Feature
                && frame.feature_custom_prop
                && frame.feature_after_colon
                && kind != TokenKind::Colon
            {
                frame.feature_has_token = true;
            }
        }
    }

    fn output_last_byte(&self) -> u8 {
        self.output.as_bytes().last().copied().unwrap_or(0)
    }

    fn prev_can_descend(&self) -> bool {
        !matches!(
            self.last_token,
            TokenKind::None
                | TokenKind::OpenBrace
                | TokenKind::CloseBrace
                | TokenKind::Semicolon
                | TokenKind::Comma
                | TokenKind::OpenParen
                | TokenKind::Combinator
        )
    }

    fn maybe_emit_separator(&mut self, next: TokenKind, next_byte: u8) {
        if self.pending_ws {
            if self.should_emit_ws(next, next_byte) {
                self.output.push(' ');
            }
            self.pending_ws = false;
            self.saw_comment_sep = false;
            return;
        }

        if self.saw_comment_sep {
            self.saw_comment_sep = false;
            if tokens_would_merge(self.last_token, self.last_byte, next, next_byte) {
                if self.stmt == StmtKind::CustomPropValue || self.is_selector_context() {
                    self.output.push_str("/**/");
                } else {
                    self.output.push(' ');
                }
            }
        }
    }

    fn should_emit_ws(&self, next: TokenKind, next_byte: u8) -> bool {
        let prev = self.last_token;
        if matches!(
            prev,
            TokenKind::None | TokenKind::OpenBrace | TokenKind::CloseBrace | TokenKind::Semicolon
        ) {
            return false;
        }
        if matches!(
            next,
            TokenKind::OpenBrace | TokenKind::CloseBrace | TokenKind::Semicolon
        ) {
            return false;
        }

        if self.is_selector_context() {
            return self.should_emit_ws_selector(prev, next);
        }

        if matches!(prev, TokenKind::OpenParen | TokenKind::Comma)
            || matches!(next, TokenKind::CloseParen | TokenKind::Comma)
        {
            return false;
        }

        if self.stmt == StmtKind::AtRule && self.top_paren() != Some(ParenKind::Math) {
            return self.should_emit_ws_at_rule(prev, next, next_byte);
        }

        self.should_emit_ws_value(prev, next, next_byte)
    }

    fn should_emit_ws_selector(&self, prev: TokenKind, next: TokenKind) -> bool {
        if self.bracket_depth > 0 {
            if matches!(prev, TokenKind::OpenBrack | TokenKind::CmpOp)
                || matches!(next, TokenKind::CloseBrack | TokenKind::CmpOp)
            {
                return false;
            }
            if matches!(
                next,
                TokenKind::Other | TokenKind::Star | TokenKind::Combinator
            ) && self.bytes.get(self.index) == Some(&b'=')
            {
                return false;
            }
            return true;
        }

        if matches!(
            prev,
            TokenKind::Comma | TokenKind::OpenParen | TokenKind::Combinator
        ) || matches!(
            next,
            TokenKind::Comma | TokenKind::CloseParen | TokenKind::Combinator
        ) {
            return false;
        }

        // Preserve descendant combinator whitespace everywhere else in a selector!
        true
    }

    fn should_emit_ws_at_rule(&self, prev: TokenKind, next: TokenKind, next_byte: u8) -> bool {
        if prev == TokenKind::Colon || next == TokenKind::Colon {
            return false;
        }
        if prev == TokenKind::AtKeyword && next == TokenKind::OpenParen {
            return false;
        }
        if self.top_paren() == Some(ParenKind::Feature) {
            if prev == TokenKind::CmpOp || next == TokenKind::CmpOp {
                return false;
            }
            if (prev == TokenKind::Slash || next == TokenKind::Slash)
                && !(prev == TokenKind::Slash && matches!(next_byte, b'*' | b'/'))
            {
                return false;
            }
        }
        true
    }

    fn should_emit_ws_value(&self, prev: TokenKind, next: TokenKind, next_byte: u8) -> bool {
        if (prev == TokenKind::Colon
            && (self.stmt == StmtKind::DeclValue || !self.custom_prop_has_token))
            || next == TokenKind::Bang
        {
            return false;
        }
        if prev == TokenKind::Bang && next == TokenKind::Ident {
            return false;
        }
        if self.stmt == StmtKind::DeclValue
            && (prev == TokenKind::Slash || next == TokenKind::Slash)
            && !(prev == TokenKind::Slash && matches!(next_byte, b'*' | b'/'))
        {
            return false;
        }
        if self.top_paren() == Some(ParenKind::Math) {
            if (prev == TokenKind::Star || next == TokenKind::Star)
                && !(prev == TokenKind::Slash && next == TokenKind::Star)
            {
                return false;
            }
            if (prev == TokenKind::Slash || next == TokenKind::Slash)
                && !(prev == TokenKind::Slash && matches!(next_byte, b'*' | b'/'))
            {
                return false;
            }
        }
        true
    }
}

#[cfg(test)]
mod tests;
