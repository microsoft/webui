// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Zero-cost no-op stubs for optional `webui-handler` features when disabled
//! in minimal WASM builds (`handler-core`).
#![allow(dead_code)]

pub(crate) mod virtual_ssr {
    use crate::{HandlerError, ResponseWriter, Result, WebUIHandler, WebUIProcessContext};
    use webui_protocol::compact::{CompactForLoop, CompactVirtualConfig};

    pub(crate) struct VirtualForSpec<'protocol> {
        pub(crate) for_loop: CompactForLoop,
        pub(crate) config: &'protocol CompactVirtualConfig,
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
            let _ = (spec.for_loop, spec.config);
            Err(HandlerError::Rendering(
                "virtual-ssr feature is disabled in this handler-core build".to_string(),
            ))
        }
    }
}

pub mod mpa {
    use crate::{HandlerError, ResponseWriter, Result};
    use webui_protocol::{CompactProtocol, FragId};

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
    pub(crate) fn collect_mpa_route_patterns_from_directory(
        _directory: &crate::shards::planner::ShardDirectory,
        _catalog: &CompactProtocol,
        _entry_id: &str,
    ) -> MpaRoutePatterns {
        MpaRoutePatterns::default()
    }

    #[must_use]
    #[inline]
    pub(crate) fn collect_mpa_route_patterns_compact(
        _protocol: &CompactProtocol,
        _entry_slot: FragId,
    ) -> MpaRoutePatterns {
        MpaRoutePatterns::default()
    }

    #[cfg(feature = "compiler-ir")]
    #[must_use]
    #[inline]
    pub fn collect_mpa_route_patterns(
        _protocol: &webui_protocol::WebUIProtocol,
        _entry_id: &str,
    ) -> MpaRoutePatterns {
        MpaRoutePatterns::default()
    }

    #[cfg(feature = "compiler-ir")]
    #[must_use]
    #[inline]
    pub fn collect_get_route_patterns(
        _protocol: &webui_protocol::WebUIProtocol,
        _entry_id: &str,
    ) -> Vec<String> {
        Vec::new()
    }

    #[inline]
    pub fn write_mpa_head_tags(
        _writer: &mut dyn ResponseWriter,
        _patterns: &[String],
        _config: &MpaNavigationConfig,
        _nonce: Option<&str>,
    ) -> Result<()> {
        Err(HandlerError::Rendering(
            "mpa feature is disabled in this handler-core build".to_string(),
        ))
    }

    #[inline]
    pub fn write_mpa_head_tags_with_excludes(
        _writer: &mut dyn ResponseWriter,
        _patterns: &[String],
        _auto_excludes: &[String],
        _config: &MpaNavigationConfig,
        _nonce: Option<&str>,
    ) -> Result<()> {
        Err(HandlerError::Rendering(
            "mpa feature is disabled in this handler-core build".to_string(),
        ))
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

pub(crate) mod lazy {
    use crate::{route_matcher, Result};
    use std::collections::HashSet;
    use webui_protocol::CompactProtocol;
    use webui_state::StateRef;

    pub(crate) const HAS_LAZY: u8 = 1 << 0;
    pub(crate) const HAS_OUTLET: u8 = 1 << 1;

    pub(crate) type LazySelection<'a> = HashSet<&'a str>;

    pub(crate) struct LazyIndex;

    impl LazyIndex {
        #[inline]
        pub(crate) fn new(_protocol: &CompactProtocol) -> Option<Self> {
            None
        }

        #[inline]
        pub(crate) fn from_flags_only(_flags: &[u8]) -> Self {
            Self
        }

        #[inline]
        pub(crate) fn relevant(&self, _slot: usize, _streaming: bool) -> bool {
            false
        }
    }

    #[allow(dead_code)]
    pub(crate) struct SelectionInput<'protocol, 'state> {
        pub(crate) protocol: &'protocol CompactProtocol,
        pub(crate) resident: Option<&'protocol crate::shards::store::ResidentSnapshot>,
        pub(crate) index: &'protocol LazyIndex,
        pub(crate) state: StateRef<'state>,
        pub(crate) locale_pack: Option<&'state crate::PreparedLocalePack>,
        pub(crate) entry: &'protocol str,
        pub(crate) request_path: &'protocol str,
        pub(crate) routes: &'protocol route_matcher::CompiledRouteIndex,
    }

    #[inline]
    pub(crate) fn select<'protocol>(
        _input: SelectionInput<'protocol, '_>,
    ) -> Result<LazySelection<'protocol>> {
        Ok(HashSet::new())
    }
}

pub(crate) mod hydration_reads {
    use crate::{KeyView, ResponseWriter, Result};
    use std::collections::HashSet;
    use webui_protocol::compact::CompactReadField;
    use webui_protocol::CompactProtocol;
    use webui_state::StateRef;

    pub(crate) trait ReadFieldView {
        fn key<'a>(&'a self, protocol: Option<&'a CompactProtocol>) -> &'a str;
        fn array_index(&self) -> Option<u32>;
    }

    impl ReadFieldView for CompactReadField {
        #[inline]
        fn key<'a>(&'a self, protocol: Option<&'a CompactProtocol>) -> &'a str {
            protocol.map_or("", |p| p.str(self.key))
        }

        #[inline]
        fn array_index(&self) -> Option<u32> {
            (self.array_index != u32::MAX).then_some(self.array_index)
        }
    }

    #[inline]
    pub(crate) fn compact_string_length(_byte_len: usize) -> bool {
        false
    }

    pub(crate) struct ReadSelection<'a> {
        pub(crate) protocol: &'a CompactProtocol,
    }

    pub(crate) struct EventPaths<'a> {
        pub(crate) paths: Vec<&'a [CompactReadField]>,
        pub(crate) compact_lengths: bool,
    }

    #[derive(Clone, Debug)]
    pub(crate) struct FrozenEventRoot {
        pub(crate) key: Box<str>,
        pub(crate) paths: Box<[Box<[CompactReadField]>]>,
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
        _protocol: &'a CompactProtocol,
        _tags: impl IntoIterator<Item = &'b str>,
        _whole: KeyView<'_>,
        _streaming: bool,
    ) -> Result<Option<ReadSelection<'a>>> {
        Ok(None)
    }

    #[inline]
    pub(crate) fn select_with_lazy<'a, 'b>(
        _protocol: &'a CompactProtocol,
        _tags: impl IntoIterator<Item = &'b str>,
        _whole: KeyView<'_>,
        _active_lazy: Option<HashSet<&'a str>>,
    ) -> Result<Option<ReadSelection<'a>>> {
        Ok(None)
    }

    #[inline]
    pub(crate) fn select_checked<'a, 'b>(
        _protocol: &'a CompactProtocol,
        _tags: impl IntoIterator<Item = &'b str>,
        _whole: KeyView<'_>,
        _streaming: bool,
        _check: impl FnMut(usize) -> Result<()>,
    ) -> Result<Option<ReadSelection<'a>>> {
        Ok(None)
    }

    #[inline]
    pub(crate) fn has_narrow_roots<'a, 'b>(
        _protocol: &'a CompactProtocol,
        _tags: impl IntoIterator<Item = &'b str>,
        _whole: KeyView<'_>,
    ) -> bool {
        false
    }
}
