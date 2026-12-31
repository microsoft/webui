// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.
use criterion::{criterion_group, criterion_main, BenchmarkId, Criterion, Throughput};
use serde_json::json;
use serde_json::Value;
use std::collections::HashMap;
use std::hint::black_box;
use webui_handler::plugin::fast_v2::FastV2HydrationPlugin;
use webui_handler::{Protocol, RenderOptions, ResponseWriter, WebUIHandler};
use webui_protocol::plugin::FastElementData;
use webui_protocol::{
    ComparisonOperator, ConditionExpr, FragmentList, LogicalOperator, WebUIFragment, WebUIProtocol,
};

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
    fn write(&mut self, content: &str) -> webui_handler::Result<()> {
        self.output.push_str(content);
        Ok(())
    }

    webui_handler::string_response_writer_methods!(output);

    fn end(&mut self) -> webui_handler::Result<()> {
        Ok(())
    }
}

fn build_state(item_count: usize) -> Value {
    let mut items = Vec::with_capacity(item_count);

    for idx in 0..item_count {
        items.push(json!({
            "id": idx,
            "name": format!("Item {}", idx),
            "enabled": idx % 2 == 0
        }));
    }

    json!({
        "title": "Benchmark Title",
        "is_disabled": false,
        "theme": "dark",
        "size": "md",
        "show_footer": true,
        "footer": "Footer Content",
        "items": items
    })
}

fn build_mixed_protocol() -> Protocol {
    let mut fragments = HashMap::new();

    fragments.insert(
        "index.html".to_string(),
        FragmentList {
            fragments: vec![
                WebUIFragment::raw("<section class=\"root\">"),
                WebUIFragment::component("card"),
                WebUIFragment::raw("</section>"),
            ],
            contains_boundary: false,
        },
    );

    fragments.insert(
        "card".to_string(),
        FragmentList {
            fragments: vec![
                WebUIFragment::raw("<x-card"),
                WebUIFragment::attribute("title", "title"),
                WebUIFragment::attribute_template("class", "class-template"),
                WebUIFragment::attribute_boolean(
                    "disabled",
                    ConditionExpr::identifier("is_disabled"),
                ),
                WebUIFragment::raw(">"),
                WebUIFragment::raw("<h2>"),
                WebUIFragment::signal("title", false),
                WebUIFragment::raw("</h2><ul>"),
                WebUIFragment::for_loop("item", "items", "item-frag"),
                WebUIFragment::raw("</ul>"),
                WebUIFragment::if_cond(ConditionExpr::identifier("show_footer"), "footer-frag"),
                WebUIFragment::plugin(
                    FastElementData { binding_count: 3 }
                        .encode_v2(false)
                        .to_vec(),
                ),
                WebUIFragment::raw("</x-card>"),
            ],
            contains_boundary: false,
        },
    );

    fragments.insert(
        "class-template".to_string(),
        FragmentList {
            fragments: vec![
                WebUIFragment::raw("card "),
                WebUIFragment::signal("theme", false),
                WebUIFragment::raw(" size-"),
                WebUIFragment::signal("size", false),
            ],
            contains_boundary: false,
        },
    );

    fragments.insert(
        "item-frag".to_string(),
        FragmentList {
            fragments: vec![
                WebUIFragment::raw("<li"),
                WebUIFragment::attribute("data-id", "item.id"),
                WebUIFragment::raw(">"),
                WebUIFragment::signal("item.name", false),
                WebUIFragment::raw("</li>"),
            ],
            contains_boundary: false,
        },
    );

    fragments.insert(
        "footer-frag".to_string(),
        FragmentList {
            fragments: vec![
                WebUIFragment::raw("<footer>"),
                WebUIFragment::signal("footer", false),
                WebUIFragment::raw("</footer>"),
            ],
            contains_boundary: false,
        },
    );

    Protocol::new(WebUIProtocol::new(fragments))
}

fn handler_plugin_fast_bench(c: &mut Criterion) {
    let mut group = c.benchmark_group("handler_plugin_fast");
    let protocol = build_mixed_protocol();
    let state = build_state(120);

    let baseline_handler = WebUIHandler::new();
    let mut baseline_writer = BenchWriter::new(16 * 1024);
    baseline_handler
        .render(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut baseline_writer,
        )
        .unwrap_or_else(|error| panic!("baseline render failed: {error}"));
    group.throughput(Throughput::Bytes(baseline_writer.len() as u64));

    group.bench_function(BenchmarkId::new("render", "without_plugin"), |b| {
        let handler = WebUIHandler::new();
        let mut writer = BenchWriter::new(16 * 1024);

        b.iter(|| {
            writer.clear();
            handler
                .render(
                    black_box(&protocol),
                    black_box(&state),
                    &RenderOptions::new("index.html", "/"),
                    &mut writer,
                )
                .unwrap_or_else(|error| panic!("render without plugin failed: {error}"));
        });
    });

    group.bench_function(BenchmarkId::new("render", "with_fast_plugin"), |b| {
        let handler = WebUIHandler::with_plugin(|| Box::new(FastV2HydrationPlugin::new()));
        let mut writer = BenchWriter::new(24 * 1024);

        b.iter(|| {
            writer.clear();
            handler
                .render(
                    black_box(&protocol),
                    black_box(&state),
                    &RenderOptions::new("index.html", "/"),
                    &mut writer,
                )
                .unwrap_or_else(|error| panic!("render with fast plugin failed: {error}"));
        });
    });

    group.finish();
}

fn handler_loop_scaling_bench(c: &mut Criterion) {
    let mut group = c.benchmark_group("handler_loop_scaling");
    let protocol = build_mixed_protocol();

    for &count in &[10usize, 100, 500, 2000] {
        let state = build_state(count);

        // Pre-render to measure output size for throughput
        let handler = WebUIHandler::new();
        let mut writer = BenchWriter::new(count * 80 + 1024);
        handler
            .render(
                &protocol,
                &state,
                &RenderOptions::new("index.html", "/"),
                &mut writer,
            )
            .unwrap_or_else(|error| panic!("loop scaling warmup failed for {count}: {error}"));
        group.throughput(Throughput::Bytes(writer.len() as u64));

        group.bench_with_input(BenchmarkId::new("items", count), &state, |b, st| {
            let h = WebUIHandler::new();
            let mut w = BenchWriter::new(count * 80 + 1024);

            b.iter(|| {
                w.clear();
                h.render(
                    black_box(&protocol),
                    black_box(st),
                    &RenderOptions::new("index.html", "/"),
                    &mut w,
                )
                .unwrap_or_else(|error| panic!("loop scaling render failed: {error}"));
            });
        });
    }

    group.finish();
}

fn handler_localized_rows(c: &mut Criterion) {
    use webui_protocol::i18n::{MessageArg, MessageUse, MessageValue};
    use webui_protocol::web_ui_fragment::Fragment;

    let message = |slot, path: Option<&str>| WebUIFragment {
        fragment: Some(Fragment::Message(Box::new(MessageUse {
            key: "label".into(),
            slot,
            args: path
                .into_iter()
                .map(|p| MessageArg {
                    name: String::new(),
                    value: MessageValue::Path(p.into()),
                })
                .collect(),
        }))),
    };
    let mut group = c.benchmark_group("handler_localized_rows");
    let mut state = build_state(2000);
    state["$webui"] = json!({"i18n":{
        "id":"bench", "locale":"en",
        "messages":["Open", ["Item ",0,""], {"n":0,"one":["Item ",0,""],"other":["Item ",0,""]}]
    }});
    state["strings"] = json!({"label":"Open"});
    let options = RenderOptions::new("index.html", "/");
    #[cfg(feature = "prepared-locale")]
    let pack =
        webui_handler::PreparedLocalePack::from_json("bench", &state["$webui"]["i18n"].to_string())
            .unwrap_or_else(|e| panic!("prepare benchmark locale: {e}"));
    #[cfg(feature = "prepared-locale")]
    let prepared = RenderOptions::new("index.html", "/").with_locale_pack(&pack);
    #[cfg(feature = "prepared-locale")]
    let request = build_state(2000);
    let handler = WebUIHandler::new();
    for (name, fragment) in [
        ("literal", WebUIFragment::raw("Open")),
        ("dictionary", WebUIFragment::signal("strings.label", false)),
        ("static_slot", message(0, None)),
        ("preformatted", WebUIFragment::signal("item.name", false)),
        ("parameter", message(1, Some("item.id"))),
        ("plural", message(2, Some("item.id"))),
    ] {
        let mut ir = WebUIProtocol {
            build_id: "bench".into(),
            ..Default::default()
        };
        ir.fragments.insert(
            "index.html".into(),
            FragmentList {
                fragments: vec![WebUIFragment::for_loop("item", "items", "row")],
                ..Default::default()
            },
        );
        ir.fragments.insert(
            "row".into(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<p>"),
                    fragment,
                    WebUIFragment::raw("</p>"),
                ],
                ..Default::default()
            },
        );
        let protocol = Protocol::new(ir);
        let mut writer = BenchWriter::new(48 * 1024);
        handler
            .render(&protocol, &state, &options, &mut writer)
            .unwrap_or_else(|e| panic!("localized warmup: {e}"));
        group.throughput(Throughput::Bytes(writer.len() as u64));
        group.bench_function(name, |b| {
            b.iter(|| {
                writer.clear();
                handler
                    .render(&protocol, black_box(&state), &options, &mut writer)
                    .unwrap_or_else(|e| panic!("localized render: {e}"));
                black_box(writer.len())
            })
        });
        #[cfg(feature = "prepared-locale")]
        if matches!(name, "static_slot" | "parameter" | "plural") {
            let mut output = BenchWriter::new(48 * 1024);
            handler
                .render(&protocol, &request, &prepared, &mut output)
                .unwrap_or_else(|e| panic!("prepared locale warmup: {e}"));
            assert_eq!(output.output, writer.output);
            group.bench_function(format!("prepared_{name}"), |b| {
                b.iter(|| {
                    output.clear();
                    handler
                        .render(&protocol, black_box(&request), &prepared, &mut output)
                        .unwrap_or_else(|e| panic!("prepared locale render: {e}"));
                    black_box(output.len())
                });
            });
        }
    }
    group.finish();
}

fn build_condition_protocol() -> Protocol {
    let mut fragments = HashMap::new();

    fragments.insert(
        "index.html".to_string(),
        FragmentList {
            fragments: vec![
                WebUIFragment::raw("<div class=\"conditions\">"),
                // Simple identifier condition
                WebUIFragment::if_cond(ConditionExpr::identifier("isAdmin"), "admin-frag"),
                // Predicate condition (equality)
                WebUIFragment::if_cond(
                    ConditionExpr::predicate("status", ComparisonOperator::Equal, "'active'"),
                    "status-frag",
                ),
                // Negated condition
                WebUIFragment::if_cond(
                    ConditionExpr::negated(ConditionExpr::identifier("isDisabled")),
                    "enabled-frag",
                ),
                // Compound AND condition
                WebUIFragment::if_cond(
                    ConditionExpr::compound(
                        ConditionExpr::identifier("isLoggedIn"),
                        LogicalOperator::And,
                        ConditionExpr::identifier("hasPermission"),
                    ),
                    "auth-frag",
                ),
                // Compound OR condition
                WebUIFragment::if_cond(
                    ConditionExpr::compound(
                        ConditionExpr::identifier("isOwner"),
                        LogicalOperator::Or,
                        ConditionExpr::identifier("isAdmin"),
                    ),
                    "access-frag",
                ),
                WebUIFragment::raw("</div>"),
            ],
            contains_boundary: false,
        },
    );

    for (id, content) in [
        ("admin-frag", "<div class=\"admin-bar\">Admin Mode</div>"),
        ("status-frag", "<span class=\"badge\">Active</span>"),
        ("enabled-frag", "<button>Click me</button>"),
        ("auth-frag", "<nav>Authenticated Menu</nav>"),
        ("access-frag", "<div>Access granted</div>"),
    ] {
        fragments.insert(
            id.to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw(content)],
                contains_boundary: false,
            },
        );
    }

    Protocol::new(WebUIProtocol::new(fragments))
}

fn build_condition_state() -> Value {
    json!({
        "isAdmin": true,
        "status": "active",
        "isDisabled": false,
        "isLoggedIn": true,
        "hasPermission": true,
        "isOwner": false,
    })
}

fn handler_condition_variety_bench(c: &mut Criterion) {
    let mut group = c.benchmark_group("handler_condition_variety");
    let protocol = build_condition_protocol();

    let state_true = build_condition_state();
    let handler = WebUIHandler::new();
    let mut writer = BenchWriter::new(1024);
    handler
        .render(
            &protocol,
            &state_true,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap_or_else(|error| panic!("condition warmup failed: {error}"));
    group.throughput(Throughput::Bytes(writer.len() as u64));

    group.bench_function("all_true", |b| {
        let h = WebUIHandler::new();
        let mut w = BenchWriter::new(1024);
        b.iter(|| {
            w.clear();
            h.render(
                black_box(&protocol),
                black_box(&state_true),
                &RenderOptions::new("index.html", "/"),
                &mut w,
            )
            .unwrap_or_else(|error| panic!("condition render failed: {error}"));
        });
    });

    let state_mixed = json!({
        "isAdmin": false,
        "status": "inactive",
        "isDisabled": true,
        "isLoggedIn": true,
        "hasPermission": false,
        "isOwner": false,
    });

    group.bench_function("mixed", |b| {
        let h = WebUIHandler::new();
        let mut w = BenchWriter::new(1024);
        b.iter(|| {
            w.clear();
            h.render(
                black_box(&protocol),
                black_box(&state_mixed),
                &RenderOptions::new("index.html", "/"),
                &mut w,
            )
            .unwrap_or_else(|error| panic!("condition mixed render failed: {error}"));
        });
    });

    group.finish();
}

fn build_nested_component_protocol() -> Protocol {
    let mut fragments = HashMap::new();

    fragments.insert(
        "index.html".to_string(),
        FragmentList {
            fragments: vec![
                WebUIFragment::raw("<!DOCTYPE html><html><body>"),
                WebUIFragment::component("app"),
                WebUIFragment::raw("</body></html>"),
            ],
            contains_boundary: false,
        },
    );

    fragments.insert(
        "app".to_string(),
        FragmentList {
            fragments: vec![
                WebUIFragment::raw("<div class=\"app\"><header><h1>"),
                WebUIFragment::signal("title", false),
                WebUIFragment::raw("</h1><span>"),
                WebUIFragment::signal("items.length", false),
                WebUIFragment::raw(" items</span></header><ul>"),
                WebUIFragment::for_loop("item", "items", "item-component"),
                WebUIFragment::raw("</ul></div>"),
            ],
            contains_boundary: false,
        },
    );

    fragments.insert(
        "item-component".to_string(),
        FragmentList {
            fragments: vec![
                WebUIFragment::raw("<li"),
                WebUIFragment::attribute("data-id", "item.id"),
                WebUIFragment::raw("><span>"),
                WebUIFragment::signal("item.name", false),
                WebUIFragment::raw("</span>"),
                WebUIFragment::if_cond(ConditionExpr::identifier("item.enabled"), "enabled-badge"),
                WebUIFragment::raw("</li>"),
            ],
            contains_boundary: false,
        },
    );

    fragments.insert(
        "enabled-badge".to_string(),
        FragmentList {
            fragments: vec![WebUIFragment::raw("<span class=\"badge\">✓</span>")],
            contains_boundary: false,
        },
    );

    Protocol::new(WebUIProtocol::new(fragments))
}

fn handler_nested_components_bench(c: &mut Criterion) {
    let mut group = c.benchmark_group("handler_nested_components");
    let protocol = build_nested_component_protocol();
    let state = build_state(50);

    let handler = WebUIHandler::new();
    let mut writer = BenchWriter::new(8 * 1024);
    handler
        .render(
            &protocol,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut writer,
        )
        .unwrap_or_else(|error| panic!("nested components warmup failed: {error}"));
    group.throughput(Throughput::Bytes(writer.len() as u64));

    group.bench_function("three_levels_50_items", |b| {
        let h = WebUIHandler::new();
        let mut w = BenchWriter::new(8 * 1024);
        b.iter(|| {
            w.clear();
            h.render(
                black_box(&protocol),
                black_box(&state),
                &RenderOptions::new("index.html", "/"),
                &mut w,
            )
            .unwrap_or_else(|error| panic!("nested components render failed: {error}"));
        });
    });

    group.finish();
}

fn build_signal_protocol(signal_path: &str) -> Protocol {
    let mut fragments = HashMap::new();
    fragments.insert(
        "index.html".to_string(),
        FragmentList {
            fragments: vec![
                WebUIFragment::raw("<div>"),
                WebUIFragment::signal(signal_path, false),
                WebUIFragment::raw("</div>"),
            ],
            contains_boundary: false,
        },
    );
    Protocol::new(WebUIProtocol::new(fragments))
}

fn handler_state_depth_bench(c: &mut Criterion) {
    let mut group = c.benchmark_group("handler_state_depth");

    let cases: Vec<(&str, &str, Value)> = vec![
        ("flat", "name", json!({"name": "Alice"})),
        ("depth_2", "user.name", json!({"user": {"name": "Alice"}})),
        (
            "depth_3",
            "user.profile.name",
            json!({"user": {"profile": {"name": "Alice"}}}),
        ),
        (
            "depth_5",
            "a.b.c.d.name",
            json!({"a": {"b": {"c": {"d": {"name": "Alice"}}}}}),
        ),
    ];

    for (label, path, state) in &cases {
        let protocol = build_signal_protocol(path);

        group.bench_function(*label, |b| {
            let h = WebUIHandler::new();
            let mut w = BenchWriter::new(256);
            b.iter(|| {
                w.clear();
                h.render(
                    black_box(&protocol),
                    black_box(state),
                    &RenderOptions::new("index.html", "/"),
                    &mut w,
                )
                .unwrap_or_else(|error| panic!("state depth render failed for {label}: {error}"));
            });
        });
    }

    group.finish();
}

/// Build a document whose fragment graph is wide enough that per-fragment
/// preparation cost is visible, including a large sibling route table.
fn build_construction_document(fragment_count: usize, routes_per_page: usize) -> WebUIProtocol {
    let mut fragments = HashMap::new();

    let mut root = Vec::with_capacity(fragment_count + routes_per_page);
    for route in 0..routes_per_page {
        root.push(WebUIFragment::route(
            format!("/section-{route}"),
            format!("route-{route}.html"),
        ));
        fragments.insert(
            format!("route-{route}.html"),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<p>route body</p>")],
                contains_boundary: false,
            },
        );
    }
    for page in 0..fragment_count {
        root.push(WebUIFragment::component(format!("card-{page}")));
        fragments.insert(
            format!("card-{page}"),
            FragmentList {
                fragments: vec![
                    WebUIFragment::attribute("data-card-label", format!("card {page}")),
                    WebUIFragment::attribute(":card-detail-text", format!("detail {page}")),
                    WebUIFragment::signal(format!("cards.{page}.title"), false),
                    WebUIFragment::raw("</div>"),
                ],
                contains_boundary: false,
            },
        );
    }

    fragments.insert(
        "index.html".to_string(),
        FragmentList {
            fragments: root,
            contains_boundary: false,
        },
    );

    WebUIProtocol::new(fragments)
}

/// Control for the load-time half of the render fragment index: a render-time
/// win must not be paid for by a disproportionate `Protocol::new` regression.
fn handler_protocol_construction_bench(c: &mut Criterion) {
    let mut group = c.benchmark_group("handler_protocol_construction");

    let cases = [
        ("small_16_fragments", 16usize, 0usize),
        ("medium_128_fragments", 128, 0),
        ("wide_128_routes", 32, 128),
        ("large_512_fragments", 512, 0),
    ];

    for (label, fragment_count, routes) in cases {
        let document = build_construction_document(fragment_count, routes);
        group.throughput(Throughput::Elements(
            u64::try_from(document.fragments.len()).unwrap_or(u64::MAX),
        ));
        group.bench_function(label, |b| {
            b.iter_batched(
                || document.clone(),
                |document| Protocol::new(black_box(document)),
                criterion::BatchSize::SmallInput,
            );
        });
    }

    for (component_count, fragment_count) in [(1usize, 64usize), (64, 0), (64, 64), (256, 64)] {
        let mut document = build_construction_document(component_count, 0);
        for component in 0..component_count {
            document.components.insert(
                format!("card-{component}"),
                webui_protocol::ComponentData {
                    has_client_template: true,
                    ..Default::default()
                },
            );
        }
        for fragment in 0..fragment_count {
            document.client_fragments.insert(
                format!("card-0::lazy:@{fragment}"),
                webui_protocol::ClientFragmentData {
                    owner: "card-0".into(),
                    entry: true,
                    ..Default::default()
                },
            );
        }
        group.throughput(Throughput::Elements(
            u64::try_from(component_count + fragment_count).unwrap_or(u64::MAX),
        ));
        group.bench_function(
            BenchmarkId::new(
                "client_templates",
                format!("{component_count}c_{fragment_count}f"),
            ),
            |b| {
                b.iter_batched(
                    || document.clone(),
                    |document| Protocol::new(black_box(document)),
                    criterion::BatchSize::SmallInput,
                );
            },
        );
    }

    group.finish();
}

fn handler_route_outlet_bench(c: &mut Criterion) {
    use webui_protocol::WebUiFragmentRoute;

    let protocol = Protocol::new(WebUIProtocol::new(HashMap::from([
        (
            "index.html".into(),
            FragmentList {
                fragments: vec![WebUIFragment::route_from(WebUiFragmentRoute {
                    path: "/".into(),
                    fragment_id: "app-shell".into(),
                    children: ["", "projects", "*rest"]
                        .into_iter()
                        .map(|path| WebUiFragmentRoute {
                            path: path.into(),
                            fragment_id: "bench-page".into(),
                            exact: true,
                            ..Default::default()
                        })
                        .collect(),
                    ..Default::default()
                })],
                ..Default::default()
            },
        ),
        (
            "app-shell".into(),
            FragmentList {
                fragments: vec![WebUIFragment::outlet()],
                ..Default::default()
            },
        ),
        (
            "bench-page".into(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<p>Page</p>")],
                ..Default::default()
            },
        ),
    ])));
    let handler = WebUIHandler::new();
    let state = Value::Null;
    let mut writer = BenchWriter::new(1024);
    let mut group = c.benchmark_group("handler_route_outlet");
    for path in ["/", "/projects", "/missing"] {
        let options = RenderOptions::new("index.html", path);
        writer.clear();
        handler
            .render(&protocol, &state, &options, &mut writer)
            .unwrap_or_else(|error| panic!("route warmup failed: {error}"));
        group.throughput(Throughput::Bytes(writer.len() as u64));
        group.bench_function(path, |b| {
            b.iter(|| {
                writer.clear();
                handler
                    .render(black_box(&protocol), &state, &options, &mut writer)
                    .unwrap_or_else(|error| panic!("route render failed: {error}"));
            });
        });
    }
    group.finish();
}

criterion_group!(
    benches,
    handler_plugin_fast_bench,
    handler_loop_scaling_bench,
    handler_localized_rows,
    handler_condition_variety_bench,
    handler_nested_components_bench,
    handler_state_depth_bench,
    handler_protocol_construction_bench,
    handler_route_outlet_bench
);
criterion_main!(benches);
