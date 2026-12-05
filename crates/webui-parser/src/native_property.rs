// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Compile-time allowlist and SSR mapping for native HTML `:prop` bindings.
//!
//! Custom elements accept arbitrary `:prop="{{expr}}"` bindings (except blocked
//! HTML/script/prototype sinks). Native HTML elements instead accept a curated
//! set of safe live form-control DOM properties so templates can drive live
//! control state without exposing XSS or prototype-pollution sinks.

/// Runtime patching behavior for an allowed native DOM property binding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NativePropertyKind {
    /// String DOM property (`value` on `<input>` / `<textarea>`). Nullish
    /// values coerce to `""`.
    String,
    /// Boolean DOM property (`checked`, `indeterminate`, `selected`,
    /// `disabled`, `readOnly`, `multiple`). Accepts condition expressions.
    Boolean,
}

/// How SSR reflects the initial value of a native `:prop` binding into HTML.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NativePropertySsr {
    /// Emit an ordinary dynamic HTML attribute (e.g. `value="..."`).
    Attribute(&'static str),
    /// Emit a boolean HTML attribute when the condition is truthy.
    BooleanAttribute(&'static str),
    /// Emit a leading `\n` plus an escaped text binding inside an empty
    /// `<textarea>...</textarea>` so HTML5's initial-LF rule preserves leading
    /// newlines in the bound value.
    TextareaContent,
    /// No HTML attribute represents this property; client hydration primes it
    /// from projected initial state.
    None,
}

/// Compile-time metadata for one allowed native DOM property on a specific tag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NativePropertySpec {
    /// Canonical JavaScript DOM property name (e.g. `"checked"`, `"readOnly"`).
    pub js_name: &'static str,
    pub kind: NativePropertyKind,
    pub ssr: NativePropertySsr,
}

/// Properties that must never be bound via `:prop` on any element.
///
/// Checked case-insensitively to prevent XSS (HTML/script injection) and
/// prototype-chain manipulation.
pub(crate) fn is_blocked_complex_property(name: &str) -> bool {
    name.eq_ignore_ascii_case("innerhtml")
        || name.eq_ignore_ascii_case("outerhtml")
        || name.eq_ignore_ascii_case("srcdoc")
        || name.eq_ignore_ascii_case("content")
        || name.eq_ignore_ascii_case("__proto__")
        || name.eq_ignore_ascii_case("constructor")
        || name.eq_ignore_ascii_case("prototype")
        || (name.len() >= 2 && name.as_bytes()[..2].eq_ignore_ascii_case(b"on"))
}

/// Fast ASCII case-insensitive scan for client-only `:indeterminate` bindings
/// so builds without events or primed properties skip read-plan compilation.
pub(crate) fn contains_primed_native_property(html: &str) -> bool {
    const NEEDLE: &[u8] = b":indeterminate";
    let bytes = html.as_bytes();
    let mut cursor = 0;
    while let Some(offset) = html[cursor..].find(':') {
        let start = cursor + offset;
        let end = start + NEEDLE.len();
        if end <= bytes.len() && bytes[start..end].eq_ignore_ascii_case(NEEDLE) {
            return true;
        }
        cursor = start + 1;
    }
    false
}

/// Resolve an authored `:prop` binding on a native HTML element.
///
/// Returns `None` when `prop_name` is not an allowed live DOM property on
/// `tag_name`. Tag and property matching is ASCII case-insensitive, and
/// multi-word properties accept both camelCase and kebab-case (`:readOnly` /
/// `:read-only` / `:readonly`).
pub(crate) fn resolve_native_property(
    tag_name: &str,
    prop_name: &str,
) -> Option<NativePropertySpec> {
    if prop_name.eq_ignore_ascii_case("value") {
        if tag_name.eq_ignore_ascii_case("textarea") {
            return Some(NativePropertySpec {
                js_name: "value",
                kind: NativePropertyKind::String,
                ssr: NativePropertySsr::TextareaContent,
            });
        }
        if tag_name.eq_ignore_ascii_case("input") {
            return Some(NativePropertySpec {
                js_name: "value",
                kind: NativePropertyKind::String,
                ssr: NativePropertySsr::Attribute("value"),
            });
        }
        return None;
    }

    if prop_name.eq_ignore_ascii_case("checked") {
        return tag_name
            .eq_ignore_ascii_case("input")
            .then_some(NativePropertySpec {
                js_name: "checked",
                kind: NativePropertyKind::Boolean,
                ssr: NativePropertySsr::BooleanAttribute("checked"),
            });
    }

    if prop_name.eq_ignore_ascii_case("indeterminate") {
        return tag_name
            .eq_ignore_ascii_case("input")
            .then_some(NativePropertySpec {
                js_name: "indeterminate",
                kind: NativePropertyKind::Boolean,
                ssr: NativePropertySsr::None,
            });
    }

    if prop_name.eq_ignore_ascii_case("selected") {
        return tag_name
            .eq_ignore_ascii_case("option")
            .then_some(NativePropertySpec {
                js_name: "selected",
                kind: NativePropertyKind::Boolean,
                ssr: NativePropertySsr::BooleanAttribute("selected"),
            });
    }

    if prop_name.eq_ignore_ascii_case("disabled") {
        return matches_any_tag(
            tag_name,
            &[
                "button", "fieldset", "input", "optgroup", "option", "select", "textarea",
            ],
        )
        .then_some(NativePropertySpec {
            js_name: "disabled",
            kind: NativePropertyKind::Boolean,
            ssr: NativePropertySsr::BooleanAttribute("disabled"),
        });
    }

    if prop_name.eq_ignore_ascii_case("readonly") || prop_name.eq_ignore_ascii_case("read-only") {
        return matches_any_tag(tag_name, &["input", "textarea"]).then_some(NativePropertySpec {
            js_name: "readOnly",
            kind: NativePropertyKind::Boolean,
            ssr: NativePropertySsr::BooleanAttribute("readonly"),
        });
    }

    if prop_name.eq_ignore_ascii_case("multiple") {
        return matches_any_tag(tag_name, &["input", "select"]).then_some(NativePropertySpec {
            js_name: "multiple",
            kind: NativePropertyKind::Boolean,
            ssr: NativePropertySsr::BooleanAttribute("multiple"),
        });
    }

    None
}

/// Human-readable list of allowed `:prop` bindings for a native element, used
/// only on cold diagnostic paths.
#[cold]
#[inline(never)]
pub(crate) fn supported_properties_for_tag(tag_name: &str) -> Option<&'static str> {
    if tag_name.eq_ignore_ascii_case("input") {
        Some(":value, :checked, :indeterminate, :disabled, :readOnly, :multiple")
    } else if tag_name.eq_ignore_ascii_case("textarea") {
        Some(":value, :disabled, :readOnly")
    } else if tag_name.eq_ignore_ascii_case("select") {
        Some(":disabled, :multiple")
    } else if tag_name.eq_ignore_ascii_case("option") {
        Some(":selected, :disabled")
    } else if matches_any_tag(tag_name, &["button", "fieldset", "optgroup"]) {
        Some(":disabled")
    } else {
        None
    }
}

#[inline]
fn matches_any_tag(tag_name: &str, allowed: &[&str]) -> bool {
    allowed
        .iter()
        .any(|candidate| tag_name.eq_ignore_ascii_case(candidate))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_form_control_properties() {
        assert_eq!(
            resolve_native_property("input", "value"),
            Some(NativePropertySpec {
                js_name: "value",
                kind: NativePropertyKind::String,
                ssr: NativePropertySsr::Attribute("value"),
            })
        );
        assert_eq!(
            resolve_native_property("INPUT", "checked"),
            Some(NativePropertySpec {
                js_name: "checked",
                kind: NativePropertyKind::Boolean,
                ssr: NativePropertySsr::BooleanAttribute("checked"),
            })
        );
        assert_eq!(
            resolve_native_property("input", "indeterminate"),
            Some(NativePropertySpec {
                js_name: "indeterminate",
                kind: NativePropertyKind::Boolean,
                ssr: NativePropertySsr::None,
            })
        );
        assert_eq!(
            resolve_native_property("textarea", "value"),
            Some(NativePropertySpec {
                js_name: "value",
                kind: NativePropertyKind::String,
                ssr: NativePropertySsr::TextareaContent,
            })
        );
        assert_eq!(
            resolve_native_property("option", "selected"),
            Some(NativePropertySpec {
                js_name: "selected",
                kind: NativePropertyKind::Boolean,
                ssr: NativePropertySsr::BooleanAttribute("selected"),
            })
        );
        assert_eq!(
            resolve_native_property("input", "read-only"),
            Some(NativePropertySpec {
                js_name: "readOnly",
                kind: NativePropertyKind::Boolean,
                ssr: NativePropertySsr::BooleanAttribute("readonly"),
            })
        );
        assert_eq!(
            resolve_native_property("select", "multiple"),
            Some(NativePropertySpec {
                js_name: "multiple",
                kind: NativePropertyKind::Boolean,
                ssr: NativePropertySsr::BooleanAttribute("multiple"),
            })
        );
    }

    #[test]
    fn rejects_disallowed_or_mismatched_native_properties() {
        assert_eq!(resolve_native_property("div", "value"), None);
        assert_eq!(resolve_native_property("div", "data"), None);
        assert_eq!(resolve_native_property("div", "innerHTML"), None);
        assert_eq!(resolve_native_property("a", "href"), None);
        assert_eq!(resolve_native_property("select", "value"), None);
        assert_eq!(resolve_native_property("select", "selectedIndex"), None);
        assert_eq!(resolve_native_property("dialog", "open"), None);
        assert_eq!(resolve_native_property("progress", "value"), None);
        assert_eq!(resolve_native_property("meter", "value"), None);
        assert_eq!(resolve_native_property("li", "value"), None);
        assert_eq!(resolve_native_property("textarea", "checked"), None);
        assert_eq!(resolve_native_property("input", "selected"), None);
        assert_eq!(resolve_native_property("option", "checked"), None);
    }

    #[test]
    fn detects_primed_native_properties_case_insensitively() {
        assert!(contains_primed_native_property(
            r#"<input type="checkbox" :indeterminate="{{mixed}}" />"#
        ));
        assert!(contains_primed_native_property(
            r#"<input type="checkbox" :INDETERMINATE="{{mixed}}" />"#
        ));
        assert!(!contains_primed_native_property(
            r#"<div style="color: red"><input :value="{{name}}" /></div>"#
        ));
    }

    #[test]
    fn blocks_injection_and_prototype_properties_case_insensitively() {
        assert!(is_blocked_complex_property("innerHTML"));
        assert!(is_blocked_complex_property("INNERHTML"));
        assert!(is_blocked_complex_property("outerHtml"));
        assert!(is_blocked_complex_property("srcdoc"));
        assert!(is_blocked_complex_property("onClick"));
        assert!(is_blocked_complex_property("ONLOAD"));
        assert!(is_blocked_complex_property("__proto__"));
        assert!(is_blocked_complex_property("constructor"));
        assert!(is_blocked_complex_property("prototype"));
        assert!(!is_blocked_complex_property("config"));
        assert!(!is_blocked_complex_property("open"));
    }
}
