// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Handler plugin trait and built-in plugin implementations.
//!
//! Handler plugins write framework-specific hydration markers while shared
//! completion work, such as component template emission, stays in handler core.

#[cfg(feature = "fast-plugins")]
pub mod fast;
#[cfg(feature = "fast-plugins")]
pub mod fast_v2;
#[cfg(feature = "fast-plugins")]
pub mod fast_v3;
pub mod webui;

use crate::{ResponseWriter, Result};
use webui_protocol::CompactProtocol;

/// Split WebUI component bootstrap payload used by SSR `#webui-data` emission.
pub struct WebUiTemplatePayload<'a> {
    /// Component custom-element tag name.
    pub tag_name: &'a str,
    /// True when this component is a scriptless static template host (`"th":1`)
    /// that must be advertised in `#webui-data.staticHosts`.
    pub is_template_host: bool,
}

/// Context passed to plugin-specific SSR bootstrap extension hooks.
pub struct BootstrapExtensionContext<'a> {
    /// Full compact protocol for plugins that need additional component metadata.
    pub protocol: &'a CompactProtocol,
    /// Route-reachable component tags for this render, in deterministic
    /// traversal order (not a `HashSet`, whose iteration order varies with
    /// the process's randomized hash seed).
    pub components: &'a [String],
    /// Split WebUI template payloads collected for this render.
    pub payloads: &'a [WebUiTemplatePayload<'a>],
    /// CSP nonce for executable scripts, when configured.
    pub nonce: Option<&'a str>,
}

/// Bitmask of optional hot-path hooks a [`HandlerPlugin`] actively implements.
///
/// The handler queries [`HandlerPlugin::active_hooks`] once per render and
/// skips virtual calls for hooks the plugin leaves as no-ops (for example
/// non-raw text binding hooks and scope hooks on [`webui::WebUIHydrationPlugin`]).
pub const PLUGIN_HOOK_NON_RAW_BINDING: u8 = 1 << 0;
pub const PLUGIN_HOOK_SCOPE: u8 = 1 << 1;
pub const PLUGIN_HOOK_REPEAT_ITEM_END: u8 = 1 << 2;
pub const PLUGIN_HOOK_ELEMENT_DATA: u8 = 1 << 3;
/// Whether `on_if_start`/`on_if_end`/`on_for_start`/`on_for_end` inspect their
/// `name` fragment-ID argument. Plugins that ignore `name` (e.g. WebUI and
/// FAST 3) clear this bit so the handler skips formatting unnamed slot IDs.
pub const PLUGIN_HOOK_CONTROL_FLOW_NAME: u8 = 1 << 4;
pub const PLUGIN_HOOK_ALL: u8 = PLUGIN_HOOK_NON_RAW_BINDING
    | PLUGIN_HOOK_SCOPE
    | PLUGIN_HOOK_REPEAT_ITEM_END
    | PLUGIN_HOOK_ELEMENT_DATA
    | PLUGIN_HOOK_CONTROL_FLOW_NAME;

/// A handler plugin that can inject additional content during rendering.
///
/// Plugins receive callbacks at key points in the rendering lifecycle:
/// - **Scope management**: `push_scope` / `pop_scope` for component and loop boundaries
/// - **Binding lifecycle**: binding hooks around escaped and raw signals
/// - **For-loop lifecycle**: `on_for_start` / `on_for_end` around for-loop blocks
/// - **If-condition lifecycle**: `on_if_start` / `on_if_end` around if-condition blocks
/// - **Repeat items**: `on_repeat_item_start` / `on_repeat_item_end` per for-loop item
/// - **Element data**: `on_element_data` for parser-produced hydration metadata
/// - **Route state**: `write_route_component_state` for framework-specific opening-tag attributes
///
/// WebUI does not interpret what plugins write — it just calls the hooks.
/// Each framework defines its own marker format.
///
/// # Threading
///
/// Plugins must be [`Send`] because the same handler can create an owned
/// [`StreamingSession`](crate::StreamingSession). That session parks its live
/// per-render plugin between calls and may move to another host thread. Rust
/// cannot safely add `Send` after a factory result has been erased to
/// `Box<dyn HandlerPlugin>`, so the guarantee is established here.
///
/// Plugins do not need to be [`Sync`]. Every render receives a fresh instance,
/// and WebUI never invokes one instance concurrently. Sendable interior
/// mutability such as [`Cell`](std::cell::Cell) and
/// [`RefCell`](std::cell::RefCell) remains supported; thread-affine state such
/// as [`Rc`](std::rc::Rc) must be replaced with owned data, [`Arc`](std::sync::Arc),
/// or another sendable handle.
pub trait HandlerPlugin: Send {
    /// Bitmask of optional hot-path hooks this plugin uses (defaults to [`PLUGIN_HOOK_ALL`]).
    #[inline]
    fn active_hooks(&self) -> u8 {
        PLUGIN_HOOK_ALL
    }

    /// Enter a new scope (component or for-loop item boundary).
    /// Typically resets per-scope counters.
    fn push_scope(&mut self);

    /// Exit the current scope, restoring the parent scope state.
    fn pop_scope(&mut self);

    /// Called before rendering a signal binding.
    ///
    /// `raw` is true when the signal owns a replaceable HTML sibling range.
    fn on_binding_start(
        &mut self,
        name: &str,
        raw: bool,
        writer: &mut dyn ResponseWriter,
    ) -> Result<()>;

    /// Called after rendering a signal binding.
    ///
    /// `raw` is true when the signal owns a replaceable HTML sibling range.
    fn on_binding_end(
        &mut self,
        name: &str,
        raw: bool,
        writer: &mut dyn ResponseWriter,
    ) -> Result<()>;

    /// Called before rendering a for-loop block.
    /// Defaults to [`on_binding_start`](HandlerPlugin::on_binding_start).
    fn on_for_start(&mut self, name: &str, writer: &mut dyn ResponseWriter) -> Result<()> {
        self.on_binding_start(name, false, writer)
    }

    /// Called after rendering a for-loop block.
    /// Defaults to [`on_binding_end`](HandlerPlugin::on_binding_end).
    fn on_for_end(&mut self, name: &str, writer: &mut dyn ResponseWriter) -> Result<()> {
        self.on_binding_end(name, false, writer)
    }

    /// Called before rendering an if-condition block.
    /// Defaults to [`on_binding_start`](HandlerPlugin::on_binding_start).
    fn on_if_start(&mut self, name: &str, writer: &mut dyn ResponseWriter) -> Result<()> {
        self.on_binding_start(name, false, writer)
    }

    /// Called after rendering an if-condition block.
    /// Defaults to [`on_binding_end`](HandlerPlugin::on_binding_end).
    fn on_if_end(&mut self, name: &str, writer: &mut dyn ResponseWriter) -> Result<()> {
        self.on_binding_end(name, false, writer)
    }

    /// Called before rendering a repeat item in a for loop.
    fn on_repeat_item_start(&mut self, index: usize, writer: &mut dyn ResponseWriter)
        -> Result<()>;

    /// Called after rendering a repeat item.
    fn on_repeat_item_end(&mut self, index: usize, writer: &mut dyn ResponseWriter) -> Result<()>;

    /// Called when parser-produced element metadata is encountered.
    fn on_element_data(&mut self, data: &[u8], writer: &mut dyn ResponseWriter) -> Result<()>;

    /// Whether [`Self::write_route_component_state`] can read its state argument.
    ///
    /// Defaults to `true` so existing plugins keep their whole-root view.
    /// Return `false` only if the hook never reads state for this plugin
    /// instance. A streaming session may then discard unused event fields
    /// between host calls. This declaration does not suppress the hook.
    fn reads_route_component_state(&self) -> bool {
        true
    }

    /// Called when emitting a matched route component's opening tag.
    /// Plugins can write framework-specific attributes before the closing `>`.
    /// The default is a no-op.
    #[cfg(feature = "serde-json")]
    fn write_route_component_state(
        &self,
        _state: &serde_json::Value,
        _writer: &mut dyn ResponseWriter,
    ) -> Result<()> {
        Ok(())
    }

    /// Zero-copy [`webui_state::StateRef`] counterpart to
    /// [`HandlerPlugin::write_route_component_state`].
    ///
    /// Return `Some(result)` when handled directly from `StateRef`; return
    /// `None` (the default) to delegate to
    /// [`HandlerPlugin::write_route_component_state`], allowing the handler to
    /// borrow an underlying `&serde_json::Value` directly or materialize a
    /// cached `Value` at most once per render.
    fn write_route_component_state_ref(
        &self,
        _state: webui_state::StateRef<'_>,
        _writer: &mut dyn ResponseWriter,
    ) -> Option<Result<()>> {
        None
    }

    /// Emit component templates collected during SSR.  The default emits
    /// each template as-is (suitable for FAST `<f-template>` tags).  The
    /// WebUI split-payload path uses [`HandlerPlugin::collect_template_payloads`]
    /// instead.
    fn emit_templates(
        &self,
        protocol: &CompactProtocol,
        components: &[String],
        _nonce: Option<&str>,
        writer: &mut dyn ResponseWriter,
    ) -> Result<()> {
        emit_component_templates(protocol, components, writer)
    }

    /// Return compiled WebUI template metadata for the given components.
    ///
    /// The WebUI plugin overrides this to emit metadata in an inert data block.
    /// Returns `None` when templates are non-WebUI payloads (e.g. FAST
    /// `<f-template>` tags).
    fn collect_template_payloads<'a>(
        &self,
        _protocol: &'a CompactProtocol,
        _components: &[String],
    ) -> Option<Vec<WebUiTemplatePayload<'a>>> {
        None
    }

    /// Slice-based counterpart to [`HandlerPlugin::emit_templates`].
    ///
    /// The streaming checkpoint path captures the exact component tags rendered
    /// since the previous checkpoint as a borrowed `&[&str]`, avoiding the owned
    /// `Vec<String>` the ordinary body-end path builds. The default forwards
    /// to [`emit_component_templates_slice`] (verbatim FAST `<f-template>`
    /// emission).
    fn emit_templates_slice(
        &self,
        protocol: &CompactProtocol,
        tags: &[&str],
        _nonce: Option<&str>,
        writer: &mut dyn ResponseWriter,
    ) -> Result<()> {
        emit_component_templates_slice(protocol, tags, writer)
    }

    /// Slice-based counterpart to [`HandlerPlugin::collect_template_payloads`].
    ///
    /// Consumes a borrowed `&[&str]` of component tags so the streaming path can
    /// project per-checkpoint templates without materializing an owned set. The
    /// default returns `None`.
    fn collect_template_payloads_slice<'a>(
        &self,
        _protocol: &'a CompactProtocol,
        _tags: &[&str],
    ) -> Option<Vec<WebUiTemplatePayload<'a>>> {
        None
    }

    /// Emit plugin-specific executable SSR bootstrap code for the streaming
    /// path, given only the already-collected template payloads.
    ///
    /// Unlike [`HandlerPlugin::emit_bootstrap_extension`], this takes no
    /// `Vec<String>` component set — the streaming checkpoint has already
    /// projected the exact per-checkpoint payloads. The default is a no-op.
    fn emit_bootstrap_extension_payloads(
        &self,
        _payloads: &[WebUiTemplatePayload<'_>],
        _nonce: Option<&str>,
        _writer: &mut dyn ResponseWriter,
    ) -> Result<()> {
        Ok(())
    }

    /// Emit plugin-specific executable SSR bootstrap code, if needed.
    ///
    /// The handler emits shared metadata as inert `#webui-data`; client
    /// packages parse that data lazily. The default is a no-op.
    fn emit_bootstrap_extension(
        &self,
        _context: BootstrapExtensionContext<'_>,
        _writer: &mut dyn ResponseWriter,
    ) -> Result<()> {
        Ok(())
    }
}

/// Dispatch route-component attribute emission for `plugin` without cloning
/// `serde_json::Value` inputs and materializing non-JSON state at most once per render.
#[cfg(feature = "serde-json")]
pub(crate) fn dispatch_route_component_state(
    plugin: &dyn HandlerPlugin,
    state: (webui_state::StateRef<'_>, Option<&serde_json::Value>),
    materialized_cache: &std::cell::OnceCell<serde_json::Value>,
    writer: &mut dyn ResponseWriter,
) -> Result<()> {
    let (state_ref, root_json_value) = state;
    if let Some(result) = plugin.write_route_component_state_ref(state_ref, writer) {
        return result;
    }
    if !plugin.reads_route_component_state() {
        const EMPTY_STATE: serde_json::Value = serde_json::Value::Null;
        return plugin.write_route_component_state(&EMPTY_STATE, writer);
    }
    if let Some(borrowed) = root_json_value {
        return plugin.write_route_component_state(borrowed, writer);
    }
    let owned = materialized_cache.get_or_init(|| state_ref.to_value());
    plugin.write_route_component_state(owned, writer)
}

#[cfg(not(feature = "serde-json"))]
pub(crate) fn dispatch_route_component_state(
    plugin: &dyn HandlerPlugin,
    state_ref: webui_state::StateRef<'_>,
    writer: &mut dyn ResponseWriter,
) -> Result<()> {
    plugin
        .write_route_component_state_ref(state_ref, writer)
        .unwrap_or(Ok(()))
}

/// Default template emission: write each non-empty template verbatim.
/// Used by FAST parser plugins for `<f-template>` tags.
pub(crate) fn emit_component_templates(
    protocol: &CompactProtocol,
    components: &[String],
    writer: &mut dyn ResponseWriter,
) -> Result<()> {
    for name in components {
        if let Some(comp) = protocol.component_by_tag(name) {
            if !comp.template.is_empty() {
                writer.write(protocol.str(comp.template))?;
            }
        }
    }
    Ok(())
}

/// Slice-based counterpart to [`emit_component_templates`].
///
/// Writes each non-empty template verbatim for the borrowed component tags,
/// used by the streaming checkpoint fallback path.
pub(crate) fn emit_component_templates_slice(
    protocol: &CompactProtocol,
    tags: &[&str],
    writer: &mut dyn ResponseWriter,
) -> Result<()> {
    for &name in tags {
        if let Some(comp) = protocol.component_by_tag(name) {
            if !comp.template.is_empty() {
                writer.write(protocol.str(comp.template))?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::HandlerPlugin;
    use crate::{ResponseWriter, Result};

    #[derive(Default)]
    struct SendOnlyPlugin {
        scope_depth: Cell<usize>,
        binding_calls: Cell<usize>,
        raw_binding_calls: Cell<usize>,
    }

    struct TestWriter;

    impl ResponseWriter for TestWriter {
        fn write(&mut self, _content: &str) -> Result<()> {
            Ok(())
        }

        fn end(&mut self) -> Result<()> {
            Ok(())
        }
    }

    impl HandlerPlugin for SendOnlyPlugin {
        fn push_scope(&mut self) {
            self.scope_depth
                .set(self.scope_depth.get().saturating_add(1));
        }

        fn pop_scope(&mut self) {
            self.scope_depth
                .set(self.scope_depth.get().saturating_sub(1));
        }

        fn on_binding_start(
            &mut self,
            _name: &str,
            raw: bool,
            _writer: &mut dyn ResponseWriter,
        ) -> Result<()> {
            self.binding_calls
                .set(self.binding_calls.get().saturating_add(1));
            if raw {
                self.raw_binding_calls
                    .set(self.raw_binding_calls.get().saturating_add(1));
            }
            Ok(())
        }

        fn on_binding_end(
            &mut self,
            _name: &str,
            raw: bool,
            _writer: &mut dyn ResponseWriter,
        ) -> Result<()> {
            self.binding_calls
                .set(self.binding_calls.get().saturating_add(1));
            if raw {
                self.raw_binding_calls
                    .set(self.raw_binding_calls.get().saturating_add(1));
            }
            Ok(())
        }

        fn on_repeat_item_start(
            &mut self,
            _index: usize,
            _writer: &mut dyn ResponseWriter,
        ) -> Result<()> {
            Ok(())
        }

        fn on_repeat_item_end(
            &mut self,
            _index: usize,
            _writer: &mut dyn ResponseWriter,
        ) -> Result<()> {
            Ok(())
        }

        fn on_element_data(
            &mut self,
            _data: &[u8],
            _writer: &mut dyn ResponseWriter,
        ) -> Result<()> {
            Ok(())
        }
    }

    #[test]
    fn handler_plugin_is_send_but_does_not_require_sync() {
        fn assert_send<T: Send + ?Sized>() {}
        fn assert_plugin<T: HandlerPlugin>() {}

        assert_send::<dyn HandlerPlugin>();
        assert_plugin::<SendOnlyPlugin>();
    }

    #[test]
    fn binding_hooks_receive_raw_range_flag() {
        let mut plugin = SendOnlyPlugin::default();
        let mut writer = TestWriter;

        plugin
            .on_binding_start("trusted_html", true, &mut writer)
            .unwrap();
        plugin
            .on_binding_end("trusted_html", true, &mut writer)
            .unwrap();

        assert_eq!(plugin.binding_calls.get(), 2);
        assert_eq!(plugin.raw_binding_calls.get(), 2);
    }

    #[test]
    fn route_component_state_hook_still_fires_when_reads_route_component_state_is_false() {
        struct StaticRouteAttrPlugin;

        impl HandlerPlugin for StaticRouteAttrPlugin {
            fn push_scope(&mut self) {}
            fn pop_scope(&mut self) {}
            fn on_binding_start(
                &mut self,
                _: &str,
                _: bool,
                _: &mut dyn ResponseWriter,
            ) -> Result<()> {
                Ok(())
            }
            fn on_binding_end(
                &mut self,
                _: &str,
                _: bool,
                _: &mut dyn ResponseWriter,
            ) -> Result<()> {
                Ok(())
            }
            fn on_repeat_item_start(&mut self, _: usize, _: &mut dyn ResponseWriter) -> Result<()> {
                Ok(())
            }
            fn on_repeat_item_end(&mut self, _: usize, _: &mut dyn ResponseWriter) -> Result<()> {
                Ok(())
            }
            fn on_element_data(&mut self, _: &[u8], _: &mut dyn ResponseWriter) -> Result<()> {
                Ok(())
            }
            fn reads_route_component_state(&self) -> bool {
                false
            }
            fn write_route_component_state(
                &self,
                state: &serde_json::Value,
                writer: &mut dyn ResponseWriter,
            ) -> Result<()> {
                assert!(
                    state.is_null(),
                    "state should not be materialized when reads_route_component_state is false"
                );
                writer.write(" data-static-route=\"1\"")
            }
        }

        struct CaptureWriter(String);
        impl ResponseWriter for CaptureWriter {
            fn write(&mut self, content: &str) -> Result<()> {
                self.0.push_str(content);
                Ok(())
            }
            fn end(&mut self) -> Result<()> {
                Ok(())
            }
        }

        let plugin = StaticRouteAttrPlugin;
        let state = serde_json::json!({ "large": [1, 2, 3] });
        let mut writer = CaptureWriter(String::new());
        let cached = std::cell::OnceCell::new();
        super::dispatch_route_component_state(
            &plugin,
            (
                webui_state::StateSource::as_state_ref(&state),
                webui_state::StateSource::as_json_value(&state),
            ),
            &cached,
            &mut writer,
        )
        .expect("hook should succeed");
        assert_eq!(writer.0, " data-static-route=\"1\"");
        assert!(cached.get().is_none());
    }

    #[test]
    fn legacy_route_state_plugin_borrows_json_value_and_caches_tape_materialization() {
        struct LegacyReadingPlugin {
            calls: std::cell::Cell<usize>,
        }
        impl HandlerPlugin for LegacyReadingPlugin {
            fn push_scope(&mut self) {}
            fn pop_scope(&mut self) {}
            fn on_binding_start(
                &mut self,
                _: &str,
                _: bool,
                _: &mut dyn ResponseWriter,
            ) -> Result<()> {
                Ok(())
            }
            fn on_binding_end(
                &mut self,
                _: &str,
                _: bool,
                _: &mut dyn ResponseWriter,
            ) -> Result<()> {
                Ok(())
            }
            fn on_repeat_item_start(&mut self, _: usize, _: &mut dyn ResponseWriter) -> Result<()> {
                Ok(())
            }
            fn on_repeat_item_end(&mut self, _: usize, _: &mut dyn ResponseWriter) -> Result<()> {
                Ok(())
            }
            fn on_element_data(&mut self, _: &[u8], _: &mut dyn ResponseWriter) -> Result<()> {
                Ok(())
            }
            fn write_route_component_state(
                &self,
                state: &serde_json::Value,
                writer: &mut dyn ResponseWriter,
            ) -> Result<()> {
                self.calls.set(self.calls.get() + 1);
                let title = state.get("title").and_then(|v| v.as_str()).unwrap_or("");
                writer.write(" data-title=\"")?;
                writer.write(title)?;
                writer.write("\"")
            }
        }

        struct CaptureWriter(String);
        impl ResponseWriter for CaptureWriter {
            fn write(&mut self, content: &str) -> Result<()> {
                self.0.push_str(content);
                Ok(())
            }
            fn end(&mut self) -> Result<()> {
                Ok(())
            }
        }

        let plugin = LegacyReadingPlugin {
            calls: std::cell::Cell::new(0),
        };
        let value = serde_json::json!({ "title": "hello" });
        let cached = std::cell::OnceCell::new();
        let mut writer = CaptureWriter(String::new());
        super::dispatch_route_component_state(
            &plugin,
            (
                webui_state::StateSource::as_state_ref(&value),
                webui_state::StateSource::as_json_value(&value),
            ),
            &cached,
            &mut writer,
        )
        .expect("borrowed json value path should succeed");
        assert_eq!(writer.0, " data-title=\"hello\"");
        assert!(
            cached.get().is_none(),
            "serde_json::Value input should borrow directly without cloning into cache"
        );

        let mut tape_buf = webui_state::JsonTapeBuf::new();
        let tape = tape_buf.parse(r#"{"title":"from-tape"}"#).expect("valid");
        let tape_cache = std::cell::OnceCell::new();
        let mut tape_writer = CaptureWriter(String::new());
        super::dispatch_route_component_state(
            &plugin,
            (
                webui_state::StateSource::as_state_ref(&tape),
                webui_state::StateSource::as_json_value(&tape),
            ),
            &tape_cache,
            &mut tape_writer,
        )
        .expect("first tape call should succeed");
        let first_ptr = tape_cache.get().map(std::ptr::from_ref);
        super::dispatch_route_component_state(
            &plugin,
            (
                webui_state::StateSource::as_state_ref(&tape),
                webui_state::StateSource::as_json_value(&tape),
            ),
            &tape_cache,
            &mut tape_writer,
        )
        .expect("second tape call should reuse cached value");
        assert_eq!(tape_cache.get().map(std::ptr::from_ref), first_ptr);
        assert_eq!(
            tape_writer.0,
            " data-title=\"from-tape\" data-title=\"from-tape\""
        );
    }
}
