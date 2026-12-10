// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Build-time CSS `@scope` donut scoping for Light DOM components.
//!
//! Wraps a Light DOM component's paired stylesheet in:
//! - `@scope (<tag>) { ... }` for leaf components, or
//! - `@scope (<tag>) to (<child1>, <child2>, ...) { ... }` for components with
//!   exact statically known child component tags.
//!
//! Top-level at-rules that CSS requires outside `@scope` (`@charset`,
//! `@import`, `@keyframes`, `@-webkit-keyframes`, `@property`, `@font-face`)
//! are hoisted before the `@scope` block in their original order. Strictly
//! iterative (zero recursion, zero regex).

use crate::scan::{
    block_comment_end, css_escape_end, css_identifier_eq, find_css_line_comment_end, ident_end,
    is_css_line_comment_start, next_char_boundary, quoted_end,
};

/// Wrap Light DOM component CSS in `@scope (<tag>) [to (<child_tags>)] { ... }`.
///
/// `tag` and every entry in `child_tags` are escaped as CSS identifiers if
/// needed. Returns an empty string when `css` contains no scoped or hoisted
/// rules.
#[must_use]
pub fn scope_light_css(tag: &str, child_tags: &[&str], css: &str) -> String {
    if css.trim().is_empty() {
        return String::new();
    }

    let mut hoisted = String::new();
    let mut scoped = String::with_capacity(css.len());
    partition_top_level_items(css, &mut hoisted, &mut scoped);

    let scoped_trimmed = scoped.trim();
    if scoped_trimmed.is_empty() {
        return hoisted;
    }

    let extra = 24 + tag.len() + child_tags.iter().map(|c| c.len() + 2).sum::<usize>();
    let mut out = String::with_capacity(hoisted.len() + scoped_trimmed.len() + extra);
    out.push_str(&hoisted);
    if !hoisted.is_empty() && !hoisted.ends_with('\n') {
        out.push('\n');
    }
    out.push_str("@scope (");
    push_css_ident(&mut out, tag);
    out.push(')');
    if !child_tags.is_empty() {
        out.push_str(" to (");
        for (idx, child) in child_tags.iter().enumerate() {
            if idx > 0 {
                out.push_str(", ");
            }
            push_css_ident(&mut out, child);
        }
        out.push(')');
    }
    out.push_str(" {\n");
    out.push_str(scoped_trimmed);
    out.push_str("\n}\n");
    out
}

fn partition_top_level_items(source: &str, hoisted: &mut String, scoped: &mut String) {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        let item_start = i;
        let first_sig = skip_trivia(source, i);
        if first_sig >= len {
            if !scoped.is_empty() {
                scoped.push_str(&source[item_start..]);
            }
            break;
        }

        let item_end = scan_top_level_item_end(source, first_sig);
        let raw_item = &source[item_start..item_end];
        if should_hoist_at_rule(source, first_sig) {
            hoisted.push_str(raw_item);
        } else {
            scoped.push_str(raw_item);
        }
        i = item_end;
    }
}

fn skip_trivia(source: &str, mut i: usize) -> usize {
    let bytes = source.as_bytes();
    let len = bytes.len();
    while i < len {
        match bytes[i] {
            b' ' | b'\t' | b'\r' | b'\n' | 0x0C => i += 1,
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i = block_comment_end(source, i);
            }
            b'/' if is_css_line_comment_start(source, i) => {
                i = find_css_line_comment_end(source, i + 2);
            }
            _ => break,
        }
    }
    i
}

fn should_hoist_at_rule(source: &str, at_pos: usize) -> bool {
    let bytes = source.as_bytes();
    if bytes.get(at_pos) != Some(&b'@') {
        return false;
    }
    let name_start = at_pos + 1;
    let name_end = ident_end(bytes, name_start, bytes.len());
    let name = &source[name_start..name_end];
    css_identifier_eq(name, "charset")
        || css_identifier_eq(name, "import")
        || css_identifier_eq(name, "keyframes")
        || css_identifier_eq(name, "-webkit-keyframes")
        || css_identifier_eq(name, "property")
        || css_identifier_eq(name, "font-face")
}

fn scan_top_level_item_end(source: &str, mut i: usize) -> usize {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut brace_depth = 0_usize;
    let mut paren_depth = 0_usize;
    let mut bracket_depth = 0_usize;

    while i < len {
        match bytes[i] {
            b'"' | b'\'' => i = quoted_end(source, i),
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i = block_comment_end(source, i);
            }
            b'/' if is_css_line_comment_start(source, i) => {
                i = find_css_line_comment_end(source, i + 2);
            }
            b'\\' => i = css_escape_end(bytes, i, len),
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
            b'{' => {
                brace_depth += 1;
                i += 1;
            }
            b'}' => {
                if brace_depth > 0 {
                    brace_depth -= 1;
                    i += 1;
                    if brace_depth == 0 {
                        return i;
                    }
                } else {
                    i += 1;
                }
            }
            b';' if brace_depth == 0 && paren_depth == 0 && bracket_depth == 0 => {
                return i + 1;
            }
            _ => i = next_char_boundary(source, i),
        }
    }
    len
}

fn push_css_ident(output: &mut String, value: &str) {
    for (index, ch) in value.chars().enumerate() {
        if ch.is_ascii_alphabetic() || ch == '-' || ch == '_' || (index > 0 && ch.is_ascii_digit())
        {
            output.push(ch);
        } else {
            const HEX: &[u8; 16] = b"0123456789abcdef";
            let mut v = ch as u32;
            let mut buf = [0u8; 8];
            let mut pos = buf.len();
            loop {
                pos -= 1;
                buf[pos] = HEX[(v & 0x0f) as usize];
                v >>= 4;
                if v == 0 {
                    break;
                }
            }
            output.push('\\');
            for byte in &buf[pos..] {
                output.push(char::from(*byte));
            }
            output.push(' ');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{minify_css, CssMinifyOptions};

    #[test]
    fn wraps_leaf_component_without_to_clause() {
        let wrapped = scope_light_css("my-badge", &[], ".label { color: crimson; }");
        assert_eq!(
            wrapped,
            "@scope (my-badge) {\n.label { color: crimson; }\n}\n"
        );
        let minified = minify_css(&wrapped, CssMinifyOptions::default());
        assert_eq!(minified, "@scope(my-badge){.label{color:crimson}}");
    }

    #[test]
    fn wraps_parent_component_with_donut_to_clause_and_survives_pass2_minification() {
        let css = ".card { padding: 12px 12px; } @media (min-width: 600px) { .card { gap: 8px; } }";
        let wrapped = scope_light_css("my-card", &["my-badge", "my-button"], css);
        assert!(wrapped.starts_with("@scope (my-card) to (my-badge, my-button) {\n"));
        let minified = minify_css(&wrapped, CssMinifyOptions::default());
        assert_eq!(
            minified,
            "@scope(my-card) to (my-badge,my-button){.card{padding:12px}@media(min-width:600px){.card{gap:8px}}}"
        );
    }

    #[test]
    fn hoists_keyframes_property_font_face_and_import_outside_scope() {
        let css = "@import url('base.css');\n@keyframes spin { from { opacity: 0; } to { opacity: 1; } }\n@property --accent { syntax: '<color>'; inherits: true; initial-value: red; }\n.box { animation: spin 1s; color: var(--accent); }\n";
        let wrapped = scope_light_css("my-box", &["my-child"], css);
        let scope_pos = wrapped
            .find("@scope (my-box) to (my-child)")
            .unwrap_or(usize::MAX);
        assert!(wrapped.find("@import").unwrap_or(usize::MAX) < scope_pos);
        assert!(wrapped.find("@keyframes spin").unwrap_or(usize::MAX) < scope_pos);
        assert!(wrapped.find("@property --accent").unwrap_or(usize::MAX) < scope_pos);
        assert!(wrapped[scope_pos..].contains(".box { animation: spin 1s; color: var(--accent); }"));

        let minified = minify_css(&wrapped, CssMinifyOptions::default());
        assert!(minified.contains("@keyframes spin{"));
        assert!(minified.contains("@scope(my-box) to (my-child){.box{"));
    }

    #[test]
    fn empty_or_whitespace_css_returns_empty() {
        assert_eq!(scope_light_css("my-empty", &["child-a"], "   \n  "), "");
    }
}
