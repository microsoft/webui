// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! High-performance documentation site builder powered by WebUI Framework.
//!
//! Builds static HTML documentation sites from markdown content using the
//! WebUI template engine and parallel rendering.

mod appearance;
mod appearance_css;
pub mod build;
mod bundler;
mod bundler_features;
pub mod content;
pub mod error;
pub mod markdown;
mod metadata;
mod outline;
mod regions;
mod scratch;
pub mod serve;
mod state;
pub mod types;

pub use build::build_docs;
pub use serve::run_serve;
pub use types::{DocsConfig, ShowMode};
