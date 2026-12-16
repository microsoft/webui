// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Canonical component stylesheet filename contract shared across discovery,
//! parsing, and virtual/WASM builds.
//!
//! A component `<tag>` may pair with at most one stylesheet:
//! - `<tag>.css` (inherits the build's default CSS delivery strategy)
//! - `<tag>.link.css` (overrides delivery to [`CssStrategy::Link`])
//! - `<tag>.style.css` (overrides delivery to [`CssStrategy::Style`])
//! - `<tag>.module.css` (overrides delivery to [`CssStrategy::Module`])

use std::path::Path;

use crate::CssStrategy;

/// Ordered candidate stylesheet suffixes for a component stem.
///
/// Checking all four candidates guarantees conflicting stylesheet variants
/// (for example `my-card.css` alongside `my-card.link.css`) fail deterministically.
pub const COMPONENT_STYLE_SUFFIXES: [(&str, Option<CssStrategy>); 4] = [
    (".css", None),
    (".link.css", Some(CssStrategy::Link)),
    (".style.css", Some(CssStrategy::Style)),
    (".module.css", Some(CssStrategy::Module)),
];

/// Parse a component stylesheet filename into `(component_stem, css_strategy_override)`.
///
/// Returns `None` for non-`.css` filenames or filenames with an empty stem
/// (such as `.css` or `.link.css`). Suffix matching is case-sensitive.
#[must_use]
pub fn parse_component_style_filename(name: &str) -> Option<(&str, Option<CssStrategy>)> {
    let base = name.strip_suffix(".css")?;
    let (stem, strategy) = if let Some(stem) = base.strip_suffix(".link") {
        (stem, Some(CssStrategy::Link))
    } else if let Some(stem) = base.strip_suffix(".style") {
        (stem, Some(CssStrategy::Style))
    } else if let Some(stem) = base.strip_suffix(".module") {
        (stem, Some(CssStrategy::Module))
    } else {
        (base, None)
    };
    (!stem.is_empty()).then_some((stem, strategy))
}

/// Infer a per-component CSS strategy override from a stylesheet path.
///
/// Returns `Some(strategy)` for `*.link.css`, `*.style.css`, and `*.module.css`,
/// and `None` for plain `*.css` or any other filename.
#[must_use]
pub fn css_strategy_from_style_path(path: &Path) -> Option<CssStrategy> {
    let name = path.file_name()?.to_str()?;
    parse_component_style_filename(name).and_then(|(_, strategy)| strategy)
}

/// Infer a per-component CSS strategy override for an explicit `(html_path, css_path)` pair.
///
/// When `css_path`'s raw `.css`-stripped stem exactly matches `html_path`'s
/// stem (for example `my-card.style.html` paired with `my-card.style.css`),
/// returns `None` so exact template stems take precedence over delivery
/// suffixes. Otherwise returns `Some(strategy)` only when `css_path`'s parsed
/// component stem matches `html_path`'s stem; unrelated stylesheet filenames
/// (such as `shared.style.css` paired with `my-card.html`) return `None`.
#[must_use]
pub fn css_strategy_for_template_paths(html_path: &Path, css_path: &Path) -> Option<CssStrategy> {
    let html_stem = html_path.file_stem()?.to_str()?;
    let css_name = css_path.file_name()?.to_str()?;
    let raw_css_stem = css_name.strip_suffix(".css")?;
    if html_stem == raw_css_stem {
        return None;
    }
    let (stem, strategy) = parse_component_style_filename(css_name)?;
    (stem == html_stem).then_some(strategy).flatten()
}

/// Format the canonical error message when a component has multiple stylesheet files.
#[cold]
#[inline(never)]
#[must_use]
pub fn conflicting_component_stylesheets_message(stem: &str, first: &str, second: &str) -> String {
    format!(
        "Component '{stem}' has multiple stylesheet files: '{first}' and '{second}'. help: Keep only one of '{stem}.css', '{stem}.link.css', '{stem}.style.css', or '{stem}.module.css'."
    )
}

/// Format the canonical error message when a stylesheet matches both an exact
/// template stem (`<stem>.style.html`) and a strategy override for `<stem>.html`.
#[cold]
#[inline(never)]
#[must_use]
pub fn ambiguous_component_stylesheet_message(
    css: &str,
    exact_stem: &str,
    override_stem: &str,
) -> String {
    format!(
        "Stylesheet '{css}' is ambiguous: it matches both '{exact_stem}.html' (exact stem) and '{override_stem}.html' (CSS strategy override). help: Rename one template or stylesheet to remove the conflict."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_plain_and_override_stylesheet_filenames() {
        assert_eq!(
            parse_component_style_filename("my-card.css"),
            Some(("my-card", None))
        );
        assert_eq!(
            parse_component_style_filename("my-card.link.css"),
            Some(("my-card", Some(CssStrategy::Link)))
        );
        assert_eq!(
            parse_component_style_filename("my-card.style.css"),
            Some(("my-card", Some(CssStrategy::Style)))
        );
        assert_eq!(
            parse_component_style_filename("my-card.module.css"),
            Some(("my-card", Some(CssStrategy::Module)))
        );
        assert_eq!(
            parse_component_style_filename("my-card.style.link.css"),
            Some(("my-card.style", Some(CssStrategy::Link)))
        );
        assert_eq!(
            parse_component_style_filename("my-card.Style.css"),
            Some(("my-card.Style", None))
        );
        assert_eq!(parse_component_style_filename(".css"), None);
        assert_eq!(parse_component_style_filename(".link.css"), None);
        assert_eq!(parse_component_style_filename("my-card.scss"), None);
    }

    #[test]
    fn exact_template_stem_takes_precedence_over_delivery_suffix() {
        assert_eq!(
            css_strategy_for_template_paths(
                Path::new("components/my-card.style.html"),
                Path::new("components/my-card.style.css"),
            ),
            None
        );
        assert_eq!(
            css_strategy_for_template_paths(
                Path::new("components/my-card.style.html"),
                Path::new("components/my-card.style.link.css"),
            ),
            Some(CssStrategy::Link)
        );
        assert_eq!(
            css_strategy_for_template_paths(
                Path::new("components/my-card.html"),
                Path::new("components/my-card.style.css"),
            ),
            Some(CssStrategy::Style)
        );
        assert_eq!(
            css_strategy_for_template_paths(
                Path::new("components/my-card.html"),
                Path::new("components/shared.style.css"),
            ),
            None
        );
    }
}
