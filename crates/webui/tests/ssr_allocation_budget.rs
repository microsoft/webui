// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Deterministic Rust SSR heap-allocation outside gate.
//!
//! Uses a counting `GlobalAlloc` wrapper in this standalone integration test
//! binary to enforce upper bounds on per-render heap allocations (immune to CI
//! CPU jitter), preventing clean-room rewrites from introducing per-binding
//! `format!` allocations or per-row `HashMap` cloning in hot SSR paths.

#![allow(unsafe_code, clippy::disallowed_methods)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{json, Value};
use tempfile::TempDir;
use webui::{build, BuildOptions, CssStrategy, DomStrategy, Plugin};
use webui_handler::plugin::webui::WebUIHydrationPlugin;
use webui_handler::{Protocol, RenderOptions, ResponseWriter, WebUIHandler};
use webui_state::JsonTapeBuf;

struct CountingAlloc;

static ALLOC_COUNT: AtomicUsize = AtomicUsize::new(0);
static ALLOC_BYTES: AtomicUsize = AtomicUsize::new(0);

// SAFETY: Delegates directly to `std::alloc::System` with identical layout/pointer contracts
// and updates relaxed atomic counters without allocating.
unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        ALLOC_BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        // SAFETY: Forwarded unchanged to `System`.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: Forwarded unchanged to `System`.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        ALLOC_BYTES.fetch_add(new_size, Ordering::Relaxed);
        // SAFETY: Forwarded unchanged to `System`.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

struct ReusableWriter(String);

impl ResponseWriter for ReusableWriter {
    fn write(&mut self, content: &str) -> webui_handler::Result<()> {
        self.0.push_str(content);
        Ok(())
    }
    fn end(&mut self) -> webui_handler::Result<()> {
        Ok(())
    }
}

#[test]
fn ssr_100_item_render_stays_within_allocation_budget() {
    let dir = TempDir::new().expect("tempdir");
    let app_dir = dir.path().join("app");
    fs::create_dir_all(app_dir.join("row-item")).expect("mkdir");
    fs::write(
        app_dir.join("index.html"),
        r#"<!doctype html><html><head><title>{{title}}</title></head><body>
<main>
  <h1>{{title}}</h1>
  <ul>
    <for each="item in items" key="{{item.id}}">
      <row-item name="{{item.name}}" active="{{item.active}}" score="{{item.score}}"></row-item>
    </for>
  </ul>
</main>
</body></html>"#,
    )
    .expect("write index");
    fs::write(
        app_dir.join("row-item/row-item.html"),
        r#"<li data-score="{{score}}"><if condition="active"><b>{{name}}</b></if><if condition="!active"><span>{{name}}</span></if></li>"#,
    )
    .expect("write component");

    let built = build(BuildOptions {
        app_dir,
        entry: "index.html".to_owned(),
        plugin: Some(Plugin::WebUI),
        css: CssStrategy::Style,
        dom: DomStrategy::Light,
        ..BuildOptions::default()
    })
    .expect("build protocol");
    let protocol = Protocol::new(built.protocol);
    let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));

    let items: Vec<Value> = (0..100)
        .map(|i| {
            json!({
                "id": format!("row-{i}"),
                "name": format!("Item #{i} <escaped & safe>"),
                "active": i % 2 == 0,
                "score": i * 3,
            })
        })
        .collect();
    let state = json!({ "title": "Allocation Budget Benchmark", "items": items });
    let raw_state = serde_json::to_string(&state).expect("serialize state");
    let mut tape_buf = JsonTapeBuf::new();
    let tape = tape_buf.parse(&raw_state).expect("parse tape");

    let mut writer = ReusableWriter(String::with_capacity(64 * 1024));
    let opts = RenderOptions::new("index.html", "/");

    // Warm up lazy protocol caches (`OnceLock`, template metadata cache, etc.).
    handler
        .render(&protocol, &tape, &opts, &mut writer)
        .expect("warmup render");
    assert!(writer.0.contains("Item #99"));

    // Measure a single steady-state 100-item render with a reused output buffer.
    writer.0.clear();
    ALLOC_COUNT.store(0, Ordering::SeqCst);
    ALLOC_BYTES.store(0, Ordering::SeqCst);
    handler
        .render(&protocol, &tape, &opts, &mut writer)
        .expect("measured render");
    let allocs = ALLOC_COUNT.load(Ordering::SeqCst);
    let bytes = ALLOC_BYTES.load(Ordering::SeqCst);

    // Budget: a 100-item SSR render must stay well under O(10 * N) heap allocations.
    // A naive rewrite doing per-binding String/format!/HashMap clones would allocate > 1,500+ times.
    assert!(
        allocs <= 400,
        "100-item steady-state SSR allocated {allocs} times ({bytes} bytes), exceeding budget of <= 400 allocations"
    );
    assert!(
        bytes <= 512 * 1024,
        "100-item steady-state SSR allocated {bytes} bytes ({allocs} allocs), exceeding 512 KiB budget"
    );
}
