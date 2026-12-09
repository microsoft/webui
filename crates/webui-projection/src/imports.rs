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
use oxc::ast::ast::{ImportDeclarationSpecifier, Statement};
use oxc::parser::Parser;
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
            match statement {
                Statement::ImportDeclaration(decl) => {
                    if decl.import_kind.is_type() {
                        continue;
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
                            continue;
                        }
                    }
                    if let Some(specifier) = decl.source.value.as_str() {
                        raw_edges.push((
                            specifier.to_owned(),
                            usize::try_from(decl.span.start).unwrap_or(0),
                        ));
                    }
                }
                Statement::ExportFromDeclaration(decl) => {
                    if decl.export_kind.is_type() {
                        continue;
                    }
                    if !decl.specifiers.is_empty()
                        && decl
                            .specifiers
                            .iter()
                            .all(|spec| spec.export_kind.is_type())
                    {
                        continue;
                    }
                    if let Some(specifier) = decl.source.value.as_str() {
                        raw_edges.push((
                            specifier.to_owned(),
                            usize::try_from(decl.span.start).unwrap_or(0),
                        ));
                    }
                }
                Statement::ExportAllDeclaration(decl) => {
                    if decl.export_kind.is_type() {
                        continue;
                    }
                    if let Some(specifier) = decl.source.value.as_str() {
                        raw_edges.push((
                            specifier.to_owned(),
                            usize::try_from(decl.span.start).unwrap_or(0),
                        ));
                    }
                }
                _ => {}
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
}

struct LineCursor<'a> {
    source: &'a str,
    bytes: &'a [u8],
    pos: usize,
    line: usize,
    line_start: usize,
}

impl<'a> LineCursor<'a> {
    fn new(source: &'a str) -> Self {
        Self {
            source,
            bytes: source.as_bytes(),
            pos: 0,
            line: 1,
            line_start: 0,
        }
    }

    fn locate(&mut self, offset: usize) -> (usize, usize, String) {
        let clamped = offset.min(self.bytes.len());
        if clamped < self.pos {
            self.pos = 0;
            self.line = 1;
            self.line_start = 0;
        }
        while self.pos < clamped {
            if self.bytes[self.pos] == b'\n' {
                self.line += 1;
                self.line_start = self.pos + 1;
            }
            self.pos += 1;
        }
        let line_prefix = self.source.get(self.line_start..clamped).unwrap_or("");
        let column = line_prefix.chars().count() + 1;

        let mut line_end = clamped;
        while line_end < self.bytes.len() && self.bytes[line_end] != b'\n' {
            line_end += 1;
        }
        let raw_line = self
            .source
            .get(self.line_start..line_end)
            .unwrap_or("")
            .trim();
        let snippet = truncate_chars(raw_line, MAX_SNIPPET_CHARS);
        (self.line, column, snippet)
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        let mut out = String::with_capacity(prefix.len() + 3);
        out.push_str(&prefix);
        out.push_str("...");
        out
    } else {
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
}
