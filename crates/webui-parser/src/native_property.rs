// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Compile-time allowlist and SSR mapping for native HTML `:prop` bindings.
//!
//! Custom elements accept arbitrary `:prop="{{expr}}"` bindings (except blocked
//! HTML/script injection sinks). Native HTML elements instead accept a curated
//! set of safe live DOM properties so templates can drive live form/control
//! state without exposing XSS or prototype-pollution sinks.

/// Runtime patching behavior for an allowed native DOM property binding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NativePropertyKind {
    /// String DOM property (`value`). Nullish values coerce to `""`.
    String,
    /// Boolean DOM property (`checked`, `selected`, `indeterminate`, `disabled`,
    /// `readOnly`, `multiple`, `open`, `muted`). Accepts condition expressions.
    Boolean,
    /// Direct non-string scalar DOM property (`selectedIndex`, `valueAsNumber`,
    /// `volume`). Assigned directly when non-nullish.
    Direct,
}

/// How SSR reflects the initial value of a native `:prop` binding into HTML.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NativePropertySsr {
    /// Emit an ordinary dynamic HTML attribute (e.g. `value="..."`).
    Attribute(&'static str),
    /// Emit a boolean HTML attribute when the condition is truthy.
    BooleanAttribute(&'static str),
    /// Emit an escaped text binding inside an empty `<textarea>...</textarea>`.
    TextareaContent,
    /// No HTML attribute represents this property; client hydration must prime it.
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
        if tag_name.eq_ignore_ascii_case("select") {
            return Some(NativePropertySpec {
                js_name: "value",
                kind: NativePropertyKind::String,
                ssr: NativePropertySsr::None,
            });
        }
        if matches_any_tag(
            tag_name,
            &[
                "input", "option", "button", "data", "meter", "progress", "param", "li",
            ],
        ) {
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

    if prop_name.eq_ignore_ascii_case("open") {
        return matches_any_tag(tag_name, &["details", "dialog"]).then_some(NativePropertySpec {
            js_name: "open",
            kind: NativePropertyKind::Boolean,
            ssr: NativePropertySsr::BooleanAttribute("open"),
        });
    }

    if prop_name.eq_ignore_ascii_case("muted") {
        return matches_any_tag(tag_name, &["audio", "video"]).then_some(NativePropertySpec {
            js_name: "muted",
            kind: NativePropertyKind::Boolean,
            ssr: NativePropertySsr::BooleanAttribute("muted"),
        });
    }

    if prop_name.eq_ignore_ascii_case("selectedindex")
        || prop_name.eq_ignore_ascii_case("selected-index")
    {
        return tag_name
            .eq_ignore_ascii_case("select")
            .then_some(NativePropertySpec {
                js_name: "selectedIndex",
                kind: NativePropertyKind::Direct,
                ssr: NativePropertySsr::None,
            });
    }

    if prop_name.eq_ignore_ascii_case("valueasnumber")
        || prop_name.eq_ignore_ascii_case("value-as-number")
    {
        return tag_name
            .eq_ignore_ascii_case("input")
            .then_some(NativePropertySpec {
                js_name: "valueAsNumber",
                kind: NativePropertyKind::Direct,
                ssr: NativePropertySsr::None,
            });
    }

    if prop_name.eq_ignore_ascii_case("volume") {
        return matches_any_tag(tag_name, &["audio", "video"]).then_some(NativePropertySpec {
            js_name: "volume",
            kind: NativePropertyKind::Direct,
            ssr: NativePropertySsr::None,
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
        Some(":value, :checked, :indeterminate, :disabled, :readOnly, :multiple, :valueAsNumber")
    } else if tag_name.eq_ignore_ascii_case("textarea") {
        Some(":value, :disabled, :readOnly")
    } else if tag_name.eq_ignore_ascii_case("select") {
        Some(":value, :selectedIndex, :disabled, :multiple")
    } else if tag_name.eq_ignore_ascii_case("option") {
        Some(":value, :selected, :disabled")
    } else if tag_name.eq_ignore_ascii_case("button") {
        Some(":value, :disabled")
    } else if matches_any_tag(tag_name, &["fieldset", "optgroup"]) {
        Some(":disabled")
    } else if matches_any_tag(tag_name, &["details", "dialog"]) {
        Some(":open")
    } else if matches_any_tag(tag_name, &["audio", "video"]) {
        Some(":muted, :volume")
    } else if matches_any_tag(tag_name, &["data", "meter", "progress", "param", "li"]) {
        Some(":value")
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
            resolve_native_property("select", "value"),
            Some(NativePropertySpec {
                js_name: "value",
                kind: NativePropertyKind::String,
                ssr: NativePropertySsr::None,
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
            resolve_native_property("select", "selected-index"),
            Some(NativePropertySpec {
                js_name: "selectedIndex",
                kind: NativePropertyKind::Direct,
                ssr: NativePropertySsr::None,
            })
        );
    }

    #[test]
    fn rejects_disallowed_or_mismatched_native_properties() {
        assert_eq!(resolve_native_property("div", "value"), None);
        assert_eq!(resolve_native_property("div", "data"), None);
        assert_eq!(resolve_native_property("div", "innerHTML"), None);
        assert_eq!(resolve_native_property("a", "href"), None);
        assert_eq!(resolve_native_property("textarea", "checked"), None);
        assert_eq!(resolve_native_property("input", "selected"), None);
        assert_eq!(resolve_native_property("option", "checked"), None);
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
