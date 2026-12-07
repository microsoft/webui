// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! CSS property metadata for cascade-safe optimization: shorthand/longhand
//! overlap bitmasks, color-accepting property classification, and progressive
//! enhancement fallback detection.

/// Bitmask groups for properties that interact in the CSS cascade
/// (shorthands and their constituent longhands). Two declarations whose group
/// masks share a bit, whose canonical base property names match, or where
/// either is `all`, must preserve their relative authored order.
pub(super) const GROUP_ALL: u64 = u64::MAX;
pub(super) const GROUP_MARGIN: u64 = 1 << 0;
pub(super) const GROUP_PADDING: u64 = 1 << 1;
pub(super) const GROUP_INSET: u64 = 1 << 2;
pub(super) const GROUP_BORDER: u64 = 1 << 3;
pub(super) const GROUP_BORDER_RADIUS: u64 = 1 << 4;
const GROUP_BACKGROUND: u64 = 1 << 5;
const GROUP_FONT: u64 = 1 << 6;
const GROUP_FLEX: u64 = 1 << 7;
pub(super) const GROUP_GRID: u64 = 1 << 8;
pub(super) const GROUP_GAP: u64 = 1 << 9;
pub(super) const GROUP_PLACE: u64 = 1 << 10;
pub(super) const GROUP_OVERFLOW: u64 = 1 << 11;
const GROUP_TRANSITION: u64 = 1 << 12;
const GROUP_ANIMATION: u64 = 1 << 13;
const GROUP_OUTLINE: u64 = 1 << 14;
const GROUP_LIST_STYLE: u64 = 1 << 15;
const GROUP_TEXT_DECORATION: u64 = 1 << 16;
const GROUP_TEXT_EMPHASIS: u64 = 1 << 17;
const GROUP_COLUMNS: u64 = 1 << 18;
const GROUP_COLUMN_RULE: u64 = 1 << 19;
const GROUP_MASK: u64 = 1 << 20;
const GROUP_OFFSET: u64 = 1 << 21;
pub(super) const GROUP_SCROLL_MARGIN: u64 = 1 << 22;
pub(super) const GROUP_SCROLL_PADDING: u64 = 1 << 23;
pub(super) const GROUP_CONTAINER: u64 = 1 << 24;
const GROUP_WHITE_SPACE: u64 = 1 << 25;
const GROUP_TEXT_BOX: u64 = 1 << 26;
const GROUP_OVERSCROLL: u64 = 1 << 27;
const GROUP_CONTAIN_INTRINSIC: u64 = 1 << 28;
pub(super) const GROUP_BORDER_IMAGE: u64 = 1 << 29;
const GROUP_POSITION: u64 = 1 << 30;
const GROUP_TRANSFORM: u64 = 1 << 31;
const GROUP_DISPLAY: u64 = 1 << 32;
const GROUP_WIDTH: u64 = 1 << 33;
const GROUP_HEIGHT: u64 = 1 << 34;
const GROUP_MIN_WIDTH: u64 = 1 << 35;
const GROUP_MIN_HEIGHT: u64 = 1 << 36;
const GROUP_MAX_WIDTH: u64 = 1 << 37;
const GROUP_MAX_HEIGHT: u64 = 1 << 38;
const GROUP_VIEW_TIMELINE: u64 = 1 << 39;
const GROUP_SCROLL_TIMELINE: u64 = 1 << 40;
const GROUP_MARKER: u64 = 1 << 41;
const GROUP_CARET: u64 = 1 << 42;
const GROUP_BREAK: u64 = 1 << 43;
const GROUP_LINE_CLAMP: u64 = 1 << 44;
const GROUP_CORNER_SHAPE: u64 = 1 << 45;
const GROUP_SCROLL_START: u64 = 1 << 46;
const GROUP_TEXT_SPACING: u64 = 1 << 47;
const GROUP_TEXT_ALIGN: u64 = 1 << 48;
const GROUP_SPEECH: u64 = 1 << 49;
const GROUP_BASELINE: u64 = 1 << 50;
const GROUP_BOX_SHADOW: u64 = 1 << 51;
const GROUP_PRINT_COLOR_ADJUST: u64 = 1 << 52;
const GROUP_INTEREST_DELAY: u64 = 1 << 53;

/// Strip a known CSS vendor prefix (`-webkit-`, `-moz-`, `-ms-`, `-o-`) so
/// vendor-prefixed properties stay ordered relative to their standard names.
pub(super) fn strip_vendor_prefix(prop: &str) -> &str {
    for prefix in ["-webkit-", "-moz-", "-ms-", "-o-"] {
        if let Some(rest) = prop.strip_prefix(prefix) {
            return rest;
        }
    }
    prop
}

/// Bloom-filter key for properties with `property_overlap_mask(prop) == 0`.
///
/// Custom properties (`--*`) have no shorthands and hash their full name.
/// Unmodeled standard properties hash their first hyphen-delimited stem so any
/// future or unmodeled shorthand/longhand pair (`foo` vs `foo-bar`) maps to
/// the same bloom bit and falls through to exact `properties_overlap`.
pub(super) fn unmasked_bloom_key(prop: &str, is_custom: bool) -> &str {
    if is_custom {
        return prop;
    }
    let base = strip_vendor_prefix(prop);
    match base.find('-') {
        Some(idx) => &base[..idx],
        None => base,
    }
}

/// Cascade-overlap bitmask for a standard (non-custom) lowercase CSS property.
pub(super) fn property_overlap_mask(prop: &str) -> u64 {
    if prop.starts_with("--") {
        return 0;
    }
    let base = strip_vendor_prefix(prop);
    if base == "all" {
        return GROUP_ALL;
    }
    if base == "margin" || base.starts_with("margin-") {
        return GROUP_MARGIN;
    }
    if base == "padding" || base.starts_with("padding-") {
        return GROUP_PADDING;
    }
    if matches!(base, "inset" | "top" | "right" | "bottom" | "left") || base.starts_with("inset-") {
        return GROUP_INSET;
    }
    if base == "border-radius"
        || base.starts_with("border-radius-")
        || (base.starts_with("border-") && base.ends_with("-radius"))
    {
        return GROUP_BORDER_RADIUS;
    }
    if base == "border-image" || base.starts_with("border-image-") || base == "border" {
        return GROUP_BORDER | GROUP_BORDER_IMAGE;
    }
    if base.starts_with("border-") {
        return GROUP_BORDER;
    }
    if base == "background" || base.starts_with("background-") {
        return GROUP_BACKGROUND;
    }
    if base == "font" || base.starts_with("font-") || base == "line-height" {
        return GROUP_FONT;
    }
    if base == "flex" || base.starts_with("flex-") {
        return GROUP_FLEX;
    }
    if matches!(
        base,
        "grid" | "grid-gap" | "grid-row-gap" | "grid-column-gap"
    ) {
        return GROUP_GRID | GROUP_GAP;
    }
    if base.starts_with("grid-") {
        return GROUP_GRID;
    }
    if matches!(base, "gap" | "row-gap" | "column-gap") {
        return GROUP_GAP;
    }
    property_overlap_mask_extra(base)
}

fn property_overlap_mask_extra(base: &str) -> u64 {
    if base.starts_with("place-") || base.starts_with("align-") || base.starts_with("justify-") {
        return GROUP_PLACE;
    }
    if base == "overflow" || base.starts_with("overflow-") || base == "word-wrap" {
        return GROUP_OVERFLOW;
    }
    if base == "transition" || base.starts_with("transition-") {
        return GROUP_TRANSITION;
    }
    if base == "animation" || base.starts_with("animation-") {
        return GROUP_ANIMATION;
    }
    if base == "outline" || base.starts_with("outline-") {
        return GROUP_OUTLINE;
    }
    if base == "list-style" || base.starts_with("list-style-") {
        return GROUP_LIST_STYLE;
    }
    if base == "text-decoration" || base.starts_with("text-decoration-") {
        return GROUP_TEXT_DECORATION;
    }
    if base == "text-emphasis" || base.starts_with("text-emphasis-") {
        return GROUP_TEXT_EMPHASIS;
    }
    if base == "column-rule"
        || base.starts_with("column-rule-")
        || base == "row-rule"
        || base.starts_with("row-rule-")
        || base == "rule"
        || base.starts_with("rule-")
    {
        return GROUP_COLUMN_RULE;
    }
    if matches!(base, "columns" | "column-width" | "column-count") {
        return GROUP_COLUMNS;
    }
    if base == "mask" || base.starts_with("mask-") {
        return GROUP_MASK;
    }
    if base == "offset"
        || base.starts_with("offset-")
        || base == "motion"
        || base.starts_with("motion-")
    {
        return GROUP_OFFSET;
    }
    if base == "scroll-margin"
        || base.starts_with("scroll-margin-")
        || base == "scroll-snap-margin"
        || base.starts_with("scroll-snap-margin-")
    {
        return GROUP_SCROLL_MARGIN;
    }
    if base == "scroll-padding" || base.starts_with("scroll-padding-") {
        return GROUP_SCROLL_PADDING;
    }
    if base == "container" || base.starts_with("container-") {
        return GROUP_CONTAINER;
    }
    property_overlap_mask_modern(base)
}

fn property_overlap_mask_modern(base: &str) -> u64 {
    if base == "white-space"
        || base.starts_with("white-space-")
        || base == "text-wrap"
        || base.starts_with("text-wrap-")
    {
        return GROUP_WHITE_SPACE;
    }
    if base == "text-box" || base.starts_with("text-box-") {
        return GROUP_TEXT_BOX;
    }
    if base == "overscroll-behavior" || base.starts_with("overscroll-behavior-") {
        return GROUP_OVERSCROLL;
    }
    if base == "contain-intrinsic-size" || base.starts_with("contain-intrinsic-") {
        return GROUP_CONTAIN_INTRINSIC;
    }
    if base == "position" || base.starts_with("position-") {
        return GROUP_POSITION;
    }
    if base == "view-timeline" || base.starts_with("view-timeline-") {
        return GROUP_VIEW_TIMELINE;
    }
    if base == "scroll-timeline" || base.starts_with("scroll-timeline-") {
        return GROUP_SCROLL_TIMELINE;
    }
    if base == "marker" || base.starts_with("marker-") {
        return GROUP_MARKER;
    }
    if base == "caret" || base.starts_with("caret-") {
        return GROUP_CARET;
    }
    if base == "corners" {
        return GROUP_BORDER_RADIUS | GROUP_CORNER_SHAPE;
    }
    if base == "corner-shape" || base.starts_with("corner-") {
        return GROUP_CORNER_SHAPE;
    }
    if base == "scroll-start" || base.starts_with("scroll-start-") {
        return GROUP_SCROLL_START;
    }
    property_overlap_mask_misc(base)
}

fn property_overlap_mask_misc(base: &str) -> u64 {
    if base == "text-spacing" || base.starts_with("text-spacing-") || base == "text-autospace" {
        return GROUP_TEXT_SPACING;
    }
    if base == "text-align" || base.starts_with("text-align-") {
        return GROUP_TEXT_ALIGN;
    }
    if base == "cue"
        || base.starts_with("cue-")
        || base == "pause"
        || base.starts_with("pause-")
        || base == "rest"
        || base.starts_with("rest-")
    {
        return GROUP_SPEECH;
    }
    if base == "box-shadow" || base.starts_with("box-shadow-") {
        return GROUP_BOX_SHADOW;
    }
    if base == "interest-delay" || base.starts_with("interest-delay-") {
        return GROUP_INTEREST_DELAY;
    }
    match base {
        "transform" | "translate" | "rotate" | "scale" => GROUP_TRANSFORM,
        "display" => GROUP_DISPLAY,
        "width" => GROUP_WIDTH,
        "height" => GROUP_HEIGHT,
        "inline-size" | "block-size" => GROUP_WIDTH | GROUP_HEIGHT,
        "min-width" => GROUP_MIN_WIDTH,
        "min-height" => GROUP_MIN_HEIGHT,
        "min-inline-size" | "min-block-size" => GROUP_MIN_WIDTH | GROUP_MIN_HEIGHT,
        "max-width" => GROUP_MAX_WIDTH,
        "max-height" => GROUP_MAX_HEIGHT,
        "max-inline-size" | "max-block-size" => GROUP_MAX_WIDTH | GROUP_MAX_HEIGHT,
        "break-before" | "break-after" | "break-inside" | "page-break-before"
        | "page-break-after" | "page-break-inside" => GROUP_BREAK,
        "line-clamp" | "max-lines" | "block-ellipsis" | "continue" => GROUP_LINE_CLAMP,
        "vertical-align" | "alignment-baseline" | "baseline-shift" | "baseline-source" => {
            GROUP_BASELINE
        }
        "print-color-adjust" | "color-adjust" => GROUP_PRINT_COLOR_ADJUST,
        _ => 0,
    }
}

/// Whether two CSS property names can interact in the cascade and therefore
/// must keep their relative order.
pub(super) fn properties_overlap(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    if a.starts_with("--") || b.starts_with("--") {
        return false;
    }
    let a_base = strip_vendor_prefix(a);
    let b_base = strip_vendor_prefix(b);
    if a_base == b_base {
        return true;
    }
    let ma = property_overlap_mask(a);
    let mb = property_overlap_mask(b);
    if ma == GROUP_ALL || mb == GROUP_ALL {
        return true;
    }
    if (ma & mb) != 0 {
        return true;
    }
    // Defense-in-depth for any unmodeled or future CSS shorthand/longhand pair
    // (`foo` vs `foo-bar`), paired with stem hashing in `unmasked_bloom_key`.
    ma == 0 && mb == 0 && (is_hyphen_prefix(a_base, b_base) || is_hyphen_prefix(b_base, a_base))
}

fn is_hyphen_prefix(prefix: &str, full: &str) -> bool {
    full.as_bytes()
        .get(prefix.len())
        .is_some_and(|&b| b == b'-')
        && full.starts_with(prefix)
}

/// Whether a standard property accepts CSS `<color>` values (safe for named
/// color <-> hex shortening and `transparent` -> `#0000`).
pub(super) fn accepts_color_value(prop: &str) -> bool {
    let base = strip_vendor_prefix(prop);
    if matches!(
        base,
        "color"
            | "background"
            | "background-color"
            | "border"
            | "border-color"
            | "border-top"
            | "border-right"
            | "border-bottom"
            | "border-left"
            | "border-inline"
            | "border-inline-start"
            | "border-inline-end"
            | "border-block"
            | "border-block-start"
            | "border-block-end"
            | "outline"
            | "outline-color"
            | "box-shadow"
            | "text-shadow"
            | "text-decoration"
            | "text-decoration-color"
            | "text-emphasis"
            | "text-emphasis-color"
            | "column-rule"
            | "column-rule-color"
            | "caret-color"
            | "accent-color"
            | "fill"
            | "stroke"
            | "stop-color"
            | "flood-color"
            | "lighting-color"
            | "scrollbar-color"
    ) {
        return true;
    }
    base.starts_with("border-") && base.ends_with("-color")
}

/// Whether a property takes a 1-to-4-value box shorthand (top/right/bottom/left).
pub(super) fn is_box_shorthand(prop: &str) -> bool {
    matches!(
        prop,
        "margin"
            | "padding"
            | "inset"
            | "border-width"
            | "border-style"
            | "border-color"
            | "scroll-margin"
            | "scroll-padding"
    )
}

/// Whether a property takes a 1-to-2-value symmetric pair (`a a` -> `a`).
pub(super) fn is_pair_shorthand(prop: &str) -> bool {
    matches!(
        prop,
        "padding-inline"
            | "padding-block"
            | "margin-inline"
            | "margin-block"
            | "inset-inline"
            | "inset-block"
            | "gap"
            | "place-items"
            | "place-content"
            | "place-self"
            | "overflow"
            | "overscroll-behavior"
    )
}

/// Whether `value` is positively known to be a universally valid CSS 2.1
/// value for `prop`, making it safe to drop an earlier overridden declaration
/// on the same property without breaking progressive enhancement or CSS error
/// recovery (e.g. `display: inline-block; display: flex`, `position: relative;
/// position: sticky`, `display: block; display: banana`, `height: 100vh;
/// height: 100svmin`).
pub(super) fn is_known_universal_value(prop: &str, value: &str) -> bool {
    if value.is_empty() || !value.is_ascii() || value.contains('(') || value.contains("/*") {
        return false;
    }
    match prop {
        "display" => matches_ci(
            value,
            &[
                "none",
                "block",
                "inline",
                "inline-block",
                "table",
                "table-row",
                "table-cell",
                "list-item",
            ],
        ),
        "position" => matches_ci(value, &["static", "relative", "absolute", "fixed"]),
        "overflow" | "overflow-x" | "overflow-y" => {
            matches_ci(value, &["visible", "hidden", "scroll", "auto"])
        }
        "visibility" => matches_ci(value, &["visible", "hidden", "collapse"]),
        "text-align" => matches_ci(value, &["left", "right", "center", "justify"]),
        "white-space" => matches_ci(value, &["normal", "nowrap", "pre", "pre-wrap", "pre-line"]),
        "float" => matches_ci(value, &["left", "right", "none"]),
        "clear" => matches_ci(value, &["left", "right", "both", "none"]),
        "font-style" => matches_ci(value, &["normal", "italic", "oblique"]),
        "font-weight" => matches_ci(
            value,
            &[
                "normal", "bold", "100", "200", "300", "400", "500", "600", "700", "800", "900",
            ],
        ),
        "cursor" => matches_ci(
            value,
            &[
                "auto",
                "default",
                "pointer",
                "text",
                "move",
                "crosshair",
                "help",
                "wait",
            ],
        ),
        "z-index" => value.eq_ignore_ascii_case("auto") || is_plain_css_integer(value),
        "color"
        | "background-color"
        | "border-color"
        | "border-top-color"
        | "border-right-color"
        | "border-bottom-color"
        | "border-left-color"
        | "outline-color" => is_css2_color_literal(value),
        "margin" | "margin-top" | "margin-right" | "margin-bottom" | "margin-left" | "top"
        | "right" | "bottom" | "left" => {
            value.eq_ignore_ascii_case("auto") || is_css2_length_or_pct(value, true)
        }
        "padding" | "padding-top" | "padding-right" | "padding-bottom" | "padding-left"
        | "min-width" | "min-height" => is_css2_length_or_pct(value, false),
        "width" | "height" => {
            value.eq_ignore_ascii_case("auto") || is_css2_length_or_pct(value, false)
        }
        "max-width" | "max-height" => {
            value.eq_ignore_ascii_case("none") || is_css2_length_or_pct(value, false)
        }
        _ => false,
    }
}

fn matches_ci(value: &str, allowed: &[&str]) -> bool {
    allowed.iter().any(|c| value.eq_ignore_ascii_case(c))
}

fn is_plain_css_integer(value: &str) -> bool {
    let bytes = value.as_bytes();
    let digits = bytes
        .strip_prefix(b"+")
        .or_else(|| bytes.strip_prefix(b"-"))
        .unwrap_or(bytes);
    !digits.is_empty() && digits.iter().all(u8::is_ascii_digit)
}

fn is_css2_length_or_pct(value: &str, allow_negative: bool) -> bool {
    if value == "0" {
        return true;
    }
    let bytes = value.as_bytes();
    let mut i = 0usize;
    if matches!(bytes.first(), Some(b'+' | b'-')) {
        if bytes[0] == b'-' && !allow_negative {
            return false;
        }
        i = 1;
    }
    let int_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    let has_int = i > int_start;
    let mut has_frac = false;
    if bytes.get(i) == Some(&b'.') {
        i += 1;
        let frac_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        // CSS `<number-token>` requires at least one digit after `.` (reject `1.px`, `.px`).
        if i == frac_start {
            return false;
        }
        has_frac = true;
    }
    if (!has_int && !has_frac) || i == bytes.len() {
        return false;
    }
    let unit = &value[i..];
    matches_ci(unit, &["px", "em", "%", "pt", "cm", "mm", "in", "pc"])
}

fn is_css2_color_literal(value: &str) -> bool {
    if let Some(hex) = value.strip_prefix('#') {
        return matches!(hex.len(), 3 | 6) && hex.bytes().all(|b| b.is_ascii_hexdigit());
    }
    matches_ci(
        value,
        &[
            "transparent",
            "black",
            "white",
            "red",
            "green",
            "blue",
            "gray",
            "silver",
            "maroon",
            "navy",
            "olive",
            "purple",
            "teal",
            "yellow",
            "aqua",
            "fuchsia",
            "lime",
            "orange",
        ],
    )
}

/// ASCII case-insensitive substring check without allocation.
pub(super) fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() {
        return true;
    }
    if n.len() > h.len() {
        return false;
    }
    h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

/// How a CSS property allows stripping a length unit from unsigned zero
/// (`0px` -> `0`) without changing browser parsing or error recovery.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ZeroLengthMode {
    /// Property does not accept `<length>`, is unknown, or has `<number>`/`<length>`
    /// ambiguity (e.g. `opacity`, `z-index`, `flex`, `font`, `line-height`, `columns`).
    None,
    /// Property accepts `<length>` both at top level and inside length-accepting
    /// CSS functions (e.g. `margin`, `padding`, `width`, `border`, `gap`, `box-shadow`).
    TopLevelAndFn,
    /// Property accepts `<length>` only inside length-accepting CSS functions
    /// (e.g. `transform: translate(0px)`, `filter: blur(0px)`, `clip-path: inset(0px)`).
    FnOnly,
}

/// Classify whether unsigned `0<length-unit>` may be shortened to `0` for `prop`.
///
/// Uses a positive allowlist (defaulting to `ZeroLengthMode::None`) so unknown
/// or non-length properties such as `opacity: 0px` never turn invalid tokens
/// into valid unitless numbers.
pub(super) fn zero_length_mode(prop: &str) -> ZeroLengthMode {
    let bytes = prop.as_bytes();
    if bytes.is_empty() || bytes.len() > 48 || bytes.starts_with(b"--") {
        return ZeroLengthMode::None;
    }
    let mut buf = [0u8; 48];
    for (dst, &b) in buf.iter_mut().zip(bytes.iter()) {
        if !b.is_ascii() || b == b'\\' {
            return ZeroLengthMode::None;
        }
        *dst = b.to_ascii_lowercase();
    }
    let Ok(lower) = std::str::from_utf8(&buf[..bytes.len()]) else {
        return ZeroLengthMode::None;
    };
    let base = strip_vendor_prefix(lower);
    if accepts_top_level_length(base) {
        ZeroLengthMode::TopLevelAndFn
    } else if matches!(
        base,
        "transform"
            | "filter"
            | "backdrop-filter"
            | "clip-path"
            | "background-image"
            | "mask-image"
            | "offset-path"
            | "shape-outside"
    ) {
        ZeroLengthMode::FnOnly
    } else {
        ZeroLengthMode::None
    }
}

fn accepts_top_level_length(base: &str) -> bool {
    if (base == "margin" || (base.starts_with("margin-") && base != "margin-trim"))
        || base == "padding"
        || base.starts_with("padding-")
        || base == "inset"
        || base.starts_with("inset-")
        || base == "scroll-margin"
        || base.starts_with("scroll-margin-")
        || base == "scroll-snap-margin"
        || base.starts_with("scroll-snap-margin-")
        || base == "scroll-padding"
        || base.starts_with("scroll-padding-")
    {
        return true;
    }
    if base.starts_with("border-")
        && ((base.ends_with("-width") && base != "border-image-width") || base.ends_with("-radius"))
    {
        return true;
    }
    matches!(
        base,
        "top"
            | "right"
            | "bottom"
            | "left"
            | "width"
            | "height"
            | "min-width"
            | "min-height"
            | "max-width"
            | "max-height"
            | "inline-size"
            | "block-size"
            | "min-inline-size"
            | "min-block-size"
            | "max-inline-size"
            | "max-block-size"
            | "contain-intrinsic-size"
            | "contain-intrinsic-width"
            | "contain-intrinsic-height"
            | "contain-intrinsic-inline-size"
            | "contain-intrinsic-block-size"
            | "border"
            | "border-width"
            | "border-top"
            | "border-right"
            | "border-bottom"
            | "border-left"
            | "border-inline"
            | "border-inline-start"
            | "border-inline-end"
            | "border-block"
            | "border-block-start"
            | "border-block-end"
            | "border-radius"
            | "border-spacing"
            | "outline"
            | "outline-width"
            | "outline-offset"
            | "gap"
            | "row-gap"
            | "column-gap"
            | "grid-gap"
            | "grid-row-gap"
            | "grid-column-gap"
            | "grid-template-columns"
            | "grid-template-rows"
            | "grid-auto-columns"
            | "grid-auto-rows"
            | "flex-basis"
            | "column-width"
            | "column-rule"
            | "column-rule-width"
            | "row-rule"
            | "row-rule-width"
            | "rule"
            | "rule-width"
            | "overflow-clip-margin"
            | "background"
            | "background-position"
            | "background-position-x"
            | "background-position-y"
            | "background-size"
            | "mask"
            | "mask-position"
            | "mask-size"
            | "box-shadow"
            | "text-shadow"
            | "object-position"
            | "perspective"
            | "perspective-origin"
            | "transform-origin"
            | "translate"
            | "offset"
            | "offset-distance"
            | "offset-anchor"
            | "offset-position"
            | "font-size"
            | "letter-spacing"
            | "word-spacing"
            | "text-indent"
            | "text-decoration-thickness"
            | "text-underline-offset"
            | "vertical-align"
            | "baseline-shift"
            | "shape-margin"
            | "view-timeline-inset"
            | "clip"
            | "x"
            | "y"
            | "cx"
            | "cy"
            | "r"
            | "rx"
            | "ry"
            | "stroke-width"
            | "stroke-dashoffset"
            | "stroke-dasharray"
    )
}

/// Whether `value` is a CSS-wide keyword (`initial`, `inherit`, `unset`,
/// `revert`, `revert-layer`) that cannot be safely folded into a shorthand.
pub(super) fn is_css_wide_keyword(value: &str) -> bool {
    value.eq_ignore_ascii_case("initial")
        || value.eq_ignore_ascii_case("inherit")
        || value.eq_ignore_ascii_case("unset")
        || value.eq_ignore_ascii_case("revert")
        || value.eq_ignore_ascii_case("revert-layer")
}
