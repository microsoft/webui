// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Shared comment classification and stripping helpers.

use crate::LegalComments;
use std::borrow::Cow;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CssSignalComment {
    pub path: String,
    pub raw: bool,
}

pub(crate) fn should_preserve_css_comment(comment: &str, legal_comments: LegalComments) -> bool {
    legal_comments == LegalComments::Inline && is_legal_css_comment(comment)
}

pub(crate) fn is_legal_css_comment(comment: &str) -> bool {
    webui_css::scan::is_legal_css_comment(comment)
}

pub(crate) fn is_css_line_comment_start(input: &str, index: usize) -> bool {
    webui_css::scan::is_css_line_comment_start(input, index)
}

pub(crate) fn find_css_line_comment_end(input: &str, start: usize) -> usize {
    webui_css::scan::find_css_line_comment_end(input, start)
}

pub(crate) fn classify_webui_css_comment(comment: &str) -> Option<webui_css::CommentRetention> {
    parse_css_signal_comment(comment).map(|_| webui_css::CommentRetention::KeepAsToken)
}

pub(crate) fn css_minify_options(legal_comments: LegalComments) -> webui_css::CssMinifyOptions {
    webui_css::CssMinifyOptions {
        preserve_legal_comments: legal_comments == LegalComments::Inline,
        allow_line_comments: true,
        classify_comment: Some(classify_webui_css_comment),
        ..webui_css::CssMinifyOptions::default()
    }
}

pub(crate) fn parse_css_signal_comment(comment: &str) -> Option<CssSignalComment> {
    let inner = comment.strip_prefix("/*")?.strip_suffix("*/")?.trim();
    parse_single_handlebars_binding(inner).map(|(path, raw)| CssSignalComment { path, raw })
}

fn parse_single_handlebars_binding(value: &str) -> Option<(String, bool)> {
    if let Some(inner) = value
        .strip_prefix("{{{")
        .and_then(|inner| inner.strip_suffix("}}}"))
    {
        let path = inner.trim();
        return is_plain_handlebars_path(path).then(|| (path.to_string(), true));
    }

    let inner = value
        .strip_prefix("{{")
        .and_then(|inner| inner.strip_suffix("}}"))?;
    let path = inner.trim();
    is_plain_handlebars_path(path).then(|| (path.to_string(), false))
}

fn is_plain_handlebars_path(path: &str) -> bool {
    !path.is_empty() && !path.contains("{{") && !path.contains("}}")
}

pub(crate) fn strip_ranges<'a>(source: &'a str, ranges: &mut [(usize, usize)]) -> Cow<'a, str> {
    if ranges.is_empty() {
        return Cow::Borrowed(source);
    }

    ranges.sort_unstable_by_key(|(start, _)| *start);
    let mut stripped = String::with_capacity(source.len());
    let mut last_end = 0usize;

    for &(start, end) in ranges.iter() {
        if start < last_end {
            if end > last_end {
                last_end = end;
            }
            continue;
        }
        stripped.push_str(&source[last_end..start]);
        last_end = end;
    }

    stripped.push_str(&source[last_end..]);
    Cow::Owned(stripped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_ranges_handles_unsorted_overlaps() {
        let mut ranges = [(7, 9), (2, 5), (4, 8)];
        let stripped = strip_ranges("0123456789", &mut ranges);

        assert_eq!(stripped.as_ref(), "019");
    }

    #[test]
    fn parse_css_signal_comment_accepts_exact_double_and_triple_braces() {
        assert_eq!(
            parse_css_signal_comment("/*{{tokens}}*/"),
            Some(CssSignalComment {
                path: "tokens".to_string(),
                raw: false,
            })
        );
        assert_eq!(
            parse_css_signal_comment("/* {{{ tokens.light }}} */"),
            Some(CssSignalComment {
                path: "tokens.light".to_string(),
                raw: true,
            })
        );
    }

    #[test]
    fn parse_css_signal_comment_rejects_non_exact_comment_body() {
        assert_eq!(parse_css_signal_comment("/* prose {{tokens}} */"), None);
        assert_eq!(parse_css_signal_comment("/*{{a}}{{b}}*/"), None);
        assert_eq!(parse_css_signal_comment("//! {{tokens}}"), None);
    }
}
