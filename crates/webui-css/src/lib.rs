// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Zero-dependency CSS lexical scanner and minifier.
//!
//! Designed for both standalone Rust/WASM consumption and WebUI's build
//! pipeline:
//!
//! - [`scan`] exposes allocation-free byte-level CSS token primitives (strings,
//!   comments, escapes, identifiers, unquoted URLs, and pseudo-selectors).
//! - [`minify_css`] and [`minify_css_into`] minify modern CSS iteratively with
//!   zero recursion, zero regex, and a single pre-allocated output buffer.
//! - [`lower_cascade_layers`] lowers declared `@layer` rules into
//!   specificity-sorted `:where(...)` rules at build time.

mod layers;
mod minify;
pub mod scan;

pub use layers::{
    compute_specificity, lower_cascade_layers, lower_cascade_layers_detailed, LayerLowerError,
    LayerLowerOptions, LoweredCss, SelectorSpecificity,
};
pub use minify::{minify_css, minify_css_into, CommentRetention, CssMinifyOptions};
