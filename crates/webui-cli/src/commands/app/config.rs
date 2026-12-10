// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::borrow::Cow;
use std::path::{Component, Path, PathBuf};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::commands::init::Server;
use crate::commands::native::{self, NativeError};

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub(super) struct Config {
    pub schema: u32,
    pub version: String,
    pub server: Server,
    pub app: PathBuf,
    pub entry: String,
    pub browser: Option<PathBuf>,
    pub manifest: PathBuf,
    pub target: String,
    pub host: PathBuf,
    /// Optional fallback DOM strategy (`"shadow"` or `"light"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dom: Option<String>,
    /// Optional Light DOM CSS scoping mode (`"global"` or `"at-scope"`).
    #[serde(default, alias = "css_scope", skip_serializing_if = "Option::is_none")]
    pub css_scope: Option<String>,
}

pub(super) fn starter(server: Server) -> Config {
    let (manifest, host, target) = match server {
        Server::Rust => ("Cargo.toml", "src/main.rs", "webui-app"),
        Server::Go => ("go.mod", "cmd/server", "webui-app"),
        Server::Dotnet => ("App.csproj", "Program.cs", "App"),
        Server::C => ("CMakeLists.txt", "main.c", "webui-app"),
        Server::Cpp => ("CMakeLists.txt", "main.cpp", "webui-app"),
        Server::Node => ("package.json", "server/main.mjs", "webui-app"),
        Server::Bun => ("package.json", "server/main.ts", "webui-app"),
    };
    Config {
        schema: 1,
        version: env!("CARGO_PKG_VERSION").into(),
        server,
        app: "web".into(),
        entry: "index.html".into(),
        browser: Some("index.ts".into()),
        manifest: manifest.into(),
        target: target.into(),
        host: host.into(),
        dom: None,
        css_scope: None,
    }
}

pub(super) struct Project {
    pub root: PathBuf,
    pub config: Config,
}

impl Project {
    pub(super) fn load(path: &Path) -> Result<Self> {
        let root = std::fs::canonicalize(path).map_err(|source| native::io(path, source))?;
        let bytes = native::read_metadata(&root.join("webui.toml"))?;
        let text =
            std::str::from_utf8(&bytes).map_err(|error| NativeError::Config(error.to_string()))?;
        let config: Config =
            toml::from_str(text).map_err(|error| NativeError::Config(error.to_string()))?;
        if config.schema != 1 || config.version != env!("CARGO_PKG_VERSION") {
            return Err(NativeError::Config(format!(
                "expected schema 1 and WebUI {}, received schema {} and WebUI {}",
                env!("CARGO_PKG_VERSION"),
                config.schema,
                config.version
            ))
            .into());
        }
        for path in [
            &config.app,
            Path::new(&config.entry),
            &config.manifest,
            &config.host,
        ] {
            validate_relative(path)?;
        }
        if let Some(browser) = &config.browser {
            validate_relative(browser)?;
        }
        if config.target.is_empty()
            || config.target.starts_with('-')
            || config.target.contains(['/', '\\', '\0'])
        {
            return Err(NativeError::Config(
                "target must be one native target name, not a path or option".into(),
            )
            .into());
        }
        if let Some(dom) = config.dom.as_deref() {
            dom.parse::<webui::DomStrategy>()
                .map_err(NativeError::Config)?;
        }
        if let Some(scope) = config.css_scope.as_deref() {
            scope
                .parse::<webui::LightCssScope>()
                .map_err(NativeError::Config)?;
        }
        Ok(Self { root, config })
    }

    pub(super) fn source(&self) -> PathBuf {
        self.root.join(&self.config.app)
    }
}

pub(super) fn validate_relative(path: &Path) -> Result<(), NativeError> {
    if path.as_os_str().is_empty()
        || path
            .components()
            .any(|part| !matches!(part, Component::Normal(_) | Component::CurDir))
    {
        return Err(NativeError::Config(format!(
            "application paths must be project-relative without parent segments: {}",
            path.display()
        )));
    }
    Ok(())
}

/// Convert a canonical filesystem path into an ordinary path for external
/// host commands (such as Node.js, CMake, or Go) without Windows `\\?\`
/// verbatim prefixes. Canonical paths stay authoritative for Rust I/O and
/// containment checks.
pub(super) fn host_path(path: &Path) -> Cow<'_, Path> {
    #[cfg(windows)]
    if let Some(ordinary) = strip_windows_verbatim(path) {
        return Cow::Owned(ordinary);
    }
    Cow::Borrowed(path)
}

#[cfg(any(windows, test))]
fn strip_windows_verbatim(path: &Path) -> Option<PathBuf> {
    let text = path.to_str()?;
    if let Some(unc) = text.strip_prefix(r"\\?\UNC\") {
        let (server, share) = unc.split_once('\\')?;
        if !server.is_empty() && !share.is_empty() && !share.starts_with('\\') {
            let mut ordinary = String::with_capacity(2 + unc.len());
            ordinary.push_str(r"\\");
            ordinary.push_str(unc);
            return Some(PathBuf::from(ordinary));
        }
        return None;
    }
    let disk = text.strip_prefix(r"\\?\")?;
    let bytes = disk.as_bytes();
    if bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\' {
        return Some(PathBuf::from(disk));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_verbatim_drive_and_unc_paths_strip_cleanly_for_host_commands() {
        assert_eq!(
            strip_windows_verbatim(Path::new(r"\\?\C:\Users\dev\app\server\main.mjs")),
            Some(PathBuf::from(r"C:\Users\dev\app\server\main.mjs"))
        );
        assert_eq!(
            strip_windows_verbatim(Path::new(r"\\?\d:\app")),
            Some(PathBuf::from(r"d:\app"))
        );
        assert_eq!(
            strip_windows_verbatim(Path::new(r"\\?\UNC\server\share\app\main.mjs")),
            Some(PathBuf::from(r"\\server\share\app\main.mjs"))
        );
        assert_eq!(
            strip_windows_verbatim(Path::new(r"\\?\Volume{test}\app")),
            None
        );
        assert_eq!(strip_windows_verbatim(Path::new(r"\\?\UNC\server\")), None);
        assert_eq!(strip_windows_verbatim(Path::new(r"C:\Users\dev\app")), None);
        assert_eq!(strip_windows_verbatim(Path::new("/tmp/app")), None);
    }
}
