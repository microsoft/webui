// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Fast, AST-accurate extraction of top-level static runtime imports and
//! re-exports for build-time static-import diagnostics.
//!
//! Uses `oxc` syntax parsing without semantic analysis and reuses a single
//! arena allocator across files. TypeScript type-only imports/exports and
//! dynamic `import()` expressions are ignored so they never cause false
//! positives.

use std::path::Path;

use oxc::allocator::Allocator;
use oxc::ast::ast::{
    Argument, CallExpression, Expression, ImportDeclarationSpecifier, Statement, TSModuleReference,
};
use oxc::ast::AstKind;
use oxc::parser::Parser;
use oxc::semantic::SemanticBuilder;
use oxc::span::SourceType;

const MAX_SNIPPET_CHARS: usize = 200;

/// One top-level static runtime import or re-export edge in a JS/TS module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaticImport {
    /// Raw module specifier string literal (e.g. `"./child"` or `"../foo.js"`).
    pub specifier: String,
    /// 1-based line number where the statement starts.
    pub line: usize,
    /// 1-based UTF-8 character column where the statement starts.
    pub column: usize,
    /// Trimmed source line containing the statement start.
    pub snippet: String,
}

/// Reusable, single-arena scanner for top-level static runtime imports.
#[derive(Default)]
pub struct StaticImportScanner {
    allocator: Allocator,
}

impl StaticImportScanner {
    /// Create a new scanner with a reusable Oxc arena allocator.
    #[must_use]
    pub fn new() -> Self {
        Self {
            allocator: Allocator::default(),
        }
    }

    /// Extract all top-level static runtime imports and re-exports from `source`.
    ///
    /// Type-only TypeScript imports/exports (`import type`, `import { type X }`,
    /// `export type ... from`, `export { type X } from`) and dynamic `import()`
    /// calls are excluded because they do not create static runtime edges.
    pub fn scan(&mut self, path: &Path, source: &str) -> Vec<StaticImport> {
        // Fast reject: modules with neither keyword cannot have static ESM edges.
        if !source.contains("import") && !source.contains("export") {
            return Vec::new();
        }
        self.allocator.reset();
        let source_type = SourceType::from_path(path).unwrap_or_else(|_| SourceType::ts());
        let parsed = Parser::new(&self.allocator, source, source_type).parse();

        let mut raw_edges: Vec<(String, usize)> = Vec::new();
        for statement in &parsed.program.body {
            if let Some((specifier, offset)) = extract_static_esm_edge(statement) {
                raw_edges.push((specifier.to_owned(), offset));
            }
        }

        if raw_edges.is_empty() {
            return Vec::new();
        }

        // Top-level statements are already in ascending byte-offset order, so
        // compute line/column/snippet in one linear forward pass over `source`.
        let mut cursor = LineCursor::new(source);
        let mut results = Vec::with_capacity(raw_edges.len());
        for (specifier, offset) in raw_edges {
            let (line, column, snippet) = cursor.locate(offset);
            results.push(StaticImport {
                specifier,
                line,
                column,
                snippet,
            });
        }
        results
    }

    /// Extract literal custom-element tag names registered via `Class.define('tag')`
    /// or `customElements.define('tag', Class)` anywhere in `source`.
    ///
    /// Uses an O(N) whole-word pre-filter (`"define"`) before parsing on the
    /// reused arena allocator and scanning the flat Oxc node table iteratively
    /// so registrations inside functions, IIFEs, `try`/`catch`, loops, or
    /// conditionals are all observed.
    ///
    /// Returns `true` when every `define` call in `source` had a statically
    /// resolvable literal tag name, or `false` when parsing panicked or any
    /// dynamic/computed `.define(...)` registration was encountered so callers
    /// can fail closed.
    #[must_use]
    pub fn scan_defined_tags(&mut self, path: &Path, source: &str, out: &mut Vec<String>) -> bool {
        let has_define_word = contains_define_word(source);
        if !has_define_word && !source.contains("customElements") {
            return true;
        }
        self.allocator.reset();
        let source_type = SourceType::from_path(path).unwrap_or_else(|_| SourceType::ts());
        let parsed = Parser::new(&self.allocator, source, source_type).parse();
        if !parsed.diagnostics.is_empty() {
            return false;
        }
        let built = SemanticBuilder::new()
            .with_build_nodes(true)
            .build(&parsed.program);

        let mut complete = true;
        for node in built.semantic.nodes().iter() {
            if let AstKind::CallExpression(call) = node.kind() {
                if !extract_define_call_tag(call, has_define_word, out) {
                    complete = false;
                }
            }
        }
        complete
    }

    /// Single-pass ownership scan extracting both literal `.define('tag')`
    /// registrations and all runtime module dependency specifiers (static ESM
    /// `import`/`export ... from`, TypeScript `import x = require(...)`,
    /// static-literal `require(...)` / `module.require(...)`, and static-literal
    /// dynamic `import(...)`).
    ///
    /// Returns `None` if parsing reports diagnostics or any dynamic/computed
    /// `.define(...)`, `require(...)`, or `import(...)` is encountered so
    /// callers can fail closed.
    #[must_use]
    pub fn scan_ownership(
        &mut self,
        path: &Path,
        source: &str,
        tags_out: &mut Vec<String>,
    ) -> Option<Vec<String>> {
        let has_define_word = contains_define_word(source);
        let has_custom_elements = source.contains("customElements");
        let has_import = source.contains("import");
        let has_export = source.contains("export");
        let has_require = source.contains("require");
        let has_module = source.contains("module");
        if !has_define_word
            && !has_custom_elements
            && !has_import
            && !has_export
            && !has_require
            && !has_module
        {
            return Some(Vec::new());
        }

        self.allocator.reset();
        let source_type = SourceType::from_path(path).unwrap_or_else(|_| SourceType::ts());
        let parsed = Parser::new(&self.allocator, source, source_type).parse();
        if !parsed.diagnostics.is_empty() {
            return None;
        }

        let mut specifiers = Vec::new();
        for statement in &parsed.program.body {
            if let Some((spec, _)) = extract_static_esm_edge(statement) {
                specifiers.push(spec.to_owned());
            } else if let Statement::TSImportEqualsDeclaration(decl) = statement {
                if !decl.import_kind.is_type() {
                    if let TSModuleReference::ExternalModuleReference(ext) = &decl.module_reference
                    {
                        if let Some(spec) = ext.expression.value.as_str() {
                            specifiers.push(spec.to_owned());
                        }
                    }
                }
            }
        }

        let needs_node_scan = has_define_word
            || has_custom_elements
            || has_require
            || has_module
            || (has_import && source.contains('('));
        if !needs_node_scan {
            return Some(specifiers);
        }

        let built = SemanticBuilder::new()
            .with_build_nodes(true)
            .build(&parsed.program);

        let mut complete = true;
        for node in built.semantic.nodes().iter() {
            match node.kind() {
                AstKind::CallExpression(call) => {
                    if !extract_define_call_tag(call, has_define_word, tags_out)
                        || !extract_require_call_specifier(call, &mut specifiers)
                    {
                        complete = false;
                    }
                }
                AstKind::ImportExpression(imp) => {
                    if let Some(spec) = static_string_expr(&imp.source) {
                        specifiers.push(spec.to_owned());
                    } else {
                        complete = false;
                    }
                }
                _ => {}
            }
        }
        complete.then_some(specifiers)
    }
}

fn extract_static_esm_edge<'a>(statement: &'a Statement<'a>) -> Option<(&'a str, usize)> {
    match statement {
        Statement::ImportDeclaration(decl) => {
            if decl.import_kind.is_type() {
                return None;
            }
            if let Some(specifiers) = &decl.specifiers {
                if !specifiers.is_empty()
                    && specifiers.iter().all(|spec| match spec {
                        ImportDeclarationSpecifier::ImportSpecifier(named) => {
                            named.import_kind.is_type()
                        }
                        ImportDeclarationSpecifier::ImportDefaultSpecifier(_)
                        | ImportDeclarationSpecifier::ImportNamespaceSpecifier(_) => false,
                    })
                {
                    return None;
                }
            }
            decl.source
                .value
                .as_str()
                .map(|s| (s, usize::try_from(decl.span.start).unwrap_or(0)))
        }
        Statement::ExportFromDeclaration(decl) => {
            if decl.export_kind.is_type() {
                return None;
            }
            if !decl.specifiers.is_empty()
                && decl
                    .specifiers
                    .iter()
                    .all(|spec| spec.export_kind.is_type())
            {
                return None;
            }
            decl.source
                .value
                .as_str()
                .map(|s| (s, usize::try_from(decl.span.start).unwrap_or(0)))
        }
        Statement::ExportAllDeclaration(decl) => {
            if decl.export_kind.is_type() {
                return None;
            }
            decl.source
                .value
                .as_str()
                .map(|s| (s, usize::try_from(decl.span.start).unwrap_or(0)))
        }
        _ => None,
    }
}

fn extract_require_call_specifier(call: &CallExpression<'_>, out: &mut Vec<String>) -> bool {
    let is_require = match &call.callee {
        Expression::Identifier(id) => id.name == "require",
        Expression::StaticMemberExpression(member) => {
            member.property.name == "require"
                && matches!(&member.object, Expression::Identifier(obj) if obj.name == "module")
        }
        Expression::ComputedMemberExpression(member) if matches!(&member.object, Expression::Identifier(obj) if obj.name == "module") => {
            match static_string_expr(&member.expression) {
                Some(prop) => prop == "require",
                None => return false,
            }
        }
        _ => false,
    };
    if !is_require {
        return true;
    }
    let Some(first) = call.arguments.first() else {
        return false;
    };
    let Some(spec) = static_string_arg(first) else {
        return false;
    };
    out.push(spec.to_owned());
    true
}

fn static_string_arg<'a>(arg: &'a Argument<'a>) -> Option<&'a str> {
    match arg {
        Argument::StringLiteral(lit) => lit.value.as_str(),
        Argument::TemplateLiteral(tpl) => tpl.single_quasi().and_then(|q| q.as_str()),
        _ => None,
    }
}

fn static_string_expr<'a>(expr: &'a Expression<'a>) -> Option<&'a str> {
    match expr {
        Expression::StringLiteral(lit) => lit.value.as_str(),
        Expression::TemplateLiteral(tpl) => tpl.single_quasi().and_then(|q| q.as_str()),
        _ => None,
    }
}

fn is_js_ident_boundary_before(source: &str, start: usize) -> bool {
    let Some(prev_idx) = start.checked_sub(1) else {
        return true;
    };
    let byte = source.as_bytes()[prev_idx];
    if byte.is_ascii() {
        !(byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$')
    } else {
        source[..start]
            .chars()
            .next_back()
            .is_none_or(|ch| !(ch.is_alphanumeric() || ch == '_' || ch == '$'))
    }
}

fn is_js_ident_boundary_after(source: &str, end: usize) -> bool {
    let Some(&byte) = source.as_bytes().get(end) else {
        return true;
    };
    if byte.is_ascii() {
        !(byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$')
    } else {
        source[end..]
            .chars()
            .next()
            .is_none_or(|ch| !(ch.is_alphanumeric() || ch == '_' || ch == '$'))
    }
}

fn contains_define_word(source: &str) -> bool {
    const NEEDLE: &str = "define";
    let mut offset = 0;
    while let Some(rel) = source[offset..].find(NEEDLE) {
        let start = offset + rel;
        let end = start + NEEDLE.len();
        if is_js_ident_boundary_before(source, start) && is_js_ident_boundary_after(source, end) {
            return true;
        }
        offset = end;
    }
    false
}

fn is_custom_elements_receiver(expr: &Expression<'_>) -> bool {
    match expr {
        Expression::Identifier(id) => id.name == "customElements",
        Expression::StaticMemberExpression(member) => member.property.name == "customElements",
        _ => false,
    }
}

fn is_possible_class_receiver(expr: &Expression<'_>) -> bool {
    let name = match expr {
        Expression::Identifier(id) => id.name.as_str(),
        Expression::StaticMemberExpression(member) => member.property.name.as_str(),
        _ => return false,
    };
    let bytes = name.as_bytes();
    if !bytes.first().is_some_and(u8::is_ascii_uppercase) {
        return false;
    }
    // Ignore constant lookup-table dispatch patterns such as
    // `ACTION_HANDLERS[key](arg)` or `HANDLERS[key](arg)`.
    let is_all_caps_constant = bytes.len() > 1
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || *byte == b'_');
    !is_all_caps_constant
}

fn extract_define_call_tag(
    call: &CallExpression<'_>,
    has_define_word: bool,
    out: &mut Vec<String>,
) -> bool {
    let is_define = match &call.callee {
        Expression::StaticMemberExpression(member) => member.property.name == "define",
        Expression::ComputedMemberExpression(member) => {
            match static_string_expr(&member.expression) {
                Some(prop) => prop == "define",
                None => {
                    if is_custom_elements_receiver(&member.object) {
                        return false;
                    }
                    if has_define_word
                        && call.arguments.len() <= 2
                        && is_possible_class_receiver(&member.object)
                    {
                        return false;
                    }
                    return true;
                }
            }
        }
        _ => false,
    };
    if !is_define {
        return true;
    }
    let Some(first) = call.arguments.first() else {
        return false;
    };
    let Some(tag) = static_string_arg(first) else {
        return false;
    };
    if tag.contains('-') {
        out.push(tag.to_owned());
    }
    true
}

struct LineCursor<'a> {
    source: &'a str,
    bytes: &'a [u8],
    pos: usize,
    line: usize,
    line_start: usize,
    column: usize,
    cached_snippet: Option<(usize, String)>,
}

impl<'a> LineCursor<'a> {
    fn new(source: &'a str) -> Self {
        Self {
            source,
            bytes: source.as_bytes(),
            pos: 0,
            line: 1,
            line_start: 0,
            column: 1,
            cached_snippet: None,
        }
    }

    fn locate(&mut self, offset: usize) -> (usize, usize, String) {
        let clamped = offset.min(self.bytes.len());
        if clamped < self.pos {
            self.pos = 0;
            self.line = 1;
            self.line_start = 0;
            self.column = 1;
            self.cached_snippet = None;
        }
        while self.pos < clamped {
            let byte = self.bytes[self.pos];
            if byte == b'\n' {
                self.line += 1;
                self.line_start = self.pos + 1;
                self.column = 1;
            } else if (byte & 0xC0) != 0x80 {
                // Count UTF-8 lead bytes so column advances in O(1) amortized.
                self.column += 1;
            }
            self.pos += 1;
        }
        let snippet = match &self.cached_snippet {
            Some((cached_line, text)) if *cached_line == self.line => text.clone(),
            _ => {
                let text = extract_line_snippet(self.source, self.line_start, MAX_SNIPPET_CHARS);
                self.cached_snippet = Some((self.line, text.clone()));
                text
            }
        };
        (self.line, self.column, snippet)
    }
}

/// Extract a trimmed, bounded snippet starting at `line_start` without scanning
/// past `max_chars` non-whitespace characters on arbitrarily long lines.
fn extract_line_snippet(source: &str, line_start: usize, max_chars: usize) -> String {
    let tail = source.get(line_start..).unwrap_or("");
    let mut chars = tail.chars().peekable();
    // Skip leading horizontal whitespace on the current line.
    while let Some(&ch) = chars.peek() {
        if ch == '\n' || ch == '\r' || !ch.is_whitespace() {
            break;
        }
        chars.next();
    }

    let mut prefix = String::new();
    let mut truncated = false;
    for (count, ch) in chars.enumerate() {
        if ch == '\n' || ch == '\r' {
            break;
        }
        if count == max_chars {
            truncated = true;
            break;
        }
        prefix.push(ch);
    }

    if truncated {
        prefix.push_str("...");
        prefix
    } else {
        prefix.truncate(prefix.trim_end().len());
        prefix
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_runtime_imports_and_ignores_type_only_dynamic_and_comments() {
        let source = r#"
// import './commented-out';
const fake = "import './in-string'";
import type { Foo } from './type-only';
import { type Bar, type Baz } from './inline-type-only';
export type { Qux } from './export-type-only';
export { type Quux } from './export-inline-type';
export type * from './export-type-star';

import './side-effect';
import DefaultItem from './default-import.js';
import { type OnlyType, runtimeVal } from './mixed-import';
import * as ns from './namespace-import.ts';
export { runtimeVal as reexported } from './reexport-named';
export * from './reexport-all';

async function loadLater() {
  return import('./dynamic-import');
}
"#;
        let mut scanner = StaticImportScanner::new();
        let imports = scanner.scan(Path::new("app-shell.ts"), source);
        let specifiers: Vec<&str> = imports.iter().map(|i| i.specifier.as_str()).collect();
        assert_eq!(
            specifiers,
            [
                "./side-effect",
                "./default-import.js",
                "./mixed-import",
                "./namespace-import.ts",
                "./reexport-named",
                "./reexport-all",
            ]
        );
        assert_eq!(imports[0].line, 10);
        assert_eq!(imports[0].column, 1);
        assert_eq!(imports[0].snippet, "import './side-effect';");
        assert_eq!(imports[2].line, 12);
        assert_eq!(imports[2].column, 1);
    }

    #[test]
    fn fast_skips_modules_without_import_or_export() {
        let mut scanner = StaticImportScanner::new();
        let imports = scanner.scan(Path::new("plain.ts"), "const x = 1 + 2;\nconsole.log(x);");
        assert!(imports.is_empty());
    }

    #[test]
    fn reuses_allocator_across_multiple_files() {
        let mut scanner = StaticImportScanner::new();
        let first = scanner.scan(Path::new("a.ts"), "import './one';");
        let second = scanner.scan(Path::new("b.js"), "  import './two.js';");
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].specifier, "./one");
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].specifier, "./two.js");
        assert_eq!(second[0].line, 1);
        assert_eq!(second[0].column, 3);
    }

    #[test]
    fn scans_many_single_line_imports_with_exact_utf8_columns_and_cached_snippet() {
        let mut source = String::from("/* é */ ");
        let mut expected_cols = Vec::with_capacity(1_000);
        for i in 0..1_000 {
            expected_cols.push(source.chars().count() + 1);
            source.push_str(&format!("import './m{i}';"));
        }
        let mut scanner = StaticImportScanner::new();
        let imports = scanner.scan(Path::new("minified.js"), &source);
        assert_eq!(imports.len(), 1_000);
        for (i, imp) in imports.iter().enumerate() {
            assert_eq!(imp.line, 1);
            assert_eq!(imp.column, expected_cols[i]);
            assert_eq!(imp.specifier, format!("./m{i}"));
            assert!(imp.snippet.ends_with("..."));
            assert_eq!(imp.snippet, imports[0].snippet);
        }
    }

    #[test]
    fn scans_defined_tags_inside_functions_iifes_try_catch_and_loops() {
        let source = r#"
function registerAll() {
  SharedLeaf.define('fn-leaf');
}
(() => {
  try {
    if (true) {
      customElements.define('iife-leaf', IifeLeaf);
    }
  } catch {
    for (let i = 0; i < 1; i++) {
      FallbackLeaf.define('loop-leaf');
    }
  }
})();
const arrow = () => ArrowLeaf.define('arrow-leaf');
"#;
        let mut scanner = StaticImportScanner::new();
        let mut tags = Vec::new();
        assert!(scanner.scan_defined_tags(Path::new("shared.cjs"), source, &mut tags));
        tags.sort();
        assert_eq!(tags, ["arrow-leaf", "fn-leaf", "iife-leaf", "loop-leaf"]);

        // Computed literal `['define']` is resolved statically.
        let mut computed_tags = Vec::new();
        assert!(scanner.scan_defined_tags(
            Path::new("computed.ts"),
            "customElements['define']('computed-leaf', ComputedLeaf);",
            &mut computed_tags,
        ));
        assert_eq!(computed_tags, ["computed-leaf"]);

        // Dynamic tag argument or dynamic `customElements[method]` fails closed.
        let mut dynamic_tags = Vec::new();
        assert!(!scanner.scan_defined_tags(
            Path::new("dynamic.ts"),
            "const TAG = 'dyn-leaf'; SharedLeaf.define(TAG);",
            &mut dynamic_tags,
        ));
        assert!(!scanner.scan_defined_tags(
            Path::new("dynamic-prop.ts"),
            "const m = 'define'; customElements[m]('dyn-prop', DynLeaf);",
            &mut dynamic_tags,
        ));
        assert!(!scanner.scan_defined_tags(
            Path::new("split-define.ts"),
            "const m = 'de' + 'fine'; customElements[m]('split-leaf', SplitLeaf);",
            &mut dynamic_tags,
        ));
        assert!(!scanner.scan_defined_tags(
            Path::new("class-computed.ts"),
            "const m = 'define'; SharedLeaf[m]('shared-leaf');",
            &mut dynamic_tags,
        ));
    }

    #[test]
    fn scan_ownership_extracts_tags_static_require_and_dynamic_import_edges() {
        let source = r#"
import type { Ignored } from './types-only';
import './static-esm.js';
const cjs = require('./cjs-dep.cjs');
const mod = module.require('./mod-dep.cjs');
async function load() {
  return import('./dyn-dep.test.js');
}
Widget.define('owned-widget');
void cjs; void mod; void load;
"#;
        let mut scanner = StaticImportScanner::new();
        let mut tags = Vec::new();
        let edges = scanner
            .scan_ownership(Path::new("entry.ts"), source, &mut tags)
            .unwrap();
        assert_eq!(tags, ["owned-widget"]);
        assert_eq!(
            edges,
            [
                "./static-esm.js",
                "./cjs-dep.cjs",
                "./mod-dep.cjs",
                "./dyn-dep.test.js"
            ]
        );

        let mut fail_tags = Vec::new();
        assert!(scanner
            .scan_ownership(
                Path::new("dyn-req.cjs"),
                "const p = './a'; require(p);",
                &mut fail_tags,
            )
            .is_none());
        assert!(scanner
            .scan_ownership(
                Path::new("dyn-imp.js"),
                "const p = './a'; import(p);",
                &mut fail_tags,
            )
            .is_none());
        let mut comp_tags = Vec::new();
        let comp_edges = scanner
            .scan_ownership(
                Path::new("comp-req.cjs"),
                "module['require']('./comp.test.cjs');",
                &mut comp_tags,
            )
            .unwrap();
        assert_eq!(comp_edges, ["./comp.test.cjs"]);
        assert!(scanner
            .scan_ownership(
                Path::new("dyn-mod.cjs"),
                "const m = 'require'; module[m]('./a.cjs');",
                &mut fail_tags,
            )
            .is_none());
        assert!(scanner
            .scan_ownership(
                Path::new("split-mod.cjs"),
                "module['re' + 'quire']('./a.test.cjs');",
                &mut fail_tags,
            )
            .is_none());
    }

    #[test]
    fn requires_whole_word_define_and_ignores_all_caps_lookup_tables() {
        // Non-whole-word occurrences must not match `contains_define_word`.
        for non_word in [
            "const x = undefined;",
            "function redefine(x) { return x; }",
            "const predefine = 1;",
            "const my_define = () => {};",
            "const $define = () => {};",
            "const defined = true;",
            "Object.defineProperty(obj, 'a', { value: 1 });",
            "const define2 = 0;",
            "const édefine = 1;",
            "const defineé = 1;",
        ] {
            assert!(
                !contains_define_word(non_word),
                "unexpected whole-word match for {non_word:?}"
            );
        }

        // Whole-word occurrences (including after non-word substrings and non-ASCII punctuation) must match.
        for whole_word in [
            "define",
            "Card.define('app-card')",
            "Card['define']('app-card')",
            "const m = \"define\";",
            "const m = `define`;",
            "const x = undefined; const m = 'define';",
            "// «define»",
        ] {
            assert!(
                contains_define_word(whole_word),
                "expected whole-word match for {whole_word:?}"
            );
        }

        let mut scanner = StaticImportScanner::new();

        // Suffix/substring `define` identifiers must not trigger fail-closed on dynamic calls.
        let non_define_source = r#"
import './helper.js';
function redefine(key, val) {
  if (val === undefined) return Widget[key](val);
  return Object.defineProperty({}, key, { value: my_define(val) });
}
"#;
        let mut tags = Vec::new();
        assert!(scanner.scan_defined_tags(Path::new("redefine.ts"), non_define_source, &mut tags));
        assert!(tags.is_empty());
        let edges = scanner
            .scan_ownership(Path::new("redefine.ts"), non_define_source, &mut tags)
            .expect("substring define identifiers should not fail closed");
        assert_eq!(edges, ["./helper.js"]);
        assert!(tags.is_empty());

        // Constant lookup-table dispatches must not fail closed even when whole-word `define` is present.
        let lookup_source = r#"
import './card-base.js';
Card.define('app-card');
const ACTION_HANDLERS = { open: (id) => id };
const HANDLERS = { close: (id) => id };
const SORT_FN_2 = { asc: (a, b) => a - b };
const ns = { ACTION_HANDLERS };
ACTION_HANDLERS[kind](payload);
HANDLERS[kind](payload);
SORT_FN_2[order](left, right);
ns.ACTION_HANDLERS[kind](payload);
"#;
        let mut lookup_tags = Vec::new();
        assert!(scanner.scan_defined_tags(Path::new("lookup.ts"), lookup_source, &mut lookup_tags));
        assert_eq!(lookup_tags, ["app-card"]);

        let mut own_tags = Vec::new();
        let own_edges = scanner
            .scan_ownership(Path::new("lookup.ts"), lookup_source, &mut own_tags)
            .expect("ALL_CAPS lookup-table calls should not fail closed");
        assert_eq!(own_edges, ["./card-base.js"]);
        assert_eq!(own_tags, ["app-card"]);

        // Static or literal-computed `.define(...)` on an ALL_CAPS receiver is still detected.
        let mut literal_tags = Vec::new();
        assert!(scanner.scan_defined_tags(
            Path::new("literal-caps.ts"),
            "ACTION_HANDLERS.define('caps-static'); ACTION_HANDLERS['define']('caps-computed');",
            &mut literal_tags,
        ));
        assert_eq!(literal_tags, ["caps-static", "caps-computed"]);

        // Genuine PascalCase and single-letter minified class receivers still fail closed
        // when whole-word `define` is present (even after an earlier `undefined`).
        for dynamic_case in [
            "const x = undefined; const m = 'define'; SharedLeaf[m]('shared-leaf');",
            "const m = 'define'; ns.SharedLeaf[m]('shared-leaf');",
            "const m = 'define'; A[m]('minified-leaf');",
            "const m = 'define'; window.customElements[m]('dyn-el', Cls);",
        ] {
            let mut fail = Vec::new();
            assert!(
                !scanner.scan_defined_tags(Path::new("fail.ts"), dynamic_case, &mut fail),
                "expected fail-closed for {dynamic_case:?}"
            );
            assert!(
                scanner
                    .scan_ownership(Path::new("fail.ts"), dynamic_case, &mut fail)
                    .is_none(),
                "expected scan_ownership None for {dynamic_case:?}"
            );
        }
    }
}
