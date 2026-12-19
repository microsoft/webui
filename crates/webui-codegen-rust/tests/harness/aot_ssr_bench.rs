// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Interleaved ABBA Criterion benchmarks comparing AOT generated Rust SSR
//! against runtime `webui-handler` across `serde_json::Value`, `JsonTape`,
//! and `#[derive(WebUIState)]` on a 100-item x 25-field nested component workload.

use std::hint::black_box;

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use webui_codegen_rust_parity as fx;
use webui_handler::plugin::webui::WebUIHydrationPlugin;
use webui_handler::{JsonTapeBuf, Protocol, RenderOptions, ResponseWriter, WebUIHandler};

struct ReuseBytesWriter {
    buf: Vec<u8>,
}

impl ReuseBytesWriter {
    fn with_capacity(cap: usize) -> Self {
        Self {
            buf: Vec::with_capacity(cap),
        }
    }

    fn clear(&mut self) {
        self.buf.clear();
    }
}

impl ResponseWriter for ReuseBytesWriter {
    #[inline]
    fn write(&mut self, content: &str) -> webui_handler::Result<()> {
        self.buf.extend_from_slice(content.as_bytes());
        Ok(())
    }

    webui_handler::bytes_response_writer_methods!(buf);

    #[inline]
    fn end(&mut self) -> webui_handler::Result<()> {
        Ok(())
    }
}

fn bench_todo_100_abba(c: &mut Criterion) {
    let native_state = fx::build_todo_state(100);
    let json_val = fx::build_todo_json_value(&native_state);
    let json_str = serde_json::to_string(&native_state)
        .unwrap_or_else(|e| panic!("failed to serialize benchmark state: {e}"));
    let mut tape_buf = JsonTapeBuf::new();
    let tape = tape_buf
        .parse(&json_str)
        .unwrap_or_else(|e| panic!("failed to parse JsonTape benchmark state: {e}"));

    let proto = Protocol::from_protobuf(fx::TODO_100_PROTO)
        .unwrap_or_else(|e| panic!("failed to decode protocol: {e}"));
    let handler_webui = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
    let handler_plain = WebUIHandler::new();
    let opts = RenderOptions::new("index.html", "/");

    // Verify exact byte parity before timing!
    let mut rt_check = ReuseBytesWriter::with_capacity(256 * 1024);
    handler_webui
        .render(&proto, &native_state, &opts, &mut rt_check)
        .unwrap_or_else(|e| panic!("runtime warmup failed: {e}"));
    let aot_check = fx::todo_100::render_to_bytes(&native_state, &opts)
        .unwrap_or_else(|e| panic!("aot warmup failed: {e}"));
    assert_eq!(
        aot_check, rt_check.buf,
        "AOT and runtime output diverged before benchmark"
    );
    let out_bytes = rt_check.buf.len();

    // ABBA interleaved pass 1 + pass 2 (WebUI hydration plugin, reused buffer)
    let mut group = c.benchmark_group("todo_100_webui_abba");
    group.throughput(Throughput::Bytes(out_bytes as u64));

    for pass in ["pass_A", "pass_B"] {
        // Order flips on pass B for strict ABBA interleaving.
        let cases: &[&str] = if pass == "pass_A" {
            &[
                "1_runtime_serde_value",
                "2_runtime_json_tape",
                "3_runtime_derive_state",
                "4_aot_json_tape",
                "5_aot_derive_state",
                "6_aot_serde_value",
                "7_aot_derive_state_source",
            ]
        } else {
            &[
                "7_aot_derive_state_source",
                "6_aot_serde_value",
                "5_aot_derive_state",
                "4_aot_json_tape",
                "3_runtime_derive_state",
                "2_runtime_json_tape",
                "1_runtime_serde_value",
            ]
        };

        for &case in cases {
            match case {
                "1_runtime_serde_value" => {
                    group.bench_function(BenchmarkId::new(case, pass), |b| {
                        let mut writer = ReuseBytesWriter::with_capacity(out_bytes + 1024);
                        b.iter(|| {
                            writer.clear();
                            handler_webui
                                .render(
                                    black_box(&proto),
                                    black_box(&json_val),
                                    black_box(&opts),
                                    &mut writer,
                                )
                                .unwrap_or_else(|e| panic!("bench failed: {e}"));
                            black_box(writer.buf.len())
                        });
                    });
                }
                "2_runtime_json_tape" => {
                    group.bench_function(BenchmarkId::new(case, pass), |b| {
                        let mut writer = ReuseBytesWriter::with_capacity(out_bytes + 1024);
                        b.iter(|| {
                            writer.clear();
                            handler_webui
                                .render(
                                    black_box(&proto),
                                    black_box(&tape),
                                    black_box(&opts),
                                    &mut writer,
                                )
                                .unwrap_or_else(|e| panic!("bench failed: {e}"));
                            black_box(writer.buf.len())
                        });
                    });
                }
                "3_runtime_derive_state" => {
                    group.bench_function(BenchmarkId::new(case, pass), |b| {
                        let mut writer = ReuseBytesWriter::with_capacity(out_bytes + 1024);
                        b.iter(|| {
                            writer.clear();
                            handler_webui
                                .render(
                                    black_box(&proto),
                                    black_box(&native_state),
                                    black_box(&opts),
                                    &mut writer,
                                )
                                .unwrap_or_else(|e| panic!("bench failed: {e}"));
                            black_box(writer.buf.len())
                        });
                    });
                }
                "4_aot_json_tape" => {
                    group.bench_function(BenchmarkId::new(case, pass), |b| {
                        let mut out = Vec::with_capacity(out_bytes + 1024);
                        b.iter(|| {
                            out.clear();
                            fx::todo_100::render_into_bytes(
                                black_box(&tape),
                                black_box(&opts),
                                &mut out,
                            )
                            .unwrap_or_else(|e| panic!("bench failed: {e}"));
                            black_box(out.len())
                        });
                    });
                }
                "5_aot_derive_state" => {
                    group.bench_function(BenchmarkId::new(case, pass), |b| {
                        let mut out = Vec::with_capacity(out_bytes + 1024);
                        b.iter(|| {
                            out.clear();
                            fx::todo_100::render_into_bytes(
                                black_box(&native_state),
                                black_box(&opts),
                                &mut out,
                            )
                            .unwrap_or_else(|e| panic!("bench failed: {e}"));
                            black_box(out.len())
                        });
                    });
                }
                "6_aot_serde_value" => {
                    group.bench_function(BenchmarkId::new(case, pass), |b| {
                        let mut out = Vec::with_capacity(out_bytes + 1024);
                        b.iter(|| {
                            out.clear();
                            fx::todo_100::render_into_bytes(
                                black_box(&json_val),
                                black_box(&opts),
                                &mut out,
                            )
                            .unwrap_or_else(|e| panic!("bench failed: {e}"));
                            black_box(out.len())
                        });
                    });
                }
                "7_aot_derive_state_source" => {
                    group.bench_function(BenchmarkId::new(case, pass), |b| {
                        let mut out = Vec::with_capacity(out_bytes + 1024);
                        b.iter(|| {
                            out.clear();
                            fx::todo_100::render_state_source_into_bytes(
                                black_box(&native_state),
                                black_box(&opts),
                                &mut out,
                            )
                            .unwrap_or_else(|e| panic!("bench failed: {e}"));
                            black_box(out.len())
                        });
                    });
                }
                _ => {}
            }
        }
    }
    group.finish();

    // Plain SSR (no hydration plugin) ABBA comparison
    let mut rt_plain_check = ReuseBytesWriter::with_capacity(256 * 1024);
    handler_plain
        .render(&proto, &native_state, &opts, &mut rt_plain_check)
        .unwrap_or_else(|e| panic!("plain warmup failed: {e}"));
    let aot_plain_check = fx::todo_100_plain::render_to_bytes(&native_state, &opts)
        .unwrap_or_else(|e| panic!("plain aot warmup failed: {e}"));
    assert_eq!(aot_plain_check, rt_plain_check.buf);
    let plain_bytes = rt_plain_check.buf.len();

    let mut plain_group = c.benchmark_group("todo_100_plain_abba");
    plain_group.throughput(Throughput::Bytes(plain_bytes as u64));

    plain_group.bench_function("runtime_derive_state_A", |b| {
        let mut writer = ReuseBytesWriter::with_capacity(plain_bytes + 1024);
        b.iter(|| {
            writer.clear();
            handler_plain
                .render(
                    black_box(&proto),
                    black_box(&native_state),
                    black_box(&opts),
                    &mut writer,
                )
                .unwrap_or_else(|e| panic!("bench failed: {e}"));
            black_box(writer.buf.len())
        });
    });
    plain_group.bench_function("aot_derive_state_B1", |b| {
        let mut out = Vec::with_capacity(plain_bytes + 1024);
        b.iter(|| {
            out.clear();
            fx::todo_100_plain::render_into_bytes(
                black_box(&native_state),
                black_box(&opts),
                &mut out,
            )
            .unwrap_or_else(|e| panic!("bench failed: {e}"));
            black_box(out.len())
        });
    });
    plain_group.bench_function("aot_derive_state_B2", |b| {
        let mut out = Vec::with_capacity(plain_bytes + 1024);
        b.iter(|| {
            out.clear();
            fx::todo_100_plain::render_into_bytes(
                black_box(&native_state),
                black_box(&opts),
                &mut out,
            )
            .unwrap_or_else(|e| panic!("bench failed: {e}"));
            black_box(out.len())
        });
    });
    plain_group.bench_function("runtime_derive_state_A2", |b| {
        let mut writer = ReuseBytesWriter::with_capacity(plain_bytes + 1024);
        b.iter(|| {
            writer.clear();
            handler_plain
                .render(
                    black_box(&proto),
                    black_box(&native_state),
                    black_box(&opts),
                    &mut writer,
                )
                .unwrap_or_else(|e| panic!("bench failed: {e}"));
            black_box(writer.buf.len())
        });
    });
    plain_group.finish();

    // Fresh per-request allocation comparison (simulating real HTTP handler creating a Vec<u8> per request)
    let mut alloc_group = c.benchmark_group("todo_100_fresh_alloc_abba");
    alloc_group.throughput(Throughput::Bytes(out_bytes as u64));
    alloc_group.bench_function("runtime_derive_fresh_A1", |b| {
        b.iter(|| {
            let mut writer = ReuseBytesWriter::with_capacity(out_bytes + 1024);
            handler_webui
                .render(
                    black_box(&proto),
                    black_box(&native_state),
                    black_box(&opts),
                    &mut writer,
                )
                .unwrap_or_else(|e| panic!("bench failed: {e}"));
            black_box(writer.buf)
        });
    });
    alloc_group.bench_function("aot_derive_fresh_B1", |b| {
        b.iter(|| {
            let bytes = fx::todo_100::render_to_bytes(black_box(&native_state), black_box(&opts))
                .unwrap_or_else(|e| panic!("bench failed: {e}"));
            black_box(bytes)
        });
    });
    alloc_group.bench_function("aot_derive_fresh_B2", |b| {
        b.iter(|| {
            let bytes = fx::todo_100::render_to_bytes(black_box(&native_state), black_box(&opts))
                .unwrap_or_else(|e| panic!("bench failed: {e}"));
            black_box(bytes)
        });
    });
    alloc_group.bench_function("runtime_derive_fresh_A2", |b| {
        b.iter(|| {
            let mut writer = ReuseBytesWriter::with_capacity(out_bytes + 1024);
            handler_webui
                .render(
                    black_box(&proto),
                    black_box(&native_state),
                    black_box(&opts),
                    &mut writer,
                )
                .unwrap_or_else(|e| panic!("bench failed: {e}"));
            black_box(writer.buf)
        });
    });
    alloc_group.finish();
}

criterion_group!(benches, bench_todo_100_abba);
criterion_main!(benches);
