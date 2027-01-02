// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#![allow(clippy::disallowed_methods)] // serde_json and async test macros

use std::collections::HashSet;
use std::error::Error;
use std::fs;
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use actix_web::{web, App, HttpRequest, HttpResponse, HttpServer};
use reqwest::{Client, StatusCode};
use serde_json::Value;
use tokio::time::{sleep, timeout};
use webui_protocol::projection_manifest::sha256_bytes;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;

fn compile(root: &Path, locale: &str) -> std::io::Result<Output> {
    Command::new(env!("CARGO_BIN_EXE_webui"))
        .current_dir(root)
        .args([
            "--format=json",
            "i18n",
            "--locale",
            locale,
            "--manifest",
            "manifest.json",
            "--catalog",
            "catalog.json",
            "--out",
            "out",
        ])
        .output()
}

fn assert_data_error(output: Output, code: &str) -> TestResult {
    assert_eq!(output.status.code(), Some(65), "{output:?}");
    let error: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(error["code"], code, "{error}");
    assert!(
        error["help"].as_str().is_some_and(|s| !s.is_empty()),
        "{error}"
    );
    Ok(())
}

#[test]
fn malformed_locale_fails_before_reading_catalog_or_manifest() -> TestResult {
    let dir = tempfile::tempdir()?;
    for locale in ["en_US", "en-US-extra", "en-Latn-1234"] {
        assert_data_error(compile(dir.path(), locale)?, "i18n-invalid-locale")?;
    }
    Ok(())
}

#[test]
fn incompatible_manifests_have_stable_json_diagnostics() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    fs::write(root.join("catalog.json"), r#"{"hello":"Hello"}"#)?;
    let id = format!("sha256:{}", "a".repeat(64));
    let mut manifest = serde_json::json!({
        "server": {"id": id, "messages": [{"key":"hello", "slot":1, "args":[]}]},
        "client": {}
    });
    fs::write(root.join("manifest.json"), serde_json::to_vec(&manifest)?)?;
    assert_data_error(compile(root, "es-419")?, "i18n-invalid-manifest")?;
    manifest["server"]["messages"][0]["slot"] = 0.into();
    manifest["client"][format!("sha256:{}", "b".repeat(64))] = manifest["server"].clone();
    fs::write(root.join("manifest.json"), serde_json::to_vec(&manifest)?)?;
    assert_data_error(compile(root, "zh-Hant-TW")?, "i18n-invalid-manifest")?;
    assert!(!root.join("out").exists());
    Ok(())
}

const CLI: &str = env!("CARGO_BIN_EXE_webui");
const PACK_HEADER: &str = "X-WebUI-Locale-Pack";
const WAIT: Duration = Duration::from_secs(15);
const PORT_IN_USE_EXIT_CODE: i32 = 69;
const PORT_RETRY_ATTEMPTS: usize = 4;

static RESERVED_PORTS: OnceLock<Mutex<HashSet<u16>>> = OnceLock::new();

/// Bind a localhost ephemeral listener on a port not previously handed out to
/// another test in this process. On macOS, dropping an unconnected listener
/// immediately recycles its ephemeral port, so parallel tests would otherwise
/// collide on the same `--port`.
fn bind_unique_listener() -> TestResult<TcpListener> {
    let reserved = RESERVED_PORTS.get_or_init(|| Mutex::new(HashSet::new()));
    let mut guard = reserved
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut held = Vec::new();
    for _ in 0..64 {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        if guard.insert(port) {
            return Ok(listener);
        }
        held.push(listener);
    }
    Err("could not reserve a unique local test port".into())
}

fn preview(root: &Path) -> TestResult<(tokio::process::Command, std::net::SocketAddr)> {
    let address = bind_unique_listener()?.local_addr()?;
    let mut command = tokio::process::Command::new(CLI);
    command
        .current_dir(root)
        .args(["--format=json", "serve", "src", "--plugin=webui", "--port"])
        .arg(address.port().to_string())
        .env_remove("WEBUI_NO_WATCH")
        .kill_on_drop(true);
    Ok((command, address))
}

async fn run_preview_output(root: &Path, extra_args: &[&str]) -> TestResult<Output> {
    for attempt in 0..PORT_RETRY_ATTEMPTS {
        let (mut command, _) = preview(root)?;
        command.args(extra_args);
        let output = timeout(WAIT, command.output()).await??;
        let port_busy = output.status.code() == Some(PORT_IN_USE_EXIT_CODE)
            && String::from_utf8_lossy(&output.stdout).contains("is already in use");
        if !port_busy || attempt + 1 == PORT_RETRY_ATTEMPTS {
            return Ok(output);
        }
    }
    unreachable!("PORT_RETRY_ATTEMPTS is non-zero")
}

#[tokio::test]
async fn localized_serve_rejects_missing_malformed_and_stale_server_packs() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    fs::create_dir(root.join("src"))?;
    fs::write(root.join("src/index.html"), "<h1>{{@title}}</h1>")?;
    assert_data_error(
        run_preview_output(root, &[]).await?,
        "i18n-missing-server-pack",
    )?;
    let missing = run_preview_output(root, &["--locale-pack", "server.json"]).await?;
    assert_eq!(missing.status.code(), Some(66), "{missing:?}");
    let diagnostic: Value = serde_json::from_slice(&missing.stdout)?;
    assert_eq!(diagnostic["code"], "i18n-server-pack-not-found");
    for invalid in [
        "{",
        r#"{"id":"stale","locale":"en","messages":["Old"]}"#,
        r#"{"server":{"id":"stale","locale":"en","messages":["Old"]}}"#,
    ] {
        fs::write(root.join("server.json"), invalid)?;
        assert_data_error(
            run_preview_output(root, &["--locale-pack", "server.json"]).await?,
            "i18n-invalid-server-pack",
        )?;
    }
    let multiple = run_preview_output(
        root,
        &[
            "--locale-pack",
            "server.json",
            "--locale-pack",
            "other.json",
        ],
    )
    .await?;
    assert_eq!(multiple.status.code(), Some(2), "{multiple:?}");
    let diagnostic: Value = serde_json::from_slice(&multiple.stdout)?;
    assert_eq!(diagnostic["code"], "i18n-server-packs-require-api");
    Ok(())
}

fn compile_preview(root: &Path, locale: &str, title: &str, open: &str) -> TestResult<String> {
    let catalog =
        serde_json::json!({ "title": title, "open": open, "greet": format!("{title}: {{name}}") });
    fs::write(root.join("catalog.json"), serde_json::to_vec(&catalog)?)?;
    let compiled = compile(root, locale)?;
    assert!(compiled.status.success(), "{compiled:?}");
    let bytes = fs::read(root.join("out/server.json"))?;
    fs::write(root.join(format!("{locale}.json")), &bytes)?;
    Ok(sha256_bytes(&bytes))
}

async fn start_preview(root: &Path, flags: &[&str]) -> TestResult<(tokio::process::Child, String)> {
    for attempt in 0..PORT_RETRY_ATTEMPTS {
        let (mut command, address) = preview(root)?;
        let mut child = command.args(flags).stderr(Stdio::null()).spawn()?;
        let started = timeout(WAIT, async {
            while tokio::net::TcpStream::connect(address).await.is_err() {
                if let Some(status) = child.try_wait()? {
                    return Ok::<_, Box<dyn Error>>(Some(status));
                }
                sleep(Duration::from_millis(25)).await;
            }
            Ok(None)
        })
        .await??;
        match started {
            None => return Ok((child, format!("http://{address}/"))),
            Some(status)
                if status.code() == Some(PORT_IN_USE_EXIT_CODE)
                    && attempt + 1 < PORT_RETRY_ATTEMPTS =>
            {
                continue;
            }
            Some(status) => {
                return Err(format!("webui serve exited before listening: {status}").into());
            }
        }
    }
    unreachable!("PORT_RETRY_ATTEMPTS is non-zero")
}

fn build_preview(root: &Path) -> TestResult {
    let result = Command::new(CLI)
        .current_dir(root)
        .args(["build", "src", "--plugin=webui", "--out", "dist"])
        .output()?;
    assert!(result.status.success(), "{result:?}");
    fs::copy(
        root.join("dist/i18n-manifest.json"),
        root.join("manifest.json"),
    )?;
    Ok(())
}

async fn wait_for_page(
    client: &Client,
    url: &str,
    status: StatusCode,
    expected: &str,
) -> TestResult {
    timeout(WAIT, async {
        loop {
            let response = client.get(url).send().await?;
            if response.status() == status && response.text().await?.contains(expected) {
                return Ok::<_, reqwest::Error>(());
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await??;
    Ok(())
}

#[tokio::test]
async fn watch_reprepares_packs_and_blocks_stale_html_until_the_release_matches() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    fs::create_dir(root.join("src"))?;
    let entry = root.join("src/index.html");
    fs::write(&entry, "<html><body><h1>{{@title}}</h1></body></html>")?;
    build_preview(root)?;
    compile_preview(root, "en", "First", "")?;
    let (mut server, url) = start_preview(root, &["--locale-pack", "en.json", "--watch"]).await?;
    let client = Client::new();
    wait_for_page(&client, &url, StatusCode::OK, "<h1>First</h1>").await?;

    fs::write(&entry, "<html><body><h2>{{@title}}</h2></body></html>")?;
    wait_for_page(
        &client,
        &url,
        StatusCode::INTERNAL_SERVER_ERROR,
        "--locale-pack",
    )
    .await?;
    build_preview(root)?;
    compile_preview(root, "en", "Second", "")?;
    wait_for_page(&client, &url, StatusCode::OK, "<h2>Second</h2>").await?;
    fs::remove_file(root.join("en.json"))?;
    wait_for_page(&client, &url, StatusCode::INTERNAL_SERVER_ERROR, "en.json").await?;
    compile_preview(root, "en", "Restored", "")?;
    wait_for_page(&client, &url, StatusCode::OK, "<h2>Restored</h2>").await?;
    server.kill().await?;
    Ok(())
}

fn state_api(en: String, es: String) -> TestResult<(u16, actix_web::dev::ServerHandle)> {
    let listener = bind_unique_listener()?;
    let port = listener.local_addr()?.port();
    let server = HttpServer::new(move || {
        let (en, es) = (en.clone(), es.clone());
        App::new().default_service(web::to(move |request: HttpRequest| {
            let mut response = HttpResponse::Ok();
            let query = request.query_string();
            match query {
                "es" | "stream" => response.insert_header((PACK_HEADER, es.as_str())),
                "unknown" => response.insert_header((PACK_HEADER, "../es.json")),
                "duplicate" => response
                    .append_header((PACK_HEADER, en.as_str()))
                    .append_header((PACK_HEADER, es.as_str())),
                "missing" => &mut response,
                _ => response.insert_header((PACK_HEADER, en.as_str())),
            };
            let result = if query == "stream" {
                response.content_type("application/x-webui-stream").body(
                    r#"{"type":"start","version":2,"state":{"name":"Ada"}}
{"type":"resume","boundary":{"owner":"index.html","name":"content"},"state":{"name":"Lin"}}
"#,
                )
            } else if query == "legacy" {
                response.json(serde_json::json!({"state":{"$webui":{"i18n":null}}}))
            } else {
                response.json(serde_json::json!({"state":{"name":"Ada","language":"es"}}))
            };
            async move { result }
        }))
    })
    .workers(1)
    .listen(listener)?
    .run();
    let handle = server.handle();
    actix_web::rt::spawn(server);
    Ok((port, handle))
}

#[actix_web::test]
async fn api_selects_cached_packs_for_html_partials_and_streams() -> TestResult {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let src = root.join("src");
    fs::create_dir(&src)?;
    fs::write(
        src.join("index.html"),
        r#"<html><head><title>{{@title}}</title></head><body><boundary name="content">
           <host-card label="{{@open}}"></host-card><p>{{@greet name}}</p>
           </boundary></body></html>"#,
    )?;
    fs::write(
        src.join("host-card.html"),
        r#"<template><if condition="label" lazy><item-details></item-details></if></template>"#,
    )?;
    fs::write(src.join("item-details.html"), "<b>Contents</b>")?;
    fs::write(src.join("item-details.link.css"), "b { color: navy; }")?;
    build_preview(root)?;
    let en = compile_preview(root, "en", "Hello", "Open")?;
    let es = compile_preview(root, "es", "Hola", "")?;
    let (port, backend) = state_api(en, es.clone())?;
    let (mut preview, url) = start_preview(
        root,
        &[
            "--api-port",
            &port.to_string(),
            "--locale-pack",
            "en.json",
            "--locale-pack",
            "es.json",
        ],
    )
    .await?;
    fs::remove_file(root.join("en.json"))?;
    fs::remove_file(root.join("es.json"))?;
    let client = Client::builder().timeout(WAIT).build()?;
    let get = |query: &str, accept: &str| {
        client
            .get(format!("{url}?{query}"))
            .header("accept", accept)
            .header(PACK_HEADER, &es)
            .send()
    };
    let (english, spanish) = tokio::join!(get("en", "text/html"), get("es", "text/html"));
    let english = english?.error_for_status()?.text().await?;
    let spanish = spanish?.error_for_status()?.text().await?;
    assert!(
        english.contains("Hello: Ada") && !english.contains("Hola: Ada"),
        "{english}"
    );
    assert!(
        spanish.contains("Hola: Ada") && !spanish.contains("Hello: Ada"),
        "{spanish}"
    );
    let response = get("stream", "text/html").await?;
    let status = response.status();
    let streamed = response.text().await?;
    assert_eq!(status, StatusCode::OK, "{streamed}");
    assert!(
        streamed.contains("<title>Hola</title>") && streamed.contains("Hola: Lin"),
        "{streamed}"
    );
    assert!(streamed.contains("data-webui-boundary"), "{streamed}");
    for (query, active) in [("en", true), ("es", false)] {
        let json = get(query, "application/json")
            .await?
            .error_for_status()?
            .text()
            .await?;
        assert_eq!(json.contains("item-details"), active, "{json}");
        assert!(!json.contains("messages") && !json.contains("Hello") && !json.contains("Hola"));
    }
    for query in ["unknown", "missing", "duplicate", "legacy"] {
        for accept in ["text/html", "application/json"] {
            let response = get(query, accept).await?;
            assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
            let expected = if query == "legacy" {
                "$webui.i18n"
            } else {
                PACK_HEADER
            };
            assert!(response.text().await?.contains(expected));
        }
    }
    preview.kill().await?;
    backend.stop(false).await;
    Ok(())
}
