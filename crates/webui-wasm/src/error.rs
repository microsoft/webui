// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Shared WASM binding errors.

use std::fmt;

/// Error type used by the WASM binding layer.
#[derive(Debug)]
pub(crate) enum WasmError {
    /// Requested entry file was not present in the virtual file map.
    #[cfg(feature = "parser")]
    MissingEntry(String),

    /// Template parsing or authoring validation failed.
    #[cfg(feature = "parser")]
    Parse(webui_parser::ParserError),

    /// Projection manifest validation or coverage failed.
    #[cfg(feature = "parser")]
    Projection(String),

    /// Lazy regions need template packs that this WASM variant cannot emit.
    #[cfg(feature = "parser")]
    LazyPacks(String),

    /// A build option, such as the asset base or DOM strategy, was invalid.
    #[cfg(feature = "parser")]
    InvalidBuild(String),

    /// A component module mapping was invalid, or a component module has no
    /// path relative to the generated-modules directory.
    #[cfg(feature = "all")]
    ComponentModules(Box<webui_parser::Diagnostic>),

    /// WUP2 protocol bytes could not be decoded or encoded.
    Protocol(webui_protocol::ProtocolError),

    /// State JSON could not be decoded.
    #[cfg(feature = "handler-core")]
    State(String),

    /// Rendering failed.
    #[cfg(feature = "handler-core")]
    Render(webui_handler::HandlerError),

    /// A requested handler plugin name is not recognized.
    #[cfg(feature = "handler-core")]
    UnknownPlugin(String),

    /// A FAST hydration plugin was requested in a WASM bundle, which only ships
    /// plain SSR and the `"webui"` plugin.
    #[cfg(feature = "handler-core")]
    UnsupportedFastPlugin(String),

    /// The JavaScript render options object was invalid.
    #[cfg(feature = "handler-core")]
    InvalidOptions(String),
}

impl fmt::Display for WasmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            #[cfg(feature = "parser")]
            Self::MissingEntry(name) => write!(f, "Entry file '{name}' not found"),
            #[cfg(feature = "parser")]
            Self::Parse(err) => write!(f, "{err}"),
            #[cfg(feature = "parser")]
            Self::Projection(msg) | Self::LazyPacks(msg) => f.write_str(msg),
            #[cfg(feature = "parser")]
            Self::InvalidBuild(msg) => f.write_str(msg),
            #[cfg(feature = "all")]
            Self::ComponentModules(diag) => write!(f, "{diag}"),
            Self::Protocol(err) => write!(f, "Protocol error: {err}"),
            #[cfg(feature = "handler-core")]
            Self::State(msg) => write!(f, "State JSON error: {msg}"),
            #[cfg(feature = "handler-core")]
            Self::Render(err) => write!(f, "{err}"),
            #[cfg(feature = "handler-core")]
            Self::UnknownPlugin(name) => {
                write!(f, "Unknown plugin: {name}. Use \"webui\" or omit the plugin for plain SSR.")
            }
            #[cfg(feature = "handler-core")]
            Self::UnsupportedFastPlugin(name) => write!(
                f,
                "Plugin \"{name}\" is not included in WASM bundles. Use a native Rust, Node, or FFI host for FAST hydration, or use \"webui\" / plain SSR in WASM."
            ),
            #[cfg(feature = "handler-core")]
            Self::InvalidOptions(msg) => write!(f, "Invalid render options: {msg}"),
        }
    }
}

impl std::error::Error for WasmError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            #[cfg(feature = "parser")]
            Self::Parse(err) => Some(err),
            Self::Protocol(err) => Some(err),
            #[cfg(feature = "handler-core")]
            Self::Render(err) => Some(err),
            _ => None,
        }
    }
}

#[cfg(feature = "parser")]
impl From<webui_parser::ParserError> for WasmError {
    fn from(err: webui_parser::ParserError) -> Self {
        Self::Parse(err)
    }
}

impl From<webui_protocol::ProtocolError> for WasmError {
    fn from(err: webui_protocol::ProtocolError) -> Self {
        Self::Protocol(err)
    }
}

#[cfg(feature = "handler-core")]
impl From<webui_handler::HandlerError> for WasmError {
    fn from(err: webui_handler::HandlerError) -> Self {
        Self::Render(err)
    }
}
