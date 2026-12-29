// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Zero-cost no-op stubs for optional `webui-handler` features when disabled
//! in minimal WASM builds (`handler-core`).
#![allow(dead_code)]

#[cfg(not(feature = "virtual-ssr"))]
pub(crate) mod virtual_ssr {
    use crate::{HandlerError, ResponseWriter, Result, WebUIHandler, WebUIProcessContext};
    use webui_protocol::{VirtualRepeatConfig, WebUIFragmentFor};

    pub(crate) struct VirtualForSpec<'protocol> {
        pub(crate) for_loop: &'protocol WebUIFragmentFor,
        pub(crate) config: &'protocol VirtualRepeatConfig,
        pub(crate) target: Option<usize>,
    }

    #[derive(Clone, Debug)]
    pub(crate) struct VirtualSeedV1;

    impl VirtualSeedV1 {
        #[inline]
        pub(crate) fn write_json(&self, out: &mut Vec<u8>) {
            out.extend_from_slice(b"{}");
        }
    }

    #[derive(Default)]
    pub(crate) struct VirtualSsrState {
        pub(crate) seeds: [VirtualSeedV1; 0],
    }

    impl VirtualSsrState {
        #[inline]
        pub(crate) fn trim_shadow_stack(&mut self, _depth: usize) {}

        #[inline]
        pub(crate) fn push_shadow_root(&mut self) {}

        #[inline]
        pub(crate) fn pop_shadow_root_styles(&mut self) -> Option<(bool, String)> {
            None
        }

        #[inline]
        pub(crate) fn take_light_style_rules(&mut self) -> String {
            String::new()
        }

        #[inline]
        pub(crate) fn take_seeds(&mut self) -> Vec<VirtualSeedV1> {
            Vec::new()
        }

        #[inline]
        pub(crate) fn has_seeds(&self) -> bool {
            false
        }
    }

    #[inline]
    pub(crate) fn write_virtual_ssr_style_tag(
        _writer: &mut dyn ResponseWriter,
        _nonce: Option<&str>,
        _include_base_css: bool,
        _rules: &str,
    ) -> Result<()> {
        Ok(())
    }

    impl WebUIHandler {
        pub(crate) fn process_virtual_for_loop<'protocol, 'state>(
            &self,
            spec: VirtualForSpec<'protocol>,
            _context: &mut WebUIProcessContext<'protocol, 'state, '_>,
        ) -> Result<()> {
            let _ = (&spec.for_loop, &spec.config, spec.target);
            Err(HandlerError::Rendering(
                "virtual-ssr feature is disabled in this handler-core build".to_string(),
            ))
        }
    }
}

#[cfg(not(feature = "mpa"))]
pub mod mpa {
    use crate::{ResponseWriter, Result};
    use webui_protocol::WebUIProtocol;

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub enum SpeculationAction {
        Prefetch,
        #[default]
        Prerender,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub enum SpeculationEagerness {
        Conservative,
        #[default]
        Moderate,
        Eager,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Default)]
    pub struct MpaNavigationConfig {
        pub action: SpeculationAction,
        pub eagerness: SpeculationEagerness,
        pub view_transitions: bool,
        pub exclude_patterns: Vec<String>,
    }

    #[derive(Debug, Clone, Default, PartialEq, Eq)]
    pub struct MpaRoutePatterns {
        pub allow: Vec<String>,
        pub exclude: Vec<String>,
    }

    #[must_use]
    #[inline]
    pub fn collect_mpa_route_patterns(
        _protocol: &WebUIProtocol,
        _entry_id: &str,
    ) -> MpaRoutePatterns {
        MpaRoutePatterns::default()
    }

    #[must_use]
    #[inline]
    pub fn collect_get_route_patterns(_protocol: &WebUIProtocol, _entry_id: &str) -> Vec<String> {
        Vec::new()
    }

    #[inline]
    pub fn write_mpa_head_tags(
        _writer: &mut dyn ResponseWriter,
        _patterns: &[String],
        _config: &MpaNavigationConfig,
        _nonce: Option<&str>,
    ) -> Result<()> {
        Ok(())
    }

    #[inline]
    pub fn write_mpa_head_tags_with_excludes(
        _writer: &mut dyn ResponseWriter,
        _patterns: &[String],
        _auto_excludes: &[String],
        _config: &MpaNavigationConfig,
        _nonce: Option<&str>,
    ) -> Result<()> {
        Ok(())
    }

    #[must_use]
    #[inline]
    pub fn render_mpa_head_tags(
        _patterns: &[String],
        _config: &MpaNavigationConfig,
        _nonce: Option<&str>,
    ) -> String {
        String::new()
    }
}

#[cfg(not(feature = "lazy-regions"))]
pub(crate) mod lazy {
    use crate::{route_matcher, ResolvedRenderFragmentIndex, Result};
    use std::collections::{HashMap, HashSet};
    use std::sync::Arc;
    use webui_protocol::WebUIProtocol;
    use webui_state::StateRef;

    pub(crate) type LazySelection<'a> = HashSet<&'a str>;

    pub(crate) struct LazyIndex;

    impl LazyIndex {
        #[inline]
        pub(crate) fn new(
            _protocol: &WebUIProtocol,
            _fragment_ids: &[Arc<str>],
            _fragment_slots: &HashMap<Arc<str>, u32>,
        ) -> Option<Self> {
            None
        }

        #[inline]
        pub(crate) fn relevant(&self, _slot: usize, _streaming: bool) -> bool {
            false
        }
    }

    #[allow(dead_code)]
    pub(crate) struct SelectionInput<'protocol, 'state, 'index> {
        pub(crate) protocol: &'protocol WebUIProtocol,
        pub(crate) render: &'index ResolvedRenderFragmentIndex<'protocol>,
        pub(crate) index: &'protocol LazyIndex,
        pub(crate) state: StateRef<'state>,
        pub(crate) entry: &'protocol str,
        pub(crate) request_path: &'protocol str,
        pub(crate) routes: &'protocol route_matcher::CompiledRouteIndex,
    }

    #[inline]
    pub(crate) fn select<'protocol>(
        _input: SelectionInput<'protocol, '_, '_>,
    ) -> Result<LazySelection<'protocol>> {
        Ok(HashSet::new())
    }
}

#[cfg(not(feature = "hydration-reads"))]
pub(crate) mod hydration_reads {
    use crate::{KeyView, ResponseWriter, Result};
    use std::collections::HashSet;
    use webui_protocol::{HydrationReadField, WebUIProtocol};
    use webui_state::StateRef;

    #[inline]
    pub(crate) fn compact_string_length(_byte_len: usize) -> bool {
        false
    }

    pub(crate) struct ReadSelection<'a>(std::marker::PhantomData<&'a ()>);

    pub(crate) struct EventPaths<'a> {
        pub(crate) paths: Vec<&'a [HydrationReadField]>,
        pub(crate) compact_lengths: bool,
    }

    #[derive(Clone, Debug)]
    pub(crate) struct FrozenEventRoot {
        pub(crate) key: Box<str>,
        pub(crate) paths: Box<[Box<[HydrationReadField]>]>,
        pub(crate) compact_lengths: bool,
    }

    impl FrozenEventRoot {
        #[inline]
        pub(crate) fn is_whole(&self) -> bool {
            let _ = (&self.paths, self.compact_lengths);
            true
        }
    }

    impl<'a> ReadSelection<'a> {
        #[inline]
        pub(crate) fn contains(&self, _key: &str) -> bool {
            false
        }

        #[inline]
        pub(crate) fn is_empty(&self) -> bool {
            true
        }

        #[inline]
        pub(crate) fn root_keys(&self) -> impl Iterator<Item = &'a str> + '_ {
            std::iter::empty()
        }

        #[inline]
        pub(crate) fn retain_roots(&mut self, _keep: impl FnMut(&str) -> bool) {}

        #[inline]
        pub(crate) fn paths_for(&self, _key: &str) -> Result<Option<EventPaths<'a>>> {
            Ok(None)
        }

        #[inline]
        pub(crate) fn into_frozen(self) -> Result<Box<[FrozenEventRoot]>> {
            Ok(Box::new([]))
        }

        #[inline]
        pub(crate) fn write(
            &self,
            writer: &mut dyn ResponseWriter,
            _scratch: &mut Vec<u8>,
            _state: StateRef<'_>,
            _whole: KeyView<'_>,
        ) -> Result<()> {
            writer.write("{}")
        }
    }

    #[inline]
    pub(crate) fn select<'a, 'b>(
        _protocol: &'a WebUIProtocol,
        _tags: impl IntoIterator<Item = &'b str>,
        _whole: KeyView<'_>,
        _streaming: bool,
    ) -> Result<Option<ReadSelection<'a>>> {
        Ok(None)
    }

    #[inline]
    pub(crate) fn select_with_lazy<'a, 'b>(
        _protocol: &'a WebUIProtocol,
        _tags: impl IntoIterator<Item = &'b str>,
        _whole: KeyView<'_>,
        _active_lazy: Option<HashSet<&'a str>>,
    ) -> Result<Option<ReadSelection<'a>>> {
        Ok(None)
    }

    #[inline]
    pub(crate) fn select_checked<'a, 'b>(
        _protocol: &'a WebUIProtocol,
        _tags: impl IntoIterator<Item = &'b str>,
        _whole: KeyView<'_>,
        _streaming: bool,
        _check: impl FnMut(usize) -> Result<()>,
    ) -> Result<Option<ReadSelection<'a>>> {
        Ok(None)
    }

    #[inline]
    pub(crate) fn has_narrow_roots<'a, 'b>(
        _protocol: &'a WebUIProtocol,
        _tags: impl IntoIterator<Item = &'b str>,
        _whole: KeyView<'_>,
    ) -> bool {
        false
    }
}
