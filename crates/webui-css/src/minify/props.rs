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
    if base == "border-radius" || (base.starts_with("border-") && base.ends_with("-radius")) {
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
    if base == "grid" {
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
    if base == "overflow" || base.starts_with("overflow-") {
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
    if base == "column-rule" || base.starts_with("column-rule-") {
        return GROUP_COLUMN_RULE;
    }
    if matches!(base, "columns" | "column-width" | "column-count") {
        return GROUP_COLUMNS;
    }
    if base == "mask" || base.starts_with("mask-") {
        return GROUP_MASK;
    }
    if base == "offset" || base.starts_with("offset-") {
        return GROUP_OFFSET;
    }
    if base == "scroll-margin" || base.starts_with("scroll-margin-") {
        return GROUP_SCROLL_MARGIN;
    }
    if base == "scroll-padding" || base.starts_with("scroll-padding-") {
        return GROUP_SCROLL_PADDING;
    }
    if base == "container" || base.starts_with("container-") {
        return GROUP_CONTAINER;
    }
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
    if matches!(base, "transform" | "translate" | "rotate" | "scale") {
        return GROUP_TRANSFORM;
    }
    if base == "display" {
        return GROUP_DISPLAY;
    }
    0
}

/// Whether two CSS property names can interact in the cascade and therefore
/// must keep their relative order.
pub(super) fn properties_overlap(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let a_custom = a.starts_with("--");
    let b_custom = b.starts_with("--");
    if a_custom || b_custom {
        return a == b;
    }
    if strip_vendor_prefix(a) == strip_vendor_prefix(b) {
        return true;
    }
    let ma = property_overlap_mask(a);
    let mb = property_overlap_mask(b);
    if ma == GROUP_ALL || mb == GROUP_ALL {
        return true;
    }
    (ma & mb) != 0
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

/// Whether a declaration value looks like a progressive-enhancement override
/// whose preceding fallback declaration must NOT be eliminated.
pub(super) fn is_progressive_fallback_pair(earlier_val: &str, later_val: &str) -> bool {
    if contains_ascii_ci(later_val, "var(")
        || contains_ascii_ci(later_val, "env(")
        || contains_ascii_ci(later_val, "oklch(")
        || contains_ascii_ci(later_val, "oklab(")
        || contains_ascii_ci(later_val, "lch(")
        || contains_ascii_ci(later_val, "lab(")
        || contains_ascii_ci(later_val, "color(")
        || contains_ascii_ci(later_val, "color-mix(")
        || contains_ascii_ci(later_val, "light-dark(")
        || contains_ascii_ci(later_val, "anchor(")
        || contains_ascii_ci(later_val, "anchor-size(")
        || contains_ascii_ci(later_val, "attr(")
        || contains_ascii_ci(later_val, "calc-size(")
        || contains_ascii_ci(later_val, "from ")
    {
        return true;
    }
    if earlier_val.contains("-webkit-")
        || earlier_val.contains("-moz-")
        || earlier_val.contains("-ms-")
        || later_val.contains("-webkit-")
        || later_val.contains("-moz-")
        || later_val.contains("-ms-")
    {
        return true;
    }
    has_progressive_unit_or_keyword(later_val)
}

fn has_progressive_unit_or_keyword(value: &str) -> bool {
    const PROGRESSIVE: &[&str] = &[
        "dvh",
        "svh",
        "lvh",
        "dvw",
        "svw",
        "lvw",
        "dvi",
        "dvb",
        "svi",
        "svb",
        "lvi",
        "lvb",
        "dvmin",
        "dvmax",
        "svmin",
        "svmax",
        "lvmin",
        "lvmax",
        "cqw",
        "cqh",
        "cqi",
        "cqb",
        "cqmin",
        "cqmax",
        "fit-content",
        "stretch",
        "subgrid",
        "masonry",
        "balance",
        "pretty",
        "trim-both",
        "squircle",
    ];
    PROGRESSIVE
        .iter()
        .any(|needle| contains_ascii_ci(value, needle))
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

/// Whether `value` is a CSS-wide keyword (`initial`, `inherit`, `unset`,
/// `revert`, `revert-layer`) that cannot be safely folded into a shorthand.
pub(super) fn is_css_wide_keyword(value: &str) -> bool {
    value.eq_ignore_ascii_case("initial")
        || value.eq_ignore_ascii_case("inherit")
        || value.eq_ignore_ascii_case("unset")
        || value.eq_ignore_ascii_case("revert")
        || value.eq_ignore_ascii_case("revert-layer")
}
