// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use super::{
    contains_noscript_tag, CompiledRepeat, LazyDefinition, MarkupNamespace, ParsedForBlock,
    RootScope, SectionCompileContext, TemplateSectionMeta, TemplateSource, MARKUP_NAMESPACE_COUNT,
};
use crate::scoped_visits::ScopedVisits;
use crate::{NamedForLoops, Result};

pub(super) fn visit_scope<'a>(
    visits: &mut ScopedVisits<'a, *const TemplateSectionMeta>,
    block: &TemplateSectionMeta,
    scopes: &[RootScope<'a>],
    scope: Option<usize>,
) -> bool {
    let mut current = scope;
    visits.insert(
        // Metadata stays immutably borrowed throughout analysis, so its address
        // identifies the block without enlarging ordinary traversal frames.
        std::ptr::from_ref(block),
        std::iter::from_fn(|| {
            let frame = &scopes[current?];
            current = frame.parent;
            Some(frame.name)
        }),
    )
}

#[derive(Default)]
pub(super) struct CompileBlocks<'a> {
    pub(super) blocks: Vec<TemplateSectionMeta>,
    pub(super) lazy: Vec<LazyDefinition>,
    named: Vec<NamedBlock<'a>>,
    validation: NamedForLoops,
    specializing: bool,
}

pub(super) struct RepeatSite {
    pub(super) block_index: usize,
    pub(super) named_id: Option<usize>,
    pub(super) compile_body: bool,
}

struct NamedBlock<'a> {
    id: String,
    primary_block_index: usize,
    key_path: Option<String>,
    body: Option<TemplateSource<'a>>,
    def_namespace: MarkupNamespace,
    def_preserve_whitespace: bool,
    variants: [[Option<usize>; 2]; MARKUP_NAMESPACE_COUNT],
    used_namespaces: u8,
    used_preserve_whitespace: u8,
}

impl<'a> CompileBlocks<'a> {
    pub(super) fn has_named_repeats(&self) -> bool {
        !self.named.is_empty()
    }

    #[inline]
    pub(super) fn reserve(&mut self) -> usize {
        let index = self.blocks.len();
        self.blocks.push(TemplateSectionMeta::default());
        index
    }

    #[inline]
    pub(super) fn repeat_site(
        &mut self,
        component: &str,
        repeat: &ParsedForBlock<'a>,
        context: SectionCompileContext,
    ) -> Result<RepeatSite> {
        let Some(id) = &repeat.id else {
            return Ok(RepeatSite {
                block_index: self.reserve(),
                named_id: None,
                compile_body: repeat.definition,
            });
        };
        if self.specializing {
            return Ok(self.specialized_repeat_site(repeat, id, context));
        }
        self.named_repeat_site(component, repeat, id, context)
    }

    fn specialized_repeat_site(
        &mut self,
        repeat: &ParsedForBlock<'a>,
        id: &str,
        context: SectionCompileContext,
    ) -> RepeatSite {
        if let Some((named_id, named)) = self
            .named
            .iter_mut()
            .enumerate()
            .find(|(_, named)| named.id == id)
        {
            named.used_namespaces |= context.initial_namespace.bit();
            named.used_preserve_whitespace |= 1u8 << u8::from(context.preserve_whitespace);
            let block_index = named.variants[context.initial_namespace.index()]
                [usize::from(context.preserve_whitespace)]
            .unwrap_or(named.primary_block_index);
            return RepeatSite {
                block_index,
                named_id: Some(named_id),
                compile_body: false,
            };
        }
        RepeatSite {
            block_index: self.reserve(),
            named_id: None,
            compile_body: repeat.definition,
        }
    }

    fn named_repeat_site(
        &mut self,
        component: &str,
        repeat: &ParsedForBlock<'a>,
        id: &str,
        context: SectionCompileContext,
    ) -> Result<RepeatSite> {
        let namespace = context.initial_namespace;
        let preserve_whitespace = context.preserve_whitespace;
        self.validation
            .register(
                component,
                id,
                &repeat.item_var,
                (repeat.definition, repeat.offset),
            )
            .map_err(|error| {
                let source = super::TemplateSource {
                    source: repeat.body.source,
                    range: repeat.offset..repeat.offset,
                    repeat_keys: Vec::new(),
                    sticky_offsets: Vec::new(),
                    in_for: false,
                    trim_boundary_formatting: false,
                };
                source.locate_error(error)
            })?;
        let ns_bit = namespace.bit();
        let ws_bit = 1u8 << u8::from(preserve_whitespace);
        if let Some((named_id, named)) = self
            .named
            .iter_mut()
            .enumerate()
            .find(|(_, named)| named.id == id)
        {
            named.used_namespaces |= ns_bit;
            named.used_preserve_whitespace |= ws_bit;
            if repeat.definition {
                named.key_path.clone_from(&repeat.key_path);
                named.body = Some(repeat.body.clone());
                named.def_namespace = namespace;
                named.def_preserve_whitespace = preserve_whitespace;
                named.variants[namespace.index()][usize::from(preserve_whitespace)] =
                    Some(named.primary_block_index);
            }
            return Ok(RepeatSite {
                block_index: named.primary_block_index,
                named_id: Some(named_id),
                compile_body: repeat.definition,
            });
        }
        let block_index = self.reserve();
        let named_id = self.named.len();
        let mut variants = [[None; 2]; MARKUP_NAMESPACE_COUNT];
        let body = if repeat.definition {
            variants[namespace.index()][usize::from(preserve_whitespace)] = Some(block_index);
            Some(repeat.body.clone())
        } else {
            None
        };
        self.named.push(NamedBlock {
            id: id.to_owned(),
            primary_block_index: block_index,
            key_path: repeat.key_path.clone(),
            body,
            def_namespace: namespace,
            def_preserve_whitespace: preserve_whitespace,
            variants,
            used_namespaces: ns_bit,
            used_preserve_whitespace: ws_bit,
        });
        Ok(RepeatSite {
            block_index,
            named_id: Some(named_id),
            compile_body: repeat.definition,
        })
    }

    pub(super) fn resolve(
        &mut self,
        component: &str,
        source: &str,
        root: &mut TemplateSectionMeta,
    ) -> Result<()> {
        if self.named.is_empty() {
            return Ok(());
        }
        self.validation.validate(component, source)?;
        self.specialize_variants(component, root)?;
        inherit_keys(&mut root.repeats, &self.named);
        for block in &mut self.blocks {
            inherit_keys(&mut block.repeats, &self.named);
        }
        Ok(())
    }

    fn specialize_variants(
        &mut self,
        component: &str,
        root: &mut TemplateSectionMeta,
    ) -> Result<()> {
        let has_cross_namespace = self
            .named
            .iter()
            .any(|named| named.used_namespaces != named.def_namespace.bit());
        let has_cross_whitespace = self.named.iter().any(|named| {
            named.used_preserve_whitespace != (1u8 << u8::from(named.def_preserve_whitespace))
        });
        if !has_cross_namespace && !has_cross_whitespace {
            return Ok(());
        }

        let ns_sensitive = if has_cross_namespace {
            self.compute_sensitivity(|body| contains_noscript_tag(body.html()))
        } else {
            vec![false; self.named.len()]
        };
        let ws_sensitive = if has_cross_whitespace {
            self.compute_sensitivity(|body| body.html().bytes().any(|b| b == b'\n' || b == b'\r'))
        } else {
            vec![false; self.named.len()]
        };
        if !ns_sensitive.iter().any(|&flag| flag) && !ws_sensitive.iter().any(|&flag| flag) {
            return Ok(());
        }

        self.specializing = true;
        let result =
            self.rewrite_specialized_repeats(component, root, &ns_sensitive, &ws_sensitive);
        self.specializing = false;
        result
    }

    fn compute_sensitivity(&self, predicate: impl Fn(&TemplateSource<'a>) -> bool) -> Vec<bool> {
        let count = self.named.len();
        let mut sensitive: Vec<bool> = self
            .named
            .iter()
            .map(|named| named.body.as_ref().is_some_and(&predicate))
            .collect();
        let mut calls: Vec<Vec<usize>> = Vec::with_capacity(count);
        for (idx, named) in self.named.iter().enumerate() {
            let mut callees = Vec::new();
            if !sensitive[idx] {
                collect_named_callees(named.primary_block_index, &self.blocks, &mut callees);
            }
            calls.push(callees);
        }
        loop {
            let mut changed = false;
            for i in 0..count {
                if !sensitive[i] && calls[i].iter().any(|&callee| sensitive[callee]) {
                    sensitive[i] = true;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        sensitive
    }

    fn rewrite_specialized_repeats(
        &mut self,
        component: &str,
        root: &mut TemplateSectionMeta,
        ns_sensitive: &[bool],
        ws_sensitive: &[bool],
    ) -> Result<()> {
        // Materialize variants in canonical `named_id` (first-encounter) order so
        // nested `<if lazy>` ordinals match `HtmlParser::build_missing_named_for_ws_variants`
        // regardless of callsite ordering.
        let mut idx = 0usize;
        while idx < self.named.len() {
            let mut built_any = false;
            let used_ns = self.named[idx].used_namespaces;
            let used_ws = self.named[idx].used_preserve_whitespace;
            let def_ns = self.named[idx].def_namespace;
            let def_ws = self.named[idx].def_preserve_whitespace;
            for ns in [
                MarkupNamespace::Html,
                MarkupNamespace::Svg,
                MarkupNamespace::MathMl,
            ] {
                if (used_ns & ns.bit()) == 0 {
                    continue;
                }
                let target_ns = if ns_sensitive[idx] { ns } else { def_ns };
                for preserve_ws in [false, true] {
                    if (used_ws & (1u8 << u8::from(preserve_ws))) == 0 {
                        continue;
                    }
                    let target_ws = if ws_sensitive[idx] {
                        preserve_ws
                    } else {
                        def_ws
                    };
                    if target_ns != def_ns || target_ws != def_ws {
                        let ws_idx = usize::from(target_ws);
                        if self.named[idx].variants[target_ns.index()][ws_idx].is_none() {
                            self.ensure_variant(component, idx, target_ns, target_ws)?;
                            built_any = true;
                        }
                    }
                }
            }
            if built_any {
                idx = 0;
            } else {
                idx += 1;
            }
        }

        for repeat in &mut root.repeats {
            if let Some(named_id) = repeat.named_id {
                let target_ns = if ns_sensitive[named_id] {
                    repeat.callsite_namespace
                } else {
                    self.named[named_id].def_namespace
                };
                let target_ws = if ws_sensitive[named_id] {
                    repeat.callsite_preserve_whitespace
                } else {
                    self.named[named_id].def_preserve_whitespace
                };
                if target_ns != self.named[named_id].def_namespace
                    || target_ws != self.named[named_id].def_preserve_whitespace
                {
                    repeat.block_index =
                        self.ensure_variant(component, named_id, target_ns, target_ws)?;
                }
            }
        }
        let mut block_idx = 0;
        while block_idx < self.blocks.len() {
            let repeat_count = self.blocks[block_idx].repeats.len();
            for repeat_pos in 0..repeat_count {
                let (named_id, namespace, preserve_ws) = {
                    let repeat = &self.blocks[block_idx].repeats[repeat_pos];
                    (
                        repeat.named_id,
                        repeat.callsite_namespace,
                        repeat.callsite_preserve_whitespace,
                    )
                };
                if let Some(named_id) = named_id {
                    let target_ns = if ns_sensitive[named_id] {
                        namespace
                    } else {
                        self.named[named_id].def_namespace
                    };
                    let target_ws = if ws_sensitive[named_id] {
                        preserve_ws
                    } else {
                        self.named[named_id].def_preserve_whitespace
                    };
                    if target_ns != self.named[named_id].def_namespace
                        || target_ws != self.named[named_id].def_preserve_whitespace
                    {
                        let variant =
                            self.ensure_variant(component, named_id, target_ns, target_ws)?;
                        self.blocks[block_idx].repeats[repeat_pos].block_index = variant;
                    }
                }
            }
            block_idx += 1;
        }
        Ok(())
    }

    fn ensure_variant(
        &mut self,
        component: &str,
        named_id: usize,
        namespace: MarkupNamespace,
        preserve_whitespace: bool,
    ) -> Result<usize> {
        let ws_idx = usize::from(preserve_whitespace);
        if let Some(existing) = self.named[named_id].variants[namespace.index()][ws_idx] {
            return Ok(existing);
        }
        let Some(body) = self.named[named_id].body.clone() else {
            return Ok(self.named[named_id].primary_block_index);
        };
        let block_index = self.reserve();
        self.named[named_id].variants[namespace.index()][ws_idx] = Some(block_index);
        let block = super::compile_section(
            component,
            body,
            self,
            SectionCompileContext {
                initial_namespace: namespace,
                in_inert_template: false,
                preserve_whitespace,
            },
        )?;
        self.blocks[block_index] = block;
        Ok(block_index)
    }
}

fn collect_named_callees(
    root_block_index: usize,
    blocks: &[TemplateSectionMeta],
    out: &mut Vec<usize>,
) {
    let mut stack = vec![root_block_index];
    while let Some(index) = stack.pop() {
        let Some(section) = blocks.get(index) else {
            continue;
        };
        for &(_, child_block) in &section.conditionals {
            stack.push(child_block);
        }
        for repeat in &section.repeats {
            if let Some(named_id) = repeat.named_id {
                if !out.contains(&named_id) {
                    out.push(named_id);
                }
            } else {
                stack.push(repeat.block_index);
            }
        }
    }
}

fn inherit_keys(repeats: &mut [CompiledRepeat], named: &[NamedBlock<'_>]) {
    for repeat in repeats {
        if let Some(named_id) = repeat.named_id {
            repeat.key_path.clone_from(&named[named_id].key_path);
        }
    }
}

pub(super) fn is_ancestor_block(
    block_index: usize,
    scopes: &[RootScope<'_>],
    scope: Option<usize>,
) -> bool {
    let mut current = scope;
    while let Some(index) = current {
        let Some(frame) = scopes.get(index) else {
            return false;
        };
        if frame.block_index == block_index {
            // A cycle adds only item scopes, so it cannot reveal a new free root.
            // Other callsites are deduplicated separately by their scope sets.
            return true;
        }
        current = frame.parent;
    }
    false
}

#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods)]

    use super::super::{
        collect_template_build_metadata, compile_to_metadata, condition_plan,
        generate_compiled_template, RootScope,
    };
    use super::{visit_scope, ScopedVisits};
    use crate::diagnostic::codes;
    use crate::ParserError;

    #[test]
    fn equivalent_scope_sets_ignore_order_shadowing_and_callsite_identity() {
        let first = super::TemplateSectionMeta::default();
        let second = super::TemplateSectionMeta::default();
        let scopes = [
            RootScope {
                name: "a",
                block_index: 0,
                parent: None,
            },
            RootScope {
                name: "b",
                block_index: 1,
                parent: Some(0),
            },
            RootScope {
                name: "b",
                block_index: 2,
                parent: None,
            },
            RootScope {
                name: "a",
                block_index: 3,
                parent: Some(2),
            },
            RootScope {
                name: "a",
                block_index: 4,
                parent: Some(3),
            },
        ];
        let mut visits = ScopedVisits::default();
        assert!(visit_scope(&mut visits, &first, &scopes, Some(1)));
        assert!(!visit_scope(&mut visits, &first, &scopes, Some(3)));
        assert!(!visit_scope(&mut visits, &first, &scopes, Some(4)));
        assert!(visit_scope(&mut visits, &first, &scopes, Some(0)));
        assert!(visit_scope(&mut visits, &second, &scopes, Some(1)));
        assert!(visit_scope(&mut visits, &first, &scopes, None));
    }

    #[test]
    fn shared_diamond_paths_retain_only_linear_scope_frames() {
        use std::fmt::Write;

        const COUNT: usize = 12;
        let mut source = String::with_capacity(COUNT * 150);
        for index in 0..COUNT {
            write!(source, r#"<for id="b{index}" each="item in items">"#).unwrap();
            if index + 1 < COUNT {
                let next = index + 1;
                write!(source, r#"<for id="b{next}" each="item in item.children"/><for id="b{next}" each="item in item.children"/>"#).unwrap();
            } else {
                source.push_str("<b>{{item.name}} {{title}}</b>");
            }
            source.push_str("</for>");
        }
        let meta = compile_to_metadata("test-tree", source.as_str().into(), Vec::new()).unwrap();
        assert_eq!(meta.blocks.len(), COUNT);
        let metadata = collect_template_build_metadata(&meta);
        assert_eq!(metadata.roots, ["items", "title"]);
        assert_eq!(metadata.scope_count, COUNT + 2 * (COUNT - 1));
    }

    #[test]
    fn shared_repeat_events_retain_each_callsite_collection() {
        let meta = compile_to_metadata(
            "shared-events",
            concat!(
                r#"<for id="projects" each="project in first.projects">"#,
                r#"<if condition="enabled"><button @click="{open(project.id)}">Open</button></if>"#,
                "</for>",
                r#"<for id="projects" each="project in second.projects"/>"#,
            )
            .into(),
            Vec::new(),
        )
        .unwrap();
        let plan = super::super::hydration_reads::compile("shared-events", &meta)
            .unwrap()
            .plan;
        let roots: Vec<_> = plan
            .roots
            .iter()
            .filter(|root| root.reaches_event)
            .map(|root| root.key.as_str())
            .collect();
        assert_eq!(roots, ["first", "second"]);
    }

    #[test]
    fn equivalent_visits_preserve_first_processed_root_order() {
        let source = r#"<for id="a" each="item in first"><if condition="item.visible"><b>{{alpha}}</b></if></for><for each="item in middle"><b>{{middleRoot}}</b></for><for id="a" each="item in last"/>"#;
        let meta = compile_to_metadata("test-tree", source.into(), Vec::new()).unwrap();
        assert_eq!(
            collect_template_build_metadata(&meta).roots,
            ["first", "middle", "last", "alpha", "middleRoot"]
        );
    }

    #[test]
    fn shared_body_keeps_roots_visible_in_different_scope_sets() {
        // Both scopes have the same size and bind the same immediate item.
        // Neither scope is a subset of the other.
        let source = r#"<for each="left in lefts"><for id="shared" each="item in left.items"><if condition="item.visible"><p title="{{left.label}}">{{right.label}} {{item.name}}</p></if></for></for><for each="right in rights"><for id="shared" each="item in right.items"/></for>"#;
        let meta = compile_to_metadata("test-tree", source.into(), Vec::new()).unwrap();
        let mut roots = collect_template_build_metadata(&meta).roots;
        roots.sort();
        assert_eq!(roots, ["left", "lefts", "right", "rights"]);
    }

    #[test]
    fn self_reference_reuses_one_body_and_normalizes_condition_braces() {
        let source = r#"<for id="tree-item" each="child in items"><li>{{child.name}}</li><if condition="{{child.children}}"><ul><for id="tree-item" each="child in child.children" /></ul></if></for>"#;
        let meta = compile_to_metadata("test-tree", source.into(), Vec::new()).unwrap();
        assert_eq!(meta.blocks.len(), 2);
        assert_eq!(meta.root.repeats[0].block_index, 0);
        assert_eq!(meta.root.repeats[0].collection, "items");
        assert_eq!(meta.root.repeats[0].item_var, "child");
        assert_eq!(meta.blocks[1].repeats[0].block_index, 0);
        assert_eq!(meta.blocks[1].repeats[0].collection, "child.children");
        let metadata = collect_template_build_metadata(&meta);
        assert_eq!(metadata.roots, ["items"]);
        let mut path_table = crate::plugin::webui::reactive_plan::PathTable::default();
        let mut condition = String::new();
        condition_plan::emit(
            &meta.blocks[0].conditionals[0].0,
            &mut path_table,
            &mut condition,
        );
        assert_eq!(condition, r#"[[0],[0]]"#);
        let mut p = String::new();
        path_table.emit(&mut p);
        assert_eq!(p, r#","p":[["child","children"]]"#);
        assert!(!condition.contains(r#"{{child.children}}"#));
    }

    #[test]
    fn forward_references_inherit_definition_keys_without_copying_blocks() {
        let source = r#"<for id="node" each="item in first"/><for id="node" each="item in second"><span key="{{item.id}}">{{item.name}}</span><for id="node" each="item in item.children"/></for>"#;
        let meta = compile_to_metadata("test-tree", source.into(), Vec::new()).unwrap();
        assert_eq!(meta.blocks.len(), 1);
        assert_eq!(meta.root.repeats.len(), 2);
        for repeat in meta.root.repeats.iter().chain(&meta.blocks[0].repeats) {
            assert_eq!(repeat.block_index, 0);
            assert_eq!(repeat.key_path.as_deref(), Some("id"));
        }
        assert!(!meta.blocks[0].html.contains("key="));
        assert_eq!(
            collect_template_build_metadata(&meta).roots,
            ["first", "second"]
        );

        // Forward references also inherit `key` authored directly on `<for id="...">`.
        let direct = r#"<for id="node" each="item in first"/><for id="node" each="item in second" key="{{item.id}}"><span>{{item.meta.name}}</span><for id="node" each="item in item.children"/></for>"#;
        let direct_json = generate_compiled_template("test-tree-key", direct).unwrap();
        assert!(direct_json.contains(r#""fs":3"#), "{direct_json}");
        let direct_meta = compile_to_metadata("test-tree-key", direct.into(), Vec::new()).unwrap();
        for repeat in direct_meta
            .root
            .repeats
            .iter()
            .chain(&direct_meta.blocks[0].repeats)
        {
            assert_eq!(repeat.key_path.as_deref(), Some("id"));
        }
    }

    #[test]
    fn mutual_references_are_finite_and_collect_roots_in_every_callsite_scope() {
        let source = r#"<for each="outside in groups"><for id="a" each="node in outside.nodes"><span>{{outside.label}} {{title}} {{node.name}}</span><for id="b" each="node in node.children"/></for></for><for id="a" each="node in roots"/><for id="b" each="node in extras"><button @click="{select(node.id)}">{{footer}}</button><for id="a" each="node in node.children"/></for>"#;
        let meta = compile_to_metadata("test-tree", source.into(), Vec::new()).unwrap();
        assert_eq!(meta.blocks.len(), 3);
        assert_eq!(meta.blocks[1].repeats[0].block_index, 2);
        assert_eq!(meta.blocks[2].repeats[0].block_index, 1);
        let metadata = collect_template_build_metadata(&meta);
        let mut roots = metadata.roots;
        roots.sort();
        assert_eq!(
            roots,
            ["extras", "footer", "groups", "outside", "roots", "title"]
        );
        assert!(metadata.has_events);
    }

    #[test]
    fn item_scopes_are_restored_for_siblings_after_recursive_blocks() {
        let source = r#"<for id="node" each="item in items"><span>{{item.name}}</span><for id="node" each="item in item.children"/></for><p>{{item.name}}</p>"#;
        let meta = compile_to_metadata("test-tree", source.into(), Vec::new()).unwrap();
        let mut roots = collect_template_build_metadata(&meta).roots;
        roots.sort();
        assert_eq!(roots, ["item", "items"]);
    }

    #[test]
    fn names_are_component_local_and_ordinary_metadata_is_unchanged() {
        let ordinary =
            r#"<for each="item in items"><span key="{{item.id}}">{{item.name}}</span></for>"#;
        let named = ordinary.replace("<for each", "<for id=\"node\" each");
        let ordinary = generate_compiled_template("test-tree", ordinary).unwrap();
        let named = generate_compiled_template("test-tree", &named).unwrap();
        assert_eq!(ordinary, named);
        for tag in ["test-first", "test-second"] {
            let meta = compile_to_metadata(tag, r#"<for id="node" each="item in items"><i>{{item.name}}</i><for id="node" each="item in item.children"/></for>"#.into(), Vec::new()).unwrap();
            assert_eq!(meta.blocks.len(), 1);
            assert_eq!(meta.blocks[0].repeats[0].block_index, 0);
        }
    }

    #[test]
    fn braced_and_unbraced_conditions_emit_identical_metadata() {
        let ordinary = r#"<for each="item in items"><if condition="item.children"><span>{{item.name}}</span></if></for>"#;
        let braced = ordinary.replace(
            "condition=\"item.children\"",
            "condition=\"{{item.children}}\"",
        );
        assert_eq!(
            generate_compiled_template("test-tree", ordinary).unwrap(),
            generate_compiled_template("test-tree", &braced).unwrap()
        );
    }

    #[test]
    fn invalid_named_loops_return_shared_actionable_diagnostics() {
        for (source, code) in [
            (
                r#"<for template="node" each="item in items"><span>{{item.name}}</span></for>"#,
                codes::INVALID_FOR_ID,
            ),
            (
                r#"<for template="node" each="item in items"/>"#,
                codes::INVALID_FOR_ID,
            ),
            (
                r#"<for template each="item in items"></for>"#,
                codes::INVALID_FOR_ID,
            ),
            (
                r#"<for id="" each="item in items"/>"#,
                codes::INVALID_FOR_ID,
            ),
            (
                r#"<for id="{{name}}" each="item in items"/>"#,
                codes::INVALID_FOR_ID,
            ),
            (
                r#"<for id="node" template="node" each="item in items"/>"#,
                codes::INVALID_FOR_ID,
            ),
            (
                r#"<for id="node" each="item in items"/>"#,
                codes::UNKNOWN_FOR_ID,
            ),
            (
                r#"<for id="node" each="item in items"><i/></for><for id="node" each="item in items"><b/></for>"#,
                codes::DUPLICATE_FOR_ID,
            ),
            (
                r#"<for id="node" each="item in items"><for id="node" each="child in item.children"><b>{{child.name}}</b></for></for>"#,
                codes::DUPLICATE_FOR_ID,
            ),
            (
                r#"<for id="node" each="item in items"><i/></for><for id="node" each="child in children"/>"#,
                codes::INCOMPATIBLE_FOR_ITEM,
            ),
        ] {
            let result = compile_to_metadata("test-tree", source.into(), Vec::new());
            let Err(ParserError::Template(diagnostic)) = result else {
                panic!("expected {code}: {source}");
            };
            assert_eq!(diagnostic.error_code(), Some(code));
            assert!(diagnostic.help_text().is_some());
        }
    }

    fn assert_diagnostic_site(source: &str, code: &'static str, position: (usize, usize)) {
        let server = crate::HtmlParser::new()
            .parse("test-tree", source)
            .unwrap_err();
        let client = generate_compiled_template("test-tree", source).unwrap_err();
        for error in [server, client] {
            let ParserError::Template(diagnostic) = error else {
                panic!("expected an authoring diagnostic");
            };
            assert_eq!(diagnostic.error_code(), Some(code));
            assert_eq!(diagnostic.position_line_column(), Some(position));
            assert!(diagnostic.help_text().is_some());
        }
    }

    #[test]
    fn unresolved_named_repeats_report_the_first_source_site_deterministically() {
        let source = concat!(
            "\r\n",
            "<!-- header -->\r\n",
            "<template shadowrootmode=\"open\">\r\n",
            "  <for each=\"row in rows\">\r\n",
            "    <if condition=\"row.visible\">\r\n",
            "      <section key=\"{{row.id}}\">\r\n",
            "        <for id=\"z-first\" each=\"item in row.children\" />\r\n",
            "      </section>\r\n",
            "    </if>\r\n",
            "  </for>\r\n",
            "  <for id=\"a-later\" each=\"item in items\" />\r\n",
            "</template>\r\n",
        );
        for _ in 0..32 {
            assert_diagnostic_site(source, codes::UNKNOWN_FOR_ID, (7, 9));
        }
    }

    #[test]
    fn named_repeat_errors_preserve_sites_inside_keyed_conditional_bodies() {
        for (reference, code) in [
            (
                r#"<for id="node" each="item in item.children"><b>duplicate</b></for>"#,
                codes::DUPLICATE_FOR_ID,
            ),
            (
                r#"<for id="node" each="child in item.children" />"#,
                codes::INCOMPATIBLE_FOR_ITEM,
            ),
            (
                r#"<for id="" each="item in item.children" />"#,
                codes::INVALID_FOR_ID,
            ),
        ] {
            let source = format!(
                "\n<template shadowrootmode=\"open\">\n  <for id=\"node\" each=\"item in items\">\n    <if condition=\"item.visible\">\n      <section key=\"{{{{item.id}}}}\">\n        {reference}\n      </section>\n    </if>\n  </for>\n</template>"
            );
            assert_diagnostic_site(&source, code, (6, 9));
        }
    }

    #[test]
    fn named_repeat_error_columns_are_not_shifted_by_unicode_or_stripped_keys() {
        let source = concat!(
            "\n<for id=\"node\" each=\"item in items\"><p key=\"{{item.id}}\">",
            "\u{00e9}</p><for id=\"node\" each=\"child in item.children\" /></for>"
        );
        assert_diagnostic_site(source, codes::INCOMPATIBLE_FOR_ITEM, (2, 63));
    }

    #[test]
    fn named_repeat_without_noscript_shares_one_block_across_html_and_svg() {
        let source = concat!(
            r#"<svg><for id="shared-link" each="link in svgLinks" /></svg>"#,
            r#"<div><for id="shared-link" each="link in htmlLinks"><a key="{{link.id}}" href="{{link.href}}">{{link.label}}</a></for></div>"#,
        );
        let meta = compile_to_metadata("shared-plain", source.into(), Vec::new()).unwrap();
        assert_eq!(meta.blocks.len(), 1);
        assert_eq!(meta.root.repeats.len(), 2);
        assert_eq!(meta.root.repeats[0].block_index, 0);
        assert_eq!(meta.root.repeats[1].block_index, 0);
        assert_eq!(meta.root.repeats[0].key_path.as_deref(), Some("id"));
        assert_eq!(meta.root.repeats[1].key_path.as_deref(), Some("id"));
    }

    #[test]
    fn html_defined_named_repeat_with_noscript_preserves_svg_descendants_and_strips_html() {
        let source = concat!(
            r#"<svg><for id="shared-ns" each="item in svgItems" /></svg>"#,
            r#"<div><for id="shared-ns" each="item in htmlItems">"#,
            r#"<noscript key="{{item.id}}"><g w-ref="{grp}" @click="{select(item.id)}"><text>{{item.label}}</text></g></noscript>"#,
            "</for></div>",
        );
        let meta = compile_to_metadata("shared-noscript", source.into(), Vec::new()).unwrap();
        assert_eq!(meta.blocks.len(), 2);
        let svg_repeat = &meta.root.repeats[0];
        let html_repeat = &meta.root.repeats[1];
        assert_ne!(svg_repeat.block_index, html_repeat.block_index);
        assert_eq!(svg_repeat.key_path.as_deref(), Some("id"));
        assert_eq!(html_repeat.key_path.as_deref(), Some("id"));

        let html_block = &meta.blocks[html_repeat.block_index];
        assert_eq!(html_block.html, "<noscript></noscript>");
        assert!(html_block.text_runs.is_empty());
        assert!(html_block.events.is_empty());
        assert!(html_block.refs.is_empty());

        let svg_block = &meta.blocks[svg_repeat.block_index];
        assert_eq!(svg_block.html, "<noscript><g><text></text></g></noscript>");
        assert_eq!(svg_block.text_runs.len(), 1);
        assert_eq!(svg_block.text_runs[0].0.parent_index, 3);
        assert_eq!(svg_block.events.len(), 1);
        assert_eq!(svg_block.events[0].1, "select");
        assert_eq!(svg_block.event_targets, [2]);
        assert_eq!(svg_block.refs, [("grp".to_string(), 2)]);

        let plan = super::super::hydration_reads::compile("shared-noscript", &meta)
            .unwrap()
            .plan;
        let event_roots: Vec<_> = plan
            .roots
            .iter()
            .filter(|root| root.reaches_event)
            .map(|root| root.key.as_str())
            .collect();
        assert_eq!(event_roots, ["svgItems"]);
    }

    #[test]
    fn svg_defined_named_repeat_with_noscript_strips_html_callsite() {
        let source = concat!(
            r#"<svg><for id="shared" each="item in svgItems"><noscript><g><text>{{item.label}}</text></g></noscript></for></svg>"#,
            r#"<div><for id="shared" each="item in htmlItems" /></div>"#,
        );
        let meta = compile_to_metadata("svg-def-shared", source.into(), Vec::new()).unwrap();
        assert_eq!(meta.blocks.len(), 2);
        let svg_block = &meta.blocks[meta.root.repeats[0].block_index];
        let html_block = &meta.blocks[meta.root.repeats[1].block_index];
        assert_eq!(svg_block.html, "<noscript><g><text></text></g></noscript>");
        assert_eq!(svg_block.text_runs.len(), 1);
        assert_eq!(html_block.html, "<noscript></noscript>");
        assert!(html_block.text_runs.is_empty());
    }

    #[test]
    fn transitive_and_recursive_named_repeats_specialize_namespaces_finitely() {
        // Transitive: `outer` has no direct `<noscript>` but calls `inner` which does.
        let transitive = concat!(
            r#"<svg><for id="outer" each="g in svgGroups" /></svg>"#,
            r#"<div><for id="outer" each="g in htmlGroups"><for id="inner" each="item in g.items" /></for>"#,
            r#"<for id="inner" each="item in rootItems"><noscript><g>{{item.label}}</g></noscript></for></div>"#,
        );
        let meta = compile_to_metadata("transitive-ns", transitive.into(), Vec::new()).unwrap();
        let svg_outer = &meta.blocks[meta.root.repeats[0].block_index];
        let html_outer = &meta.blocks[meta.root.repeats[1].block_index];
        let svg_inner = &meta.blocks[svg_outer.repeats[0].block_index];
        let html_inner = &meta.blocks[html_outer.repeats[0].block_index];
        assert_eq!(svg_inner.html, "<noscript><g></g></noscript>");
        assert_eq!(svg_inner.text_runs.len(), 1);
        assert_eq!(html_inner.html, "<noscript></noscript>");
        assert!(html_inner.text_runs.is_empty());

        // Self-recursive repeat switching from HTML to SVG inside its own body.
        let recursive = concat!(
            r#"<for id="node" each="item in items">"#,
            r#"<noscript><g>{{item.label}}</g></noscript>"#,
            r#"<svg><for id="node" each="item in item.children" /></svg>"#,
            "</for>",
        );
        let rec_meta = compile_to_metadata("recursive-ns", recursive.into(), Vec::new()).unwrap();
        assert_eq!(rec_meta.blocks.len(), 2);
        let html_node = &rec_meta.blocks[rec_meta.root.repeats[0].block_index];
        assert_eq!(html_node.html, "<noscript></noscript><svg></svg>");
        assert!(html_node.text_runs.is_empty());
        let svg_idx = html_node.repeats[0].block_index;
        assert_ne!(svg_idx, rec_meta.root.repeats[0].block_index);
        let svg_node = &rec_meta.blocks[svg_idx];
        assert_eq!(svg_node.html, "<noscript><g></g></noscript><svg></svg>");
        assert_eq!(svg_node.text_runs.len(), 1);
        assert_eq!(svg_node.repeats[0].block_index, svg_idx);
    }
}
