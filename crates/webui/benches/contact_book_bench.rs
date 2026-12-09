// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.
//! End-to-end benchmark for the contact-book-manager example application.
//!
//! Compiles the real contact-book-manager templates into a protocol binary at
//! benchmark time, then measures protocol parsing and handler rendering at
//! different data scales (10 / 100 / 1,000 contacts).
//!
//! Run with: `cargo bench -p microsoft-webui --bench contact_book_bench`

use criterion::{criterion_group, BatchSize, BenchmarkId, Criterion, Throughput};
use serde_json::{json, Value};
use std::hint::black_box;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use webui::server::{serve_request, ServeRequest, ServeResponse};
use webui::{
    build, BuildOptions, CssStrategy, JsonTapeBuf, OwnedJsonTape, ResponseWriter, StateSource,
    WebUIHandler, WebUIState,
};
use webui_handler::plugin::fast_v2::FastV2HydrationPlugin;
use webui_handler::plugin::webui::WebUIHydrationPlugin;
use webui_handler::{Protocol, RenderOptions};
use webui_protocol::WebUIProtocol;

/// Contact counts to benchmark.
const CONTACT_COUNTS: &[usize] = &[10, 100, 1000];

/// Request path rendered by every benchmark.
///
/// The `/contacts` route renders `cb-page-contacts`, which loops over the full
/// `filteredContacts` array. The root `/` route renders `cb-page-dashboard`,
/// which only ever emits the five most recent contacts, so its output does not
/// scale with [`CONTACT_COUNTS`] and cannot measure list rendering.
const REQUEST_PATH: &str = "/contacts";

/// Measurement time per benchmark — 30 s gives criterion enough samples for
/// stable statistics even at the 1,000-contact scale.
const MEASUREMENT_TIME: Duration = Duration::from_secs(30);

/// Minimum time to spend collecting samples for the summary table.
const SUMMARY_MIN_TIME: Duration = Duration::from_secs(3);

/// Measured bytes of HTML output per contact on [`REQUEST_PATH`] (no plugin).
/// Used to pre-allocate the writer buffer: `count * BYTES_PER_CONTACT + BASE_HTML_BYTES`.
///
/// `cb-page-contacts` renders one `cb-contact-card` per contact with 12 dynamic
/// attributes each, measuring ~2,422 B/contact; rounded up for headroom.
const BYTES_PER_CONTACT: usize = 2_432;

/// Same as [`BYTES_PER_CONTACT`] but with the hydration plugin, which adds
/// binding markers per signal and loop. Measured ~3,651 B/contact.
const BYTES_PER_CONTACT_WITH_PLUGIN: usize = 3_712;

/// Approximate size of the static HTML shell (head, header, sidebar, chrome)
/// that is independent of the contact count. Measured ~9,787 B.
const BASE_HTML_BYTES: usize = 12_288;

/// Same as [`BASE_HTML_BYTES`] but for plugin output which includes extra
/// hydration scaffolding in the shell. Measured ~21,314 B.
const BASE_HTML_BYTES_WITH_PLUGIN: usize = 24_576;

/// Extra headroom added to the bench writer beyond the warmup-measured size,
/// so the buffer is never reallocated during timed iterations. Rendering is
/// deterministic, so the timed output matches the warmup byte-for-byte and this
/// headroom only absorbs incidental drift.
const WRITER_HEADROOM: usize = 1_024;

/// Largest scale in [`CONTACT_COUNTS`], used to size the summary writer.
const MAX_CONTACT_COUNT: usize = {
    let mut max = 0;
    let mut idx = 0;
    while idx < CONTACT_COUNTS.len() {
        if CONTACT_COUNTS[idx] > max {
            max = CONTACT_COUNTS[idx];
        }
        idx += 1;
    }
    max
};

/// Initial capacity for the summary writer, sized for the largest render the
/// summary pass performs (1,000 contacts with the plugin, ~3.5 MiB). The writer
/// is reused across scenarios via `clear()`, so one allocation covers them all.
const SUMMARY_WRITER_CAPACITY: usize =
    MAX_CONTACT_COUNT * BYTES_PER_CONTACT_WITH_PLUGIN + BASE_HTML_BYTES_WITH_PLUGIN;

/// Expected upper bound of samples collected per summary scenario.
/// Used only for `Vec::with_capacity` — does not limit collection.
const EXPECTED_SUMMARY_SAMPLES: usize = 500;

/// Number of warmup iterations before collecting parse samples.
const PARSE_WARMUP_ITERATIONS: usize = 10;

/// Number of warmup iterations before collecting render samples.
const RENDER_WARMUP_ITERATIONS: usize = 3;

/// Maximum number of recent contacts shown on the dashboard page.
const MAX_RECENT_CONTACTS: usize = 5;

#[derive(Clone, Copy, Debug)]
enum RenderPlugin {
    None,
    WebUI,
    FastV2,
}

impl RenderPlugin {
    fn handler(self) -> WebUIHandler {
        match self {
            Self::None => WebUIHandler::new(),
            Self::WebUI => WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new())),
            Self::FastV2 => WebUIHandler::with_plugin(|| Box::new(FastV2HydrationPlugin::new())),
        }
    }
}

// ---------------------------------------------------------------------------
// Bench writer — captures rendered HTML into a pre-allocated buffer
// ---------------------------------------------------------------------------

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

// ---------------------------------------------------------------------------
// Realistic contact state generators
// ---------------------------------------------------------------------------

const FIRST_NAMES: &[&str] = &[
    "Sarah", "Marcus", "Yuki", "Priya", "James", "Amara", "Luis", "Emma", "David", "Fatima",
    "Carlos", "Aisha", "Ryan", "Sofia", "Kenji", "Olivia", "Mateo", "Ava", "Noah", "Mia",
];

const LAST_NAMES: &[&str] = &[
    "Chen",
    "Johnson",
    "Tanaka",
    "Sharma",
    "O'Brien",
    "Okafor",
    "Ramirez",
    "Lindström",
    "Kim",
    "Al-Hassan",
    "Mendoza",
    "Patel",
    "Mitchell",
    "Andersson",
    "Watanabe",
    "Garcia",
    "Smith",
    "Williams",
    "Brown",
    "Jones",
];

const COMPANIES: &[&str] = &[
    "Contoso Ltd",
    "Fabrikam Inc",
    "Northwind Traders",
    "Adventure Works",
    "Ramirez Photography",
    "Patel & Associates",
    "Watanabe Martial Arts",
    "",
];

const GROUPS: &[&str] = &["Family", "Work", "Friends", "Other"];

const AVATAR_COLORS: &[&str] = &[
    "#4A90D9", "#E67E22", "#2ECC71", "#9B59B6", "#3498DB", "#E74C3C", "#1ABC9C", "#F39C12",
    "#8E44AD", "#16A085", "#D35400", "#2980B9", "#27AE60", "#C0392B", "#7F8C8D",
];

const CITIES: &[&str] = &[
    "Seattle, WA 98101",
    "Portland, OR 97201",
    "San Francisco, CA 94103",
    "Austin, TX 78701",
    "Boston, MA 02108",
    "Atlanta, GA 30301",
    "Miami, FL 33101",
    "New York, NY 10007",
    "Chicago, IL 60601",
    "Denver, CO 80201",
];

fn generate_contact(idx: usize) -> Value {
    let first = FIRST_NAMES[idx % FIRST_NAMES.len()];
    let last = LAST_NAMES[idx % LAST_NAMES.len()];
    let initials = format!("{}{}", &first[..1], &last.chars().next().unwrap_or('?'));
    let company = COMPANIES[idx % COMPANIES.len()];
    let group = GROUPS[idx % GROUPS.len()];
    let color = AVATAR_COLORS[idx % AVATAR_COLORS.len()];
    let city = CITIES[idx % CITIES.len()];
    let favorite = idx.is_multiple_of(3);

    json!({
        "id": (idx + 1).to_string(),
        "firstName": first,
        "lastName": last,
        "email": format!("{}.{}@example.com", first.to_lowercase(), last.to_lowercase()),
        "phone": format!("+1 (555) {:03}-{:04}", (idx * 111) % 1000, (idx * 1234) % 10000),
        "company": company,
        "group": group,
        "favorite": favorite,
        "initials": initials,
        "avatarColor": color,
        "notes": if idx.is_multiple_of(2) { format!("Contact note for {} {}", first, last) } else { String::new() },
        "address": format!("{} {} St, {}", (idx + 1) * 100, first, city),
    })
}

fn build_contact_state(contact_count: usize) -> Value {
    let contacts: Vec<Value> = (0..contact_count).map(generate_contact).collect();

    let favorites: Vec<Value> = contacts
        .iter()
        .filter(|c| c["favorite"] == json!(true))
        .cloned()
        .collect();
    let favorite_count = favorites.len();

    let recent_count = std::cmp::min(MAX_RECENT_CONTACTS, contact_count);
    let recent: Vec<Value> = contacts[contact_count.saturating_sub(recent_count)..].to_vec();

    json!({
        "page": "contacts",
        "searchQuery": "",
        "activeGroup": "all",
        "groups": GROUPS,
        "totalContacts": contact_count,
        "totalFavorites": favorite_count,
        "totalGroups": GROUPS.len(),
        "contacts": contacts,
        "filteredContacts": contacts,
        "recentContacts": recent,
        "favoriteContacts": favorites,
        "selectedContact": null
    })
}

#[derive(Clone, WebUIState)]
#[webui(crate = "webui", rename_all = "camelCase")]
struct TypedContact {
    address: String,
    avatar_color: &'static str,
    company: &'static str,
    email: String,
    favorite: bool,
    first_name: &'static str,
    group: &'static str,
    id: String,
    initials: String,
    last_name: &'static str,
    notes: String,
    phone: String,
}

#[derive(WebUIState)]
#[webui(crate = "webui", rename_all = "camelCase")]
struct TypedContactBookState {
    active_group: &'static str,
    contacts: Vec<TypedContact>,
    favorite_contacts: Vec<TypedContact>,
    filtered_contacts: Vec<TypedContact>,
    groups: &'static [&'static str],
    page: &'static str,
    recent_contacts: Vec<TypedContact>,
    search_query: &'static str,
    selected_contact: Option<TypedContact>,
    total_contacts: usize,
    total_favorites: usize,
    total_groups: usize,
}

fn generate_typed_contact(idx: usize) -> TypedContact {
    let first = FIRST_NAMES[idx % FIRST_NAMES.len()];
    let last = LAST_NAMES[idx % LAST_NAMES.len()];
    let initials = format!("{}{}", &first[..1], &last.chars().next().unwrap_or('?'));
    let company = COMPANIES[idx % COMPANIES.len()];
    let group = GROUPS[idx % GROUPS.len()];
    let color = AVATAR_COLORS[idx % AVATAR_COLORS.len()];
    let city = CITIES[idx % CITIES.len()];
    let favorite = idx.is_multiple_of(3);

    TypedContact {
        address: format!("{} {} St, {}", (idx + 1) * 100, first, city),
        avatar_color: color,
        company,
        email: format!(
            "{}.{}@example.com",
            first.to_lowercase(),
            last.to_lowercase()
        ),
        favorite,
        first_name: first,
        group,
        id: (idx + 1).to_string(),
        initials,
        last_name: last,
        notes: if idx.is_multiple_of(2) {
            format!("Contact note for {} {}", first, last)
        } else {
            String::new()
        },
        phone: format!(
            "+1 (555) {:03}-{:04}",
            (idx * 111) % 1000,
            (idx * 1234) % 10000
        ),
    }
}

fn build_typed_contact_state(contact_count: usize) -> TypedContactBookState {
    let contacts: Vec<TypedContact> = (0..contact_count).map(generate_typed_contact).collect();
    let favorites: Vec<TypedContact> = contacts.iter().filter(|c| c.favorite).cloned().collect();
    let favorite_count = favorites.len();
    let recent_count = std::cmp::min(MAX_RECENT_CONTACTS, contact_count);
    let recent: Vec<TypedContact> = contacts[contact_count.saturating_sub(recent_count)..].to_vec();

    TypedContactBookState {
        active_group: "all",
        filtered_contacts: contacts.clone(),
        contacts,
        favorite_contacts: favorites,
        groups: GROUPS,
        page: "contacts",
        recent_contacts: recent,
        search_query: "",
        selected_contact: None,
        total_contacts: contact_count,
        total_favorites: favorite_count,
        total_groups: GROUPS.len(),
    }
}

// ---------------------------------------------------------------------------
// Build protocol from the contact-book-manager example app
// ---------------------------------------------------------------------------

fn contact_book_app_dir() -> PathBuf {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest
        .join("..")
        .join("..")
        .join("examples")
        .join("app")
        .join("contact-book-manager")
        .join("src")
}

/// Builds the protocol binary from the live contact-book-manager source.
///
/// This compiles the real templates at benchmark time — there is no cached
/// `.pb` file. Any change to `examples/app/contact-book-manager/src/` is
/// automatically reflected in the next benchmark run, making regressions and
/// improvements traceable to specific template changes.
fn build_contact_book_protocol() -> (Protocol, Vec<u8>) {
    let app_dir = contact_book_app_dir();
    assert!(
        app_dir.join("index.html").exists(),
        "contact-book-manager source not found at {}",
        app_dir.display()
    );

    let result = build(BuildOptions {
        app_dir,
        entry: "index.html".to_string(),
        css: CssStrategy::Style,
        ..BuildOptions::default()
    })
    .expect("failed to build contact-book-manager protocol");

    let bytes = result.protocol_bytes.clone();
    (Protocol::new(result.protocol), bytes)
}

// ---------------------------------------------------------------------------
// One-time setup: build protocol + generate all state sizes up-front
// ---------------------------------------------------------------------------

struct BenchFixture {
    protocol: Protocol,
    protocol_bytes: Vec<u8>,
    states: Vec<(usize, Value)>,
    typed_states: Vec<(usize, TypedContactBookState)>,
    json_states: Vec<(usize, String, OwnedJsonTape)>,
}

fn setup() -> BenchFixture {
    let (protocol, protocol_bytes) = build_contact_book_protocol();
    let states: Vec<(usize, Value)> = CONTACT_COUNTS
        .iter()
        .map(|&n| (n, build_contact_state(n)))
        .collect();
    let typed_states = CONTACT_COUNTS
        .iter()
        .map(|&n| (n, build_typed_contact_state(n)))
        .collect();
    let json_states = states
        .iter()
        .map(|(n, value)| {
            let raw = serde_json::to_string(value).expect("serialize contact state");
            let tape = OwnedJsonTape::parse_str(&raw).expect("parse contact state into tape");
            (*n, raw, tape)
        })
        .collect();
    BenchFixture {
        protocol,
        protocol_bytes,
        states,
        typed_states,
        json_states,
    }
}

// ---------------------------------------------------------------------------
// Benchmark: Protocol deserialization
// ---------------------------------------------------------------------------

fn protocol_deserialization_bench(c: &mut Criterion) {
    let fixture = setup();
    let mut group = c.benchmark_group("contact_book_protocol_parse");
    group.measurement_time(MEASUREMENT_TIME);

    group.throughput(Throughput::Bytes(fixture.protocol_bytes.len() as u64));

    group.bench_function("from_protobuf", |b| {
        b.iter(|| {
            let protocol = WebUIProtocol::from_protobuf(black_box(&fixture.protocol_bytes))
                .expect("protocol deserialization failed");
            black_box(&protocol);
        });
    });

    group.bench_function("runtime_protocol", |b| {
        b.iter(|| {
            let protocol = Protocol::from_protobuf(black_box(&fixture.protocol_bytes))
                .expect("runtime protocol preparation failed");
            black_box(&protocol);
        });
    });

    group.finish();
}

// ---------------------------------------------------------------------------
// Benchmark: Handler rendering (no plugin) at different contact counts
// ---------------------------------------------------------------------------

fn handler_rendering_bench(c: &mut Criterion) {
    handler_rendering_for_plugin(c, "contact_book_contacts_render", RenderPlugin::None);
}

fn handler_rendering_native_bench(c: &mut Criterion) {
    handler_rendering_for_plugin(
        c,
        "contact_book_contacts_render_webui_plugin",
        RenderPlugin::WebUI,
    );
}

fn handler_rendering_with_plugin_bench(c: &mut Criterion) {
    handler_rendering_for_plugin(
        c,
        "contact_book_contacts_render_fast_plugin",
        RenderPlugin::FastV2,
    );
}

fn handler_rendering_for_plugin(c: &mut Criterion, name: &str, plugin: RenderPlugin) {
    let fixture = setup();
    let mut group = c.benchmark_group(name);
    group.measurement_time(MEASUREMENT_TIME);

    for (count, state) in &fixture.states {
        let handler = plugin.handler();
        let capacity = match plugin {
            RenderPlugin::None | RenderPlugin::WebUI => count * BYTES_PER_CONTACT + BASE_HTML_BYTES,
            RenderPlugin::FastV2 => {
                count * BYTES_PER_CONTACT_WITH_PLUGIN + BASE_HTML_BYTES_WITH_PLUGIN
            }
        };
        let mut warmup_writer = BenchWriter::new(capacity);
        handler
            .render(
                &fixture.protocol,
                state,
                &RenderOptions::new("index.html", REQUEST_PATH),
                &mut warmup_writer,
            )
            .unwrap_or_else(|e| {
                panic!("{plugin:?} warmup render failed for {count} contacts: {e}")
            });
        if matches!(plugin, RenderPlugin::WebUI) {
            assert!(
                warmup_writer.output.contains("id=\"webui-data\""),
                "native benchmark must include the WebUI hydration bootstrap"
            );
        }
        group.throughput(Throughput::Bytes(warmup_writer.len() as u64));

        group.bench_with_input(BenchmarkId::new("contacts", count), state, |b, state| {
            let h = plugin.handler();
            let mut w = BenchWriter::new(warmup_writer.len() + WRITER_HEADROOM);

            b.iter(|| {
                w.clear();
                h.render(
                    black_box(&fixture.protocol),
                    black_box(state),
                    &RenderOptions::new("index.html", REQUEST_PATH),
                    &mut w,
                )
                .unwrap_or_else(|e| panic!("{plugin:?} render failed for {count} contacts: {e}"));
            });
        });
    }

    group.finish();
}

fn server_request_bench(c: &mut Criterion) {
    let fixture = setup();
    let handler = RenderPlugin::WebUI.handler();
    let request = ServeRequest::new(RenderOptions::new("index.html", REQUEST_PATH), false, "");
    let mut group = c.benchmark_group("contact_book_server_request");
    group.measurement_time(MEASUREMENT_TIME);

    for (count, state) in &fixture.states {
        let response = serve_request(&fixture.protocol, &handler, state.clone(), &request)
            .unwrap_or_else(|error| panic!("server request warmup failed: {error}"));
        let ServeResponse::Html(html) = response else {
            panic!("full-document server request returned a partial response");
        };
        assert!(html.contains("id=\"webui-data\""));
        group.throughput(Throughput::Bytes(html.len() as u64));
        group.bench_with_input(BenchmarkId::new("contacts", count), state, |b, state| {
            b.iter_batched(
                || state.clone(),
                |state| {
                    let response = serve_request(
                        black_box(&fixture.protocol),
                        black_box(&handler),
                        state,
                        black_box(&request),
                    )
                    .unwrap_or_else(|error| panic!("server request render failed: {error}"));
                    match response {
                        ServeResponse::Html(html) => black_box(html.len()),
                        ServeResponse::Json(_) => panic!("full-document request returned JSON"),
                    }
                },
                BatchSize::PerIteration,
            );
        });
    }
    group.finish();
}

fn state_source_comparison_bench(c: &mut Criterion) {
    let fixture = setup();
    let mut group = c.benchmark_group("contact_book_state_sources");
    group.measurement_time(Duration::from_secs(5));

    let handler = RenderPlugin::WebUI.handler();
    let options = RenderOptions::new("index.html", REQUEST_PATH);

    for idx in 0..fixture.states.len() {
        let (count, value_state) = &fixture.states[idx];
        let (_, typed_state) = &fixture.typed_states[idx];
        let (_, raw_json, owned_tape) = &fixture.json_states[idx];

        let mut warmup =
            BenchWriter::new(count * BYTES_PER_CONTACT_WITH_PLUGIN + BASE_HTML_BYTES_WITH_PLUGIN);
        handler
            .render(&fixture.protocol, value_state, &options, &mut warmup)
            .expect("value warmup");
        group.throughput(Throughput::Bytes(warmup.len() as u64));

        group.bench_with_input(
            BenchmarkId::new("render_webui_typed", count),
            typed_state,
            |b, state| {
                let mut w = BenchWriter::new(warmup.len() + WRITER_HEADROOM);
                b.iter(|| {
                    w.clear();
                    handler
                        .render(
                            black_box(&fixture.protocol),
                            black_box(state),
                            &options,
                            &mut w,
                        )
                        .expect("typed render failed");
                });
            },
        );

        group.bench_with_input(
            BenchmarkId::new("render_webui_tape", count),
            owned_tape,
            |b, owned| {
                let mut w = BenchWriter::new(warmup.len() + WRITER_HEADROOM);
                b.iter(|| {
                    w.clear();
                    let tape = owned.as_tape();
                    handler
                        .render(
                            black_box(&fixture.protocol),
                            black_box(&tape),
                            &options,
                            &mut w,
                        )
                        .expect("tape render failed");
                });
            },
        );

        group.bench_with_input(
            BenchmarkId::new("parse_and_render_value", count),
            raw_json,
            |b, raw| {
                let mut w = BenchWriter::new(warmup.len() + WRITER_HEADROOM);
                b.iter(|| {
                    w.clear();
                    let parsed: Value =
                        serde_json::from_str(black_box(raw)).expect("serde_json parse failed");
                    handler
                        .render(black_box(&fixture.protocol), &parsed, &options, &mut w)
                        .expect("value render failed");
                });
            },
        );

        group.bench_with_input(
            BenchmarkId::new("parse_and_render_tape", count),
            raw_json,
            |b, raw| {
                let mut w = BenchWriter::new(warmup.len() + WRITER_HEADROOM);
                let mut tape_buf = JsonTapeBuf::new();
                b.iter(|| {
                    w.clear();
                    let tape = tape_buf.parse(black_box(raw)).expect("tape parse failed");
                    handler
                        .render(black_box(&fixture.protocol), &tape, &options, &mut w)
                        .expect("tape render failed");
                });
            },
        );

        group.bench_with_input(
            BenchmarkId::new("build_and_render_value", count),
            count,
            |b, &n| {
                let mut w = BenchWriter::new(warmup.len() + WRITER_HEADROOM);
                b.iter(|| {
                    w.clear();
                    let state = build_contact_state(black_box(n));
                    handler
                        .render(black_box(&fixture.protocol), &state, &options, &mut w)
                        .expect("build+render value failed");
                });
            },
        );

        group.bench_with_input(
            BenchmarkId::new("build_and_render_typed", count),
            count,
            |b, &n| {
                let mut w = BenchWriter::new(warmup.len() + WRITER_HEADROOM);
                b.iter(|| {
                    w.clear();
                    let state = build_typed_contact_state(black_box(n));
                    handler
                        .render(black_box(&fixture.protocol), &state, &options, &mut w)
                        .expect("build+render typed failed");
                });
            },
        );
    }

    group.finish();
}

// ---------------------------------------------------------------------------
// Criterion harness
// ---------------------------------------------------------------------------

criterion_group!(
    benches,
    protocol_deserialization_bench,
    handler_rendering_bench,
    handler_rendering_native_bench,
    handler_rendering_with_plugin_bench,
    server_request_bench,
    state_source_comparison_bench,
);

// ---------------------------------------------------------------------------
// Summary table — performance report printed after criterion finishes
// ---------------------------------------------------------------------------

struct SummaryRow {
    name: String,
    iterations: usize,
    samples_ms: Vec<f64>,
    output_bytes: usize,
}

impl SummaryRow {
    fn avg(&self) -> f64 {
        self.samples_ms.iter().sum::<f64>() / self.samples_ms.len() as f64
    }

    fn min(&self) -> f64 {
        self.samples_ms
            .iter()
            .cloned()
            .reduce(f64::min)
            .unwrap_or(0.0)
    }

    fn max(&self) -> f64 {
        self.samples_ms
            .iter()
            .cloned()
            .reduce(f64::max)
            .unwrap_or(0.0)
    }

    fn percentile(&self, p: f64) -> f64 {
        if self.samples_ms.is_empty() {
            return 0.0;
        }
        let mut sorted = self.samples_ms.clone();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let raw = (p / 100.0 * (sorted.len() - 1) as f64).round().max(0.0);
        // raw is non-negative and bounded by sorted.len()-1, so the cast is safe.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let idx = (raw as usize).min(sorted.len() - 1);
        sorted[idx]
    }

    fn iqr(&self) -> f64 {
        self.percentile(75.0) - self.percentile(25.0)
    }

    fn std_dev(&self) -> f64 {
        let avg = self.avg();
        let variance = self
            .samples_ms
            .iter()
            .map(|s| (s - avg).powi(2))
            .sum::<f64>()
            / self.samples_ms.len() as f64;
        variance.sqrt()
    }

    fn dev_pct(&self) -> f64 {
        let avg = self.avg();
        if avg == 0.0 {
            return 0.0;
        }
        (self.std_dev() / avg) * 100.0
    }
}

fn collect_parse_samples(name: &str, bytes: &[u8]) -> SummaryRow {
    for _ in 0..PARSE_WARMUP_ITERATIONS {
        let _ = WebUIProtocol::from_protobuf(black_box(bytes));
    }

    let mut samples = Vec::with_capacity(EXPECTED_SUMMARY_SAMPLES);
    let deadline = Instant::now() + SUMMARY_MIN_TIME;

    while Instant::now() < deadline {
        let start = Instant::now();
        let protocol =
            WebUIProtocol::from_protobuf(black_box(bytes)).expect("parse failed in summary pass");
        black_box(&protocol);
        samples.push(start.elapsed().as_secs_f64() * 1000.0);
    }

    SummaryRow {
        name: name.to_string(),
        iterations: samples.len(),
        samples_ms: samples,
        output_bytes: bytes.len(),
    }
}

fn collect_render_samples<S: StateSource + ?Sized>(
    name: &str,
    protocol: &Protocol,
    state: &S,
    plugin: RenderPlugin,
) -> SummaryRow {
    // Warm up — also measures output size
    let handler = plugin.handler();
    let mut writer = BenchWriter::new(SUMMARY_WRITER_CAPACITY);
    for _ in 0..RENDER_WARMUP_ITERATIONS {
        writer.clear();
        handler
            .render(
                protocol,
                state,
                &RenderOptions::new("index.html", REQUEST_PATH),
                &mut writer,
            )
            .expect("warmup failed in summary pass");
    }
    let output_bytes = writer.len();

    // Collect timing samples
    let mut samples = Vec::with_capacity(EXPECTED_SUMMARY_SAMPLES);
    let deadline = Instant::now() + SUMMARY_MIN_TIME;

    while Instant::now() < deadline {
        writer.clear();
        let start = Instant::now();
        handler
            .render(
                black_box(protocol),
                black_box(state),
                &RenderOptions::new("index.html", REQUEST_PATH),
                &mut writer,
            )
            .expect("render failed in summary pass");
        samples.push(start.elapsed().as_secs_f64() * 1000.0);
    }

    SummaryRow {
        name: name.to_string(),
        iterations: samples.len(),
        samples_ms: samples,
        output_bytes,
    }
}

fn print_summary(rows: &[SummaryRow]) {
    let width = 100;
    let border = "=".repeat(width);
    let dash = "-".repeat(width);

    eprintln!();
    eprintln!(
        "{:=^width$}",
        " WebUI Contact Book — Performance Summary ",
        width = width
    );
    eprintln!(
        "{:<24} {:>6} {:>9} {:>9} {:>9} {:>6} {:>9} {:>9} {:>9} {:>9} {:>9}",
        "Story", "Iters", "Avg(ms)", "Min", "Max", "Dev%", "P50", "P90", "P99", "IQR", "Bytes"
    );
    eprintln!("{dash}");

    for row in rows {
        eprintln!(
            "{:<24} {:>6} {:>9.2} {:>9.2} {:>9.2} {:>5.1}% {:>9.2} {:>9.2} {:>9.2} {:>9.2} {:>9}",
            row.name,
            row.iterations,
            row.avg(),
            row.min(),
            row.max(),
            row.dev_pct(),
            row.percentile(50.0),
            row.percentile(90.0),
            row.percentile(99.0),
            row.iqr(),
            row.output_bytes,
        );
    }

    eprintln!("{border}");
    eprintln!("IQR = P75 − P25 (lower means more consistent)");
    eprintln!("All times in milliseconds");
    eprintln!("{border}");
}

fn run_summary_pass(fixture: &BenchFixture) {
    let mut rows = Vec::new();

    rows.push(collect_parse_samples(
        "ProtocolParse",
        &fixture.protocol_bytes,
    ));

    for (prefix, plugin) in [
        ("Render", RenderPlugin::None),
        ("RenderFAST", RenderPlugin::FastV2),
        ("RenderWebUI", RenderPlugin::WebUI),
    ] {
        for (count, state) in &fixture.states {
            rows.push(collect_render_samples(
                &format!("{prefix}/{count}"),
                &fixture.protocol,
                state,
                plugin,
            ));
        }
    }

    for (prefix, plugin) in [
        ("RenderTyped", RenderPlugin::None),
        ("RenderWebUITyped", RenderPlugin::WebUI),
    ] {
        for (count, state) in &fixture.typed_states {
            rows.push(collect_render_samples(
                &format!("{prefix}/{count}"),
                &fixture.protocol,
                state,
                plugin,
            ));
        }
    }

    for (prefix, plugin) in [
        ("RenderTape", RenderPlugin::None),
        ("RenderWebUITape", RenderPlugin::WebUI),
    ] {
        for (count, _, owned) in &fixture.json_states {
            let tape = owned.as_tape();
            rows.push(collect_render_samples(
                &format!("{prefix}/{count}"),
                &fixture.protocol,
                &tape,
                plugin,
            ));
        }
    }

    print_summary(&rows);
}

/// Fails fast when the benchmark renders a route whose output does not grow
/// with the contact count.
///
/// Renders [`CONTACT_COUNTS`] in ascending order and requires strictly
/// increasing output. A route that ignores `contacts`/`filteredContacts` —
/// such as the dashboard, which caps its list at [`MAX_RECENT_CONTACTS`] —
/// produces a flat byte count and is rejected here instead of silently
/// reporting meaningless scaling numbers.
fn validate_output_scales_with_contacts(fixture: &BenchFixture) {
    let handler = WebUIHandler::new();
    let webui_handler = RenderPlugin::WebUI.handler();
    let options = RenderOptions::new("index.html", REQUEST_PATH);
    let mut previous_bytes = 0;

    for idx in 0..fixture.states.len() {
        let (count, state) = &fixture.states[idx];
        let (_, typed_state) = &fixture.typed_states[idx];
        let (_, _, owned_tape) = &fixture.json_states[idx];
        let tape = owned_tape.as_tape();

        let cap = count * BYTES_PER_CONTACT + BASE_HTML_BYTES;
        let mut writer = BenchWriter::new(cap);
        handler
            .render(&fixture.protocol, state, &options, &mut writer)
            .unwrap_or_else(|e| panic!("validation render failed for {count} contacts: {e}"));

        let mut typed_writer = BenchWriter::new(cap);
        handler
            .render(&fixture.protocol, typed_state, &options, &mut typed_writer)
            .unwrap_or_else(|e| panic!("typed validation render failed for {count} contacts: {e}"));
        assert_eq!(
            typed_writer.output, writer.output,
            "typed StateSource HTML diverged from Value at {count} contacts"
        );

        let mut tape_writer = BenchWriter::new(cap);
        handler
            .render(&fixture.protocol, &tape, &options, &mut tape_writer)
            .unwrap_or_else(|e| panic!("tape validation render failed for {count} contacts: {e}"));
        assert_eq!(
            tape_writer.output, writer.output,
            "JsonTape HTML diverged from Value at {count} contacts"
        );

        let webui_cap = count * BYTES_PER_CONTACT_WITH_PLUGIN + BASE_HTML_BYTES_WITH_PLUGIN;
        let mut webui_value = BenchWriter::new(webui_cap);
        webui_handler
            .render(&fixture.protocol, state, &options, &mut webui_value)
            .unwrap_or_else(|e| panic!("webui value render failed for {count} contacts: {e}"));
        let mut webui_typed = BenchWriter::new(webui_cap);
        webui_handler
            .render(&fixture.protocol, typed_state, &options, &mut webui_typed)
            .unwrap_or_else(|e| panic!("webui typed render failed for {count} contacts: {e}"));
        assert_eq!(
            webui_typed.output, webui_value.output,
            "typed StateSource WebUI HTML/#webui-data diverged from Value at {count} contacts"
        );
        let mut webui_tape = BenchWriter::new(webui_cap);
        webui_handler
            .render(&fixture.protocol, &tape, &options, &mut webui_tape)
            .unwrap_or_else(|e| panic!("webui tape render failed for {count} contacts: {e}"));
        assert_eq!(
            webui_tape.output, webui_value.output,
            "JsonTape WebUI HTML/#webui-data diverged from Value at {count} contacts"
        );

        assert!(
            writer.len() > previous_bytes,
            "benchmark route {REQUEST_PATH} does not scale with the contact count: \
             {count} contacts produced {} bytes, which is not more than the {previous_bytes} \
             bytes produced by the previous, smaller scale",
            writer.len(),
        );
        previous_bytes = writer.len();
    }
}

// ---------------------------------------------------------------------------
// Custom main — runs criterion then prints the summary table
// ---------------------------------------------------------------------------

fn main() {
    let fixture = setup();
    validate_output_scales_with_contacts(&fixture);

    // Run criterion benchmarks (handles --test, filters, etc.)
    benches();

    // Print summary table unless running in --test mode
    let is_test_mode = std::env::args().any(|a| a == "--test");
    if !is_test_mode {
        let fixture = setup();
        run_summary_pass(&fixture);
    }
}
