// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#![allow(clippy::disallowed_methods)]

use criterion::{criterion_group, criterion_main, BenchmarkId, Criterion, Throughput};
use serde_json::{json, Value};
use std::fs;
use std::hint::black_box;
use tempfile::TempDir;
use webui::{
    build, BuildOptions, CssStrategy, DomStrategy, HandlerResult, Plugin, Protocol, RenderOptions,
    ResponseWriter, WebUIHandler,
};
use webui_handler::plugin::webui::WebUIHydrationPlugin;

struct BenchWriter {
    output: String,
}

impl BenchWriter {
    fn new(capacity: usize) -> Self {
        Self {
            output: String::with_capacity(capacity),
        }
    }

    fn clear(&mut self) {
        self.output.clear();
    }

    fn len(&self) -> usize {
        self.output.len()
    }
}

impl ResponseWriter for BenchWriter {
    fn write(&mut self, content: &str) -> HandlerResult<()> {
        self.output.push_str(content);
        Ok(())
    }

    webui_handler::string_response_writer_methods!(output);

    fn end(&mut self) -> HandlerResult<()> {
        Ok(())
    }
}

fn create_nested_lightdom_app() -> TempDir {
    let dir = TempDir::new().unwrap();
    let files = [
        (
            "index.html",
            "<!doctype html><html><head><meta charset=\"utf-8\"></head><body><todo-app></todo-app></body></html>",
        ),
        (
            "todo-app/todo-app.html",
            r#"<main class="todo-app"><todo-header :app="{{app}}" :variantlabel="{{variantLabel}}"></todo-header><todo-summary :summary="{{summary}}"></todo-summary><todo-list :todos="{{todos}}"></todo-list><todo-footer :footer="{{footer}}"></todo-footer></main>"#,
        ),
        (
            "todo-app/todo-app.ts",
            "import { WebUIElement, observable } from '@microsoft/webui-framework';\nexport class TodoApp extends WebUIElement { @observable app = {}; @observable variantLabel = ''; @observable summary = {}; @observable todos = []; @observable footer = {}; }\nTodoApp.define('todo-app');\n",
        ),
        (
            "todo-header/todo-header.html",
            r#"<header><h1>{{app.title}}</h1><strong>{{variantlabel}}</strong></header>"#,
        ),
        (
            "todo-summary/todo-summary.html",
            r#"<section><span>{{summary.totalCount}}</span><span>{{summary.completedCount}}</span></section>"#,
        ),
        (
            "todo-list/todo-list.html",
            r#"<ul class="todo-list"><for each="todo in todos"><if condition="todo.visible"><todo-item :todo="{{todo}}"></todo-item></if></for></ul>"#,
        ),
        (
            "todo-item/todo-item.html",
            r#"<li class="todo-item" ?data-selected="{{todo.selected}}" data-todo-id="{{todo.id}}"><todo-checkbox :todo="{{todo}}"></todo-checkbox><div><strong>{{todo.title}}</strong><span>{{todo.description}}</span><div class="badges"><if condition="todo.completed"><todo-badge class="badge" data-branch="done">{{todo.statusLabel}}</todo-badge></if><if condition="todo.pending"><todo-badge class="badge" data-branch="open">{{todo.statusLabel}}</todo-badge></if><if condition="todo.isHighPriority"><todo-badge class="badge" data-branch="high">{{todo.priorityLabel}}</todo-badge></if><if condition="todo.hasTags"><todo-badge class="badge" data-branch="tags">{{todo.tagCountLabel}}</todo-badge></if></div><todo-tag-list :tagcountlabel="{{todo.tagCountLabel}}" :tags="{{todo.tags}}"></todo-tag-list></div><todo-button :todo="{{todo}}"></todo-button></li>"#,
        ),
        (
            "todo-checkbox/todo-checkbox.html",
            r#"<input type="checkbox" :checked="{{todo.completed}}" aria-label="{{todo.statusLabel}}: {{todo.title}}" data-todo-id="{{todo.id}}">"#,
        ),
        ("todo-badge/todo-badge.html", "<!-- host owns label -->"),
        ("todo-badge/todo-badge.css", "todo-badge { display: inline-block; }"),
        ("todo-tag-list/todo-tag-list.css", "todo-tag-list span { margin: 0 2px; }"),
        ("todo-button/todo-button.css", "todo-button button { cursor: pointer; }"),
        (
            "todo-tag-list/todo-tag-list.html",
            r#"<div aria-label="{{tagcountlabel}}"><for each="tag in tags"><span data-tag-id="{{tag.id}}" data-tone="{{tag.tone}}">{{tag.label}}</span></for></div>"#,
        ),
        (
            "todo-button/todo-button.html",
            r#"<if condition="todo.id"><button aria-label="Select {{todo.title}}" aria-pressed="{{todo.selected}}" data-todo-id="{{todo.id}}" type="button">Select</button></if>"#,
        ),
        (
            "todo-footer/todo-footer.html",
            r#"<footer><span>{{footer.label}}</span><span>{{footer.itemCountLabel}}</span></footer>"#,
        ),
    ];
    for (rel, content) in files {
        let path = dir.path().join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }
    dir
}

fn build_state(rows: usize) -> Value {
    let mut todos = Vec::with_capacity(rows);
    for i in 0..rows {
        let completed = i % 2 == 0;
        let high = i % 3 == 0;
        todos.push(json!({
            "id": format!("todo-{i}"),
            "title": format!("Task {i}: Optimize Light DOM templates"),
            "description": format!("Benchmark task description for row {i}."),
            "completed": completed,
            "pending": !completed,
            "selected": false,
            "visible": true,
            "isHighPriority": high,
            "hasTags": true,
            "statusLabel": if completed { "Completed" } else { "Pending" },
            "priorityLabel": if high { "High" } else { "Normal" },
            "tagCountLabel": "2 tags",
            "tags": [
                { "id": format!("t-{i}-a"), "label": "perf", "tone": "info" },
                { "id": format!("t-{i}-b"), "label": "p0", "tone": "warn" }
            ]
        }));
    }
    json!({
        "app": { "title": "Todo Workbench" },
        "variantLabel": format!("{rows}-rows"),
        "summary": { "totalCount": rows, "completedCount": rows / 2 },
        "todos": todos,
        "footer": { "label": "WebUI Light DOM", "itemCountLabel": format!("{rows} items") }
    })
}

fn bench_nested_lightdom_ssr(c: &mut Criterion) {
    let app = create_nested_lightdom_app();
    let inlined_build = build(BuildOptions {
        app_dir: app.path().to_path_buf(),
        entry: "index.html".into(),
        plugin: Some(Plugin::WebUI),
        dom: DomStrategy::Light,
        css: CssStrategy::Link,
        ..BuildOptions::default()
    })
    .unwrap();
    let non_inlined_build = build(BuildOptions {
        app_dir: app.path().to_path_buf(),
        entry: "index.html".into(),
        plugin: Some(Plugin::WebUI),
        dom: DomStrategy::Light,
        css: CssStrategy::Link,
        keep_client_templates: true,
        ..BuildOptions::default()
    })
    .unwrap();

    let inlined_proto = Protocol::from_protobuf(&inlined_build.protocol_bytes).unwrap();
    let non_inlined_proto = Protocol::from_protobuf(&non_inlined_build.protocol_bytes).unwrap();
    let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
    let options = RenderOptions::new("index.html", "/");

    let mut group = c.benchmark_group("nested_lightdom_ssr");
    for rows in [100usize, 500] {
        let state = build_state(rows);
        let mut probe = BenchWriter::new(256 * 1024);
        handler
            .render(&inlined_proto, &state, &options, &mut probe)
            .unwrap();
        let output_bytes = probe.len() as u64;
        group.throughput(Throughput::Bytes(output_bytes));

        group.bench_with_input(BenchmarkId::new("non_inlined", rows), &rows, |b, _| {
            let mut writer = BenchWriter::new(output_bytes as usize + 4096);
            b.iter(|| {
                writer.clear();
                handler
                    .render(
                        black_box(&non_inlined_proto),
                        black_box(&state),
                        black_box(&options),
                        &mut writer,
                    )
                    .unwrap();
                black_box(writer.len())
            });
        });

        group.bench_with_input(BenchmarkId::new("inlined", rows), &rows, |b, _| {
            let mut writer = BenchWriter::new(output_bytes as usize + 4096);
            b.iter(|| {
                writer.clear();
                handler
                    .render(
                        black_box(&inlined_proto),
                        black_box(&state),
                        black_box(&options),
                        &mut writer,
                    )
                    .unwrap();
                black_box(writer.len())
            });
        });
    }
    group.finish();
}

fn create_baseline_200_row_list_app() -> TempDir {
    let dir = TempDir::new().unwrap();
    let files = [
        (
            "index.html",
            "<!doctype html><html><head><meta charset=\"utf-8\"></head><body><item-board></item-board></body></html>",
        ),
        (
            "item-board/item-board.html",
            concat!(
                r#"<section class="board"><board-header title="{{boardTitle}}"></board-header><ul class="rows">"#,
                r#"<for each="row in rows"><li class="row" data-id="{{row.id}}">"#,
                r#"<ui-pill tone="{{row.tone}}" label="{{row.badge}}"></ui-pill>"#,
                r#"<span class="row-title">{{row.title}}</span>"#,
                r#"<button type="button" class="act" @click="{selectRow(row.id, e)}" @focus="{focusRow(row.id, e)}">Open {{row.shortLabel}}</button>"#,
                r#"</li></for></ul></section>"#,
            ),
        ),
        (
            "item-board/item-board.ts",
            "import { WebUIElement, observable } from '@microsoft/webui-framework';\nexport class ItemBoard extends WebUIElement { @observable boardTitle = ''; @observable rows = []; selectRow(_id: string, _e: Event) {} focusRow(_id: string, _e: Event) {} }\nItemBoard.define('item-board');\n",
        ),
        ("board-header/board-header.html", "<header class=\"hd\"><h1>{{title}}</h1></header>"),
        ("ui-pill/ui-pill.html", "<span class=\"pill pill--{{tone}}\">{{label}}</span>"),
        ("ui-pill/ui-pill.css", ".pill { display: inline-block; }"),
    ];
    for (rel, content) in files {
        let path = dir.path().join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }
    dir
}

fn create_inline_fragments_root_events_200_row_list_app() -> TempDir {
    let dir = TempDir::new().unwrap();
    let files = [
        (
            "index.html",
            "<!doctype html><html><head><meta charset=\"utf-8\"></head><body><item-board></item-board></body></html>",
        ),
        (
            "item-board/item-board.html",
            concat!(
                r#"<template @click="{handleRowClick($event)}" @focus.capture="{handleRowFocus($event)}">"#,
                r#"<section class="board"><board-header title="{{boardTitle}}"></board-header><ul class="rows">"#,
                r#"<for each="row in rows"><li class="row" data-id="{{row.id}}">"#,
                r#"<ui-pill tone="{{row.tone}}">{{row.badge}}</ui-pill>"#,
                r#"<span class="row-title">{{row.title}}</span>"#,
                r#"<ui-action variant="ghost" class="act" data-id="{{row.id}}">Open {{row.shortLabel}}</ui-action>"#,
                r#"</li></for></ul></section></template>"#,
            ),
        ),
        (
            "item-board/item-board.ts",
            "import { WebUIElement, observable } from '@microsoft/webui-framework';\nexport class ItemBoard extends WebUIElement { @observable boardTitle = ''; @observable rows = []; handleRowClick(_e: Event) {} handleRowFocus(_e: Event) {} }\nItemBoard.define('item-board');\n",
        ),
        ("board-header/board-header.html", "<header class=\"hd\"><h1>{{title}}</h1></header>"),
        (
            "ui-pill/ui-pill.html",
            "<template w-inline><span class=\"pill pill--{{tone}}\"><slot>Badge</slot></span></template>",
        ),
        ("ui-pill/ui-pill.css", ".pill { display: inline-block; }"),
        (
            "ui-action/ui-action.html",
            "<template w-inline><button type=\"button\" class=\"btn btn--{{variant}}\"><slot>Action</slot></button></template>",
        ),
    ];
    for (rel, content) in files {
        let path = dir.path().join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }
    dir
}

fn build_board_state(rows: usize) -> Value {
    let items: Vec<Value> = (0..rows)
        .map(|i| {
            json!({
                "id": format!("r-{i}"),
                "tone": if i % 2 == 0 { "info" } else { "ok" },
                "badge": if i % 2 == 0 { "Active" } else { "Done" },
                "title": format!("Item {i}: Compile-time slot & root delegation"),
                "shortLabel": format!("#{i}")
            })
        })
        .collect();
    json!({
        "boardTitle": "Operations Queue",
        "rows": items
    })
}

fn bench_prepare_build_fragments_and_root_events(c: &mut Criterion) {
    let baseline_app = create_baseline_200_row_list_app();
    let inlined_app = create_inline_fragments_root_events_200_row_list_app();

    // Non-inlined split-build baseline (`keep_client_templates: true` disables
    // leaf inlining) paired with per-row `@click`/`@focus` listeners.
    let baseline_built = webui::prepare_build(BuildOptions {
        app_dir: baseline_app.path().to_path_buf(),
        entry: "index.html".into(),
        plugin: Some(Plugin::WebUI),
        dom: DomStrategy::Light,
        css: CssStrategy::Link,
        keep_client_templates: true,
        ..BuildOptions::default()
    })
    .unwrap()
    .finish(Vec::new())
    .unwrap();

    let inlined_built = webui::prepare_build(BuildOptions {
        app_dir: inlined_app.path().to_path_buf(),
        entry: "index.html".into(),
        plugin: Some(Plugin::WebUI),
        dom: DomStrategy::Light,
        css: CssStrategy::Link,
        ..BuildOptions::default()
    })
    .unwrap()
    .finish(Vec::new())
    .unwrap();

    let baseline_proto = Protocol::from_protobuf(&baseline_built.protocol_bytes).unwrap();
    let inlined_proto = Protocol::from_protobuf(&inlined_built.protocol_bytes).unwrap();
    let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
    let options = RenderOptions::new("index.html", "/");

    let state = build_board_state(200);
    let mut base_probe = BenchWriter::new(128 * 1024);
    let mut inlined_probe = BenchWriter::new(128 * 1024);
    handler
        .render(&baseline_proto, &state, &options, &mut base_probe)
        .unwrap();
    handler
        .render(&inlined_proto, &state, &options, &mut inlined_probe)
        .unwrap();
    eprintln!(
        "[bench-sizes 200-rows] protocol.bin: {} B -> {} B | SSR HTML: {} B -> {} B",
        baseline_built.protocol_bytes.len(),
        inlined_built.protocol_bytes.len(),
        base_probe.len(),
        inlined_probe.len()
    );

    let mut group = c.benchmark_group("lightdom_200_row_board_ssr");
    group.throughput(Throughput::Bytes(base_probe.len() as u64));
    group.bench_function("before_split_per_row_listeners", |b| {
        let mut writer = BenchWriter::new(base_probe.len() + 4096);
        b.iter(|| {
            writer.clear();
            handler
                .render(
                    black_box(&baseline_proto),
                    black_box(&state),
                    black_box(&options),
                    &mut writer,
                )
                .unwrap();
            black_box(writer.len())
        });
    });
    group.throughput(Throughput::Bytes(inlined_probe.len() as u64));
    group.bench_function("after_w_inline_and_root_re", |b| {
        let mut writer = BenchWriter::new(inlined_probe.len() + 4096);
        b.iter(|| {
            writer.clear();
            handler
                .render(
                    black_box(&inlined_proto),
                    black_box(&state),
                    black_box(&options),
                    &mut writer,
                )
                .unwrap();
            black_box(writer.len())
        });
    });
    group.finish();
}

criterion_group!(
    benches,
    bench_nested_lightdom_ssr,
    bench_prepare_build_fragments_and_root_events
);
criterion_main!(benches);
