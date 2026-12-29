// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Shared FAST handler support and deprecated compatibility aliases.
//!
//! FAST hydration implementations live in `fast_v2` and `fast_v3`. This module
//! owns behavior shared by both versions and keeps the original `plugin::fast`
//! public path available.

use crate::{format_plain_json_scalar, ResponseWriter, Result, ScalarBuffer};
#[cfg(feature = "serde-json")]
use serde_json::Value;
use webui_protocol::attrs::camel_to_kebab;
#[cfg(feature = "serde-json")]
use webui_state::StateSource;
use webui_state::{StateKind, StateRef};

pub use super::fast_v2::FastV2HydrationPlugin;

/// Deprecated compatibility alias for the legacy `fast` handler plugin.
///
/// Use [`FastV2HydrationPlugin`] for explicit FAST 2 compatibility. FAST 3
/// marker output lives in [`super::fast_v3::FastV3HydrationPlugin`].
#[deprecated(
    since = "0.0.11",
    note = "use plugin::fast_v2::FastV2HydrationPlugin for FAST 2 compatibility or plugin::fast_v3::FastV3HydrationPlugin for FAST 3"
)]
pub type FastHydrationPlugin = super::fast_v2::FastV2HydrationPlugin;

#[cfg(feature = "serde-json")]
pub(crate) fn write_route_component_state(
    state: &Value,
    writer: &mut dyn ResponseWriter,
) -> Result<()> {
    write_route_component_state_ref(state.as_state_ref(), writer)
}

pub(crate) fn write_route_component_state_ref(
    state: StateRef<'_>,
    writer: &mut dyn ResponseWriter,
) -> Result<()> {
    let Some(obj) = state.as_object() else {
        return Ok(());
    };

    let mut result = Ok(());
    obj.for_each_entry(&mut |key, value| {
        if result.is_err() {
            return;
        }
        let mut scalar = ScalarBuffer::new();
        let text = match value.kind() {
            StateKind::Str(s) => s,
            StateKind::Int(_) | StateKind::Uint(_) | StateKind::Float(_) | StateKind::Bool(_) => {
                let Some(formatted) = format_plain_json_scalar(&mut scalar, value) else {
                    return;
                };
                formatted
            }
            _ => return,
        };

        let attr_name = camel_to_kebab(key);
        result = (|| {
            writer.write(" ")?;
            writer.write(&attr_name)?;
            writer.write("=\"")?;
            crate::route_renderer::write_escaped_state_attr(writer, text)?;
            writer.write("\"")
        })();
    });

    result
}

#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods)]

    use super::*;
    use crate::plugin::{fast_v3::FastV3HydrationPlugin, HandlerPlugin};

    struct TestWriter {
        output: String,
    }

    impl TestWriter {
        fn new() -> Self {
            Self {
                output: String::new(),
            }
        }
    }

    impl ResponseWriter for TestWriter {
        fn write(&mut self, content: &str) -> Result<()> {
            self.output.push_str(content);
            Ok(())
        }

        fn end(&mut self) -> Result<()> {
            Ok(())
        }
    }

    #[test]
    #[allow(deprecated)]
    fn test_fast_alias_uses_v2_markers() {
        let mut plugin = FastHydrationPlugin::new();
        plugin.push_scope();
        let mut writer = TestWriter::new();
        assert!(plugin
            .on_binding_start("userName", false, &mut writer)
            .is_ok());
        assert_eq!(writer.output, "<!--fe-b$$start$$0$$userName$$fe-b-->");
    }

    fn render_route_state(plugin: &dyn HandlerPlugin, state: &Value) -> String {
        let mut writer = TestWriter::new();
        plugin
            .write_route_component_state(state, &mut writer)
            .unwrap();
        writer.output
    }

    #[test]
    fn fast_route_component_state_emits_scalar_attrs_only() {
        let state = serde_json::json!({
            "title": "A&B\"<>",
            "count": 42,
            "enabled": true,
            "items": [{"name": "ignored"}],
            "meta": {"nested": "ignored"},
        });
        let fast_v2 = FastV2HydrationPlugin::new();
        let fast_v3 = FastV3HydrationPlugin::new();

        for plugin in [
            &fast_v2 as &dyn HandlerPlugin,
            &fast_v3 as &dyn HandlerPlugin,
        ] {
            let output = render_route_state(plugin, &state);
            assert!(
                output.contains(r#" title="A&amp;B&quot;&lt;&gt;""#),
                "escaped scalar string attr missing: {output}"
            );
            assert!(
                output.contains(r#" count="42""#),
                "numeric scalar attr missing: {output}"
            );
            assert!(
                output.contains(r#" enabled="true""#),
                "boolean scalar attr missing: {output}"
            );
            assert!(
                !output.contains("items="),
                "complex array attr must be omitted: {output}"
            );
            assert!(
                !output.contains("meta="),
                "complex object attr must be omitted: {output}"
            );
        }
    }

    #[test]
    fn fast_route_component_state_ignores_non_object_values() {
        let state = serde_json::json!(["not", "an", "object"]);
        let fast_v2 = FastV2HydrationPlugin::new();
        let fast_v3 = FastV3HydrationPlugin::new();

        for plugin in [
            &fast_v2 as &dyn HandlerPlugin,
            &fast_v3 as &dyn HandlerPlugin,
        ] {
            assert_eq!(render_route_state(plugin, &state), "");
        }
    }

    #[test]
    fn nullish_attributes_preserve_fast_binding_markers() -> Result<()> {
        use crate::{RenderOptions, WebUIHandler};
        use std::collections::HashMap;
        use webui_protocol::{FastElementData, FragmentList, WebUIFragment, WebUIProtocol};

        let data = FastElementData { binding_count: 3 };
        let cases = [
            (
                WebUIHandler::with_plugin(|| Box::new(FastV2HydrationPlugin::new())),
                data.encode_v2(false).to_vec(),
                "<test-input><input data-label=\"After\" data-fe-c-0-3><span>\
                 <!--fe-b$$start$$3$$label$$fe-b-->After<!--fe-b$$end$$3$$label$$fe-b-->\
                 </span></test-input>",
            ),
            (
                WebUIHandler::with_plugin(|| Box::new(FastV3HydrationPlugin::new())),
                data.encode_v3().to_vec(),
                "<test-input><input data-label=\"After\" data-fe=\"3\"><span>\
                 <!--fe:b-->After<!--fe:/b--></span></test-input>",
            ),
        ];
        for (handler, data, expected) in cases {
            let protocol = WebUIProtocol::new(HashMap::from([
                (
                    "index.html".into(),
                    FragmentList {
                        fragments: vec![
                            WebUIFragment::raw("<test-input>"),
                            WebUIFragment::component("test-input"),
                            WebUIFragment::raw("</test-input>"),
                        ],
                        contains_boundary: false,
                    },
                ),
                (
                    "test-input".into(),
                    FragmentList {
                        fragments: vec![
                            WebUIFragment::raw("<input"),
                            WebUIFragment::attribute("pattern", "missing"),
                            WebUIFragment::attribute("title", "nullValue"),
                            WebUIFragment::attribute("data-label", "label"),
                            WebUIFragment::plugin(data),
                            WebUIFragment::raw("><span>"),
                            WebUIFragment::signal("label", false),
                            WebUIFragment::raw("</span>"),
                        ],
                        contains_boundary: false,
                    },
                ),
            ]));
            let state = serde_json::json!({"nullValue": null, "label": "After"});
            let mut writer = TestWriter::new();
            handler.handle(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )?;
            assert_eq!(writer.output, expected);
        }
        Ok(())
    }

    #[cfg(feature = "derive")]
    #[test]
    fn fast_route_component_state_key_order_matches_across_value_tape_and_derive() {
        #[derive(crate::WebUIState)]
        struct CollidingRouteState {
            #[webui(rename = "myValue")]
            my_value: &'static str,
            #[webui(rename = "my-value")]
            my_kebab: &'static str,
        }

        let json = r#"{"myValue":"camel","my-value":"kebab"}"#;
        let value: Value = serde_json::from_str(json).expect("parse value");
        let mut tape_buf = webui_state::JsonTapeBuf::new();
        let tape = tape_buf.parse(json).expect("parse tape");
        let derived = CollidingRouteState {
            my_value: "camel",
            my_kebab: "kebab",
        };

        let render_ref = |src: webui_state::StateRef<'_>| {
            let mut writer = TestWriter::new();
            write_route_component_state_ref(src, &mut writer).expect("write attrs");
            writer.output
        };

        let expected = render_ref(value.as_state_ref());
        assert_eq!(render_ref(tape.as_state_ref()), expected);
        assert_eq!(render_ref(derived.as_state_ref()), expected);

        // Native HashMap<String, V> and HashMap<&str, V> must also be deterministic
        // and match BTreeMap sorted order regardless of insertion order or hash seed.
        let mut btree = std::collections::BTreeMap::new();
        btree.insert("myValue", "camel");
        btree.insert("my-value", "kebab");
        let expected_sorted = render_ref(btree.as_state_ref());

        for trial in 0..8 {
            let mut hash_str = std::collections::HashMap::new();
            let mut hash_owned = std::collections::HashMap::new();
            if trial % 2 == 0 {
                hash_str.insert("myValue", "camel");
                hash_str.insert("my-value", "kebab");
                hash_owned.insert("myValue".to_string(), "camel");
                hash_owned.insert("my-value".to_string(), "kebab");
            } else {
                hash_str.insert("my-value", "kebab");
                hash_str.insert("myValue", "camel");
                hash_owned.insert("my-value".to_string(), "kebab");
                hash_owned.insert("myValue".to_string(), "camel");
            }
            assert_eq!(render_ref(hash_str.as_state_ref()), expected_sorted);
            assert_eq!(render_ref(hash_owned.as_state_ref()), expected_sorted);
        }
    }
}
