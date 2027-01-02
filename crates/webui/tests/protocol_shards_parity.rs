// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Byte-for-byte differential parity tests proving sharded `Protocol` matches
//! monolithic `Protocol` across full SSR, partial navigation, monolithic-Page-1
//! -> sharded-SW-Page-2 inventory handoff, cross-shard `<if lazy>`, streaming
//! DPU under concurrent eviction, and LRU reservation pinning.

use std::fs;
use std::sync::Arc;

use serde_json::json;
use tempfile::TempDir;
use webui::{
    build, BuildOptions, CssStrategy, DomStrategy, HandlerError, Plugin, Protocol,
    ProtocolShardOptions, RenderOptions, ResponseWriter, SessionOptions, StreamingSession,
    WebUIHandler,
};
use webui_handler::plugin::webui::WebUIHydrationPlugin;
use webui_handler::shards::ShardPlanMode;

struct StringWriter(String);

impl ResponseWriter for StringWriter {
    fn write(&mut self, content: &str) -> webui_handler::Result<()> {
        self.0.push_str(content);
        Ok(())
    }

    fn end(&mut self) -> webui_handler::Result<()> {
        Ok(())
    }
}

fn create_multi_workspace_fixture() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    let files = [
        (
            "index.html",
            r#"<!DOCTYPE html><html><head><title>App</title></head><body><route path="/" component="app-shell"><route path="/mail" component="mail-page" pending="app-skeleton"></route><route path="/calendar" component="calendar-page"></route><route path="/settings" component="settings-page"></route></route></body></html>"#,
        ),
        (
            "app-shell.html",
            r#"<template><header>Nav</header><if condition="showSettings" lazy><settings-page></settings-page></if><if condition="showOverlay" lazy><quick-overlay></quick-overlay></if><outlet></outlet></template>"#,
        ),
        ("app-shell.css", "app-shell { display: block; }"),
        (
            "app-skeleton.html",
            "<template><div class=\"skel\">Loading...</div></template>",
        ),
        (
            "mail-page.html",
            r#"<template><shared-badge text="{{badge}}"></shared-badge><virtual-rows items="{{rows}}"></virtual-rows><boundary name="inbox" defer><fallback><p>Loading mail...</p></fallback><p class="inbox">Mail {{inbox}}</p></boundary></template>"#,
        ),
        (
            "virtual-rows.html",
            r#"<template><for each="row in items" virtual="fixed" virtual-row-size="24px"><div key="{{row.id}}">{{row.label}}</div></for></template>"#,
        ),
        (
            "virtual-rows.ts",
            "import { WebUIElement, observable } from '@microsoft/webui-framework';\nexport class VirtualRows extends WebUIElement { @observable items: Array<{ id: string; label: string }> = []; }\n",
        ),
        ("mail-page.css", ".inbox { color: navy; }"),
        (
            "calendar-page.html",
            r#"<template><shared-badge text="{{badge}}"></shared-badge><p class="cal">Calendar {{events}}</p></template>"#,
        ),
        ("calendar-page.css", ".cal { color: teal; }"),
        (
            "settings-page.html",
            r#"<template><p class="prefs">Settings {{theme}}</p></template>"#,
        ),
        ("settings-page.css", ".prefs { color: gray; }"),
        (
            "quick-overlay.html",
            "<template><aside class=\"ov\">Quick Overlay {{note}}</aside></template>",
        ),
        ("quick-overlay.css", ".ov { position: fixed; }"),
        (
            "shared-badge.html",
            "<template><span class=\"badge\">{{text}}</span></template>",
        ),
        ("shared-badge.css", ".badge { font-weight: bold; }"),
    ];
    for (name, content) in files {
        fs::write(dir.path().join(name), content).expect("write fixture");
    }
    dir
}

fn render_doc(
    handler: &WebUIHandler,
    protocol: &Protocol,
    state: &serde_json::Value,
    path: &str,
) -> Result<String, HandlerError> {
    let mut out = StringWriter(String::new());
    handler.render(
        protocol,
        state,
        &RenderOptions::new("index.html", path),
        &mut out,
    )?;
    Ok(out.0)
}

fn extract_webui_data_json(html: &str) -> serde_json::Value {
    let id_pos = html.find("id=\"webui-data\"").expect("webui-data id");
    let start = html[id_pos..].find('>').expect("script open close") + id_pos + 1;
    let end = html[start..].find("</script>").expect("script close") + start;
    serde_json::from_str(&html[start..end]).expect("parse webui-data json")
}

#[test]
fn full_ssr_partial_nav_hybrid_handoff_lazy_and_streaming_match_monolith_byte_for_byte() {
    let app = create_multi_workspace_fixture();
    let built = build(BuildOptions {
        app_dir: app.path().to_path_buf(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        protocol_shards: Some(ProtocolShardOptions {
            offline_routes: vec![
                "/mail".to_string(),
                "/calendar".to_string(),
                "/settings".to_string(),
            ],
            ..ProtocolShardOptions::default()
        }),
        ..BuildOptions::default()
    })
    .expect("build fixture");

    let shards_out = built.protocol_shards.as_ref().expect("shards output");
    let shard_bytes_by_id = |id: u32| -> &[u8] {
        &shards_out
            .shards
            .iter()
            .find(|s| s.id == id)
            .expect("shard artifact")
            .bytes
    };

    let handler = Arc::new(WebUIHandler::with_plugin(|| {
        Box::new(WebUIHydrationPlugin::new())
    }));
    let mono = Arc::new(Protocol::from_bytes(&built.protocol_bytes).expect("monolithic"));
    let sharded = Arc::new(Protocol::from_shell_bytes(&shards_out.shell.bytes).expect("shell"));
    assert!(sharded.is_sharded());
    assert_eq!(sharded.build_id(), mono.build_id());

    let state = json!({
        "badge": "3",
        "inbox": "Welcome",
        "rows": [{"id": "r1", "label": "Row 1"}],
        "events": "Standup",
        "theme": "dark",
        "note": "Pinned",
        "showSettings": false,
        "showOverlay": false
    });
    let state_json = serde_json::to_string(&state).expect("json");

    // 1. Missing shard fails explicitly before rendering (never silent partial output).
    let missing_err =
        render_doc(&handler, &sharded, &state, "/mail").expect_err("must fail unloaded");
    assert!(
        matches!(missing_err, HandlerError::MissingShard(ref e) if e.shard_id > 0),
        "expected MissingShard, got: {missing_err:?}"
    );

    // 2. Prepare `/mail` in one call, load ONLY its required shards (`common` + `mail`),
    //    leaving `calendar`, `settings`, and `overlays` completely unloaded!
    let mut mail_route = sharded
        .prepare_shard_route("index.html", "/mail", ShardPlanMode::Buffered)
        .expect("prepare /mail");
    assert!(!mail_route.is_ready());
    assert!(!mail_route.missing_shard_ids().is_empty());
    for &id in mail_route.missing_shard_ids() {
        sharded
            .load_shard(id, shard_bytes_by_id(id))
            .expect("load mail dep");
    }
    assert!(mail_route.refresh().expect("refresh /mail"));
    assert!(mail_route.is_ready());

    // Byte-for-byte identical full document SSR on `/mail`!
    let mono_mail_html = render_doc(&handler, &mono, &state, "/mail").expect("mono /mail");
    let mut sharded_mail_out = StringWriter(String::new());
    mail_route
        .render_with(
            &handler,
            &state,
            &RenderOptions::new("index.html", "/mail"),
            &mut sharded_mail_out,
        )
        .expect("sharded /mail");
    assert_eq!(sharded_mail_out.0, mono_mail_html);
    drop(mail_route);

    // 3. Hybrid Server-SSR Page 1 (monolithic) -> Sharded SW Page 2 (`renderPartial`) handoff!
    //    Extract `styleInventory` stamped into Page 1 `#webui-data` by the monolithic server.
    let page1_meta = extract_webui_data_json(&mono_mail_html);
    let page1_build_id = page1_meta["buildId"].as_str().expect("buildId");
    let page1_style_inv = page1_meta["styleInventory"].as_str().unwrap_or("");
    assert_eq!(page1_build_id, sharded.build_id());
    let qualified_style_inv = format!("{page1_build_id}:{page1_style_inv}");

    // Navigate to `/calendar`: load ONLY `calendar` (reusing `common`).
    let mut cal_route = sharded
        .prepare_shard_route("index.html", "/calendar", ShardPlanMode::Buffered)
        .expect("prepare /calendar");
    for &id in cal_route.missing_shard_ids() {
        sharded
            .load_shard(id, shard_bytes_by_id(id))
            .expect("load calendar");
    }
    assert!(cal_route.refresh().expect("refresh /calendar"));

    // Cold inventory (`""`) AND warm Page-1 server inventory (`qualified_style_inv`)
    // MUST match monolithic `render_partial_json` byte-for-byte!
    for inv in ["", qualified_style_inv.as_str()] {
        let mono_partial = mono
            .render_partial_json(&state_json, "index.html", "/calendar", inv)
            .expect("mono partial");
        let sharded_partial = cal_route
            .render_partial_json(&state_json, inv)
            .expect("sharded partial");
        assert_eq!(
            sharded_partial, mono_partial,
            "partial mismatch for inv={inv}"
        );
    }
    drop(cal_route);

    // 4. Cross-shard `<if lazy>` (`showOverlay: true`, Outlook Bugs #1 & #2):
    //    On a `Buffered` `PreparedShardRoute`, both `render_with` AND `render_partial_json`
    //    must fail with `MissingShard { shard_name: "overlays" }` (NEVER `Invariant`),
    //    and after loading `overlays` + `refresh()` the EXACT SAME `Buffered` route must
    //    see the dynamically loaded shard and match monolithic byte-for-byte!
    let mut overlay_state = state.clone();
    overlay_state["showOverlay"] = json!(true);
    let overlay_state_json = serde_json::to_string(&overlay_state).expect("overlay json");
    let mut buffered_mail_route = sharded
        .prepare_shard_route("index.html", "/mail", ShardPlanMode::Buffered)
        .expect("prepare buffered /mail");
    assert!(buffered_mail_route.is_ready());
    let partial_overlay_err = buffered_mail_route
        .render_partial_json(&overlay_state_json, "")
        .expect_err("active unloaded lazy overlay on renderPartial must fail with MissingShard");
    let overlay_shard_id = match partial_overlay_err {
        HandlerError::MissingShard(e) => {
            assert_eq!(e.shard_name, "overlays");
            e.shard_id
        }
        other => panic!("expected MissingShard for overlays on renderPartial, got {other:?}"),
    };
    let mut tmp_out = StringWriter(String::new());
    let doc_overlay_err = buffered_mail_route
        .render_with(
            &handler,
            &overlay_state,
            &RenderOptions::new("index.html", "/mail"),
            &mut tmp_out,
        )
        .expect_err("active unloaded lazy overlay on render must fail with MissingShard");
    assert!(
        matches!(doc_overlay_err, HandlerError::MissingShard(ref e) if e.shard_name == "overlays"),
        "expected MissingShard for overlays on render, got {doc_overlay_err:?}"
    );

    sharded
        .load_shard(overlay_shard_id, shard_bytes_by_id(overlay_shard_id))
        .expect("load overlays");
    assert!(buffered_mail_route
        .refresh()
        .expect("refresh after retry load"));
    let mono_overlay_html =
        render_doc(&handler, &mono, &overlay_state, "/mail").expect("mono overlay");
    let mut buffered_overlay_out = StringWriter(String::new());
    buffered_mail_route
        .render_with(
            &handler,
            &overlay_state,
            &RenderOptions::new("index.html", "/mail"),
            &mut buffered_overlay_out,
        )
        .expect("buffered route must see dynamically loaded overlays shard");
    assert_eq!(buffered_overlay_out.0, mono_overlay_html);
    let mono_overlay_partial = mono
        .render_partial_json(&overlay_state_json, "index.html", "/mail", "")
        .expect("mono overlay partial");
    let sharded_overlay_partial = buffered_mail_route
        .render_partial_json(&overlay_state_json, "")
        .expect("buffered route renderPartial must see dynamically loaded overlays shard");
    assert_eq!(sharded_overlay_partial, mono_overlay_partial);
    drop(buffered_mail_route);

    // Outlook Bug #3 regression: `ShardPlanMode::Streaming` on `/mail` must NOT pull
    // unrelated workspace shards (`calendar` or `settings`)!
    let calendar_shard_id = shards_out
        .shards
        .iter()
        .find(|s| s.name == "calendar")
        .expect("calendar shard")
        .id;
    let settings_shard_id = shards_out
        .shards
        .iter()
        .find(|s| s.name == "settings")
        .expect("settings shard")
        .id;
    let mut stream_route = sharded
        .prepare_shard_route("index.html", "/mail", ShardPlanMode::Streaming)
        .expect("prepare streaming /mail");
    assert!(
        !stream_route
            .required_shard_ids()
            .contains(&calendar_shard_id),
        "Streaming /mail must not pull unrelated calendar shard"
    );
    assert!(
        !stream_route
            .required_shard_ids()
            .contains(&settings_shard_id),
        "Streaming /mail must not pull unrelated settings shard"
    );
    for &id in stream_route.missing_shard_ids() {
        sharded
            .load_shard(id, shard_bytes_by_id(id))
            .expect("load streaming dep");
    }
    assert!(stream_route.refresh().expect("refresh streaming"));
    let mut sharded_overlay_out = StringWriter(String::new());
    stream_route
        .render_with(
            &handler,
            &overlay_state,
            &RenderOptions::new("index.html", "/mail"),
            &mut sharded_overlay_out,
        )
        .expect("sharded overlay");
    assert_eq!(sharded_overlay_out.0, mono_overlay_html);

    // Also assert `routeHints` emitted by manifest cover `/mail` without unrelated shards.
    let mail_hint = shards_out
        .route_hints
        .iter()
        .find(|h| h.prefix == "/mail")
        .expect("mail routeHint");
    assert!(!mail_hint.shard_ids.contains(&calendar_shard_id));
    assert!(!mail_hint.shard_ids.contains(&settings_shard_id));

    // 5. Progressive StreamingSession (DPU out-of-order deferral) + mid-stream `evict_shard`:
    let mail_shard_id = shards_out
        .shards
        .iter()
        .find(|s| s.name == "mail")
        .expect("mail shard")
        .id;
    let mut mono_stream = StreamingSession::new(
        Arc::clone(&handler),
        Arc::clone(&mono),
        SessionOptions::new("index.html", "/mail"),
    )
    .expect("mono stream");
    let mut sharded_stream = stream_route
        .stream_response(
            Arc::clone(&handler),
            SessionOptions::new("index.html", "/mail"),
        )
        .expect("sharded stream");
    drop(stream_route);

    let m1 = mono_stream.start(&state).expect("mono start");
    let s1 = sharded_stream.start(&state).expect("sharded start");
    assert_eq!(s1.bytes, m1.bytes);
    let m_bid = m1.boundary.as_ref().expect("mono boundary").instance_id;
    let s_bid = s1.boundary.as_ref().expect("sharded boundary").instance_id;
    assert_eq!(s_bid, m_bid);

    // Evict `mail` shard MID-STREAM! Active `sharded_stream` holds its pinned immutable view!
    assert!(sharded.evict_shard(mail_shard_id));

    // Defer boundary (DPU `<fallback>` + tail `</body>`), then resume out-of-order.
    let m2 = mono_stream.advance().expect("mono defer");
    let s2 = sharded_stream.advance().expect("sharded defer");
    assert_eq!(s2.bytes, m2.bytes);

    let m3 = mono_stream
        .resume(m_bid, &state, webui::BoundaryMode::Final)
        .expect("mono resume");
    let s3 = sharded_stream
        .resume(s_bid, &state, webui::BoundaryMode::Final)
        .expect("sharded resume");
    assert_eq!(s3.bytes, m3.bytes);

    let m4 = mono_stream.advance().expect("mono finish");
    let s4 = sharded_stream.advance().expect("sharded finish");
    assert_eq!(s4.bytes, m4.bytes);
    assert!(m4.done && s4.done);

    // 6. LRU residency cap + reservation pinning + `set_max_loaded_shards(Some(0))` = unlimited:
    sharded.set_max_loaded_shards(Some(1));
    let settings_shard_id = shards_out
        .shards
        .iter()
        .find(|s| s.name == "settings")
        .expect("settings shard")
        .id;
    sharded
        .load_shard(settings_shard_id, shard_bytes_by_id(settings_shard_id))
        .expect("load settings");
    let pinned_settings = sharded
        .prepare_shard_route("index.html", "/settings", ShardPlanMode::Buffered)
        .expect("pin settings");
    assert!(pinned_settings.is_ready());
    // Loading `mail` while `settings` is pinned must NOT evict pinned `settings`.
    sharded
        .load_shard(mail_shard_id, shard_bytes_by_id(mail_shard_id))
        .expect("load mail while settings pinned");
    assert!(sharded.loaded_shards().contains(&settings_shard_id));
    drop(pinned_settings);
    // `Some(0)` normalizes to unlimited (must NOT purge resident shards!).
    let before_zero = sharded.loaded_shards().len();
    sharded.set_max_loaded_shards(Some(0));
    assert_eq!(sharded.loaded_shards().len(), before_zero);
    // Once unpinned, enforcing cap `Some(1)` evicts the oldest unreserved shard cleanly.
    sharded.set_max_loaded_shards(Some(1));
    assert_eq!(sharded.loaded_shards().len(), 1);

    // 7. Regression coverage for:
    //    - root virtual `<for>` (`data-wv-list` via `SHARD_FLAG_ROOT_VIRTUAL_REPEAT`)
    //    - MPA `<script type="speculationrules">` on sharded `Protocol`
    //    - one-shot `handler.render_streaming` AND borrowed `handler.stream_response`
    sharded.set_max_loaded_shards(None);
    let mut mail_stream_prep = sharded
        .prepare_shard_route("index.html", "/mail", ShardPlanMode::Streaming)
        .expect("prepare streaming /mail for one-shot + mpa");
    for &id in mail_stream_prep.missing_shard_ids() {
        sharded
            .load_shard(id, shard_bytes_by_id(id))
            .expect("load mail streaming shard");
    }
    assert!(mail_stream_prep.refresh().expect("refresh mail stream"));
    drop(mail_stream_prep);

    let mpa_cfg = webui_handler::MpaNavigationConfig::default();
    let mpa_opts = RenderOptions::new("index.html", "/mail").with_mpa_navigation(&mpa_cfg);
    let mut mono_mpa_out = StringWriter(String::new());
    handler
        .render(&mono, &state, &mpa_opts, &mut mono_mpa_out)
        .expect("mono mpa render");
    let mut sharded_mpa_out = StringWriter(String::new());
    handler
        .render(&sharded, &state, &mpa_opts, &mut sharded_mpa_out)
        .expect("sharded mpa render");
    assert!(
        mono_mpa_out.0.contains("data-wv-list"),
        "fixture must emit root virtual repeat data-wv-list"
    );
    assert!(
        mono_mpa_out.0.contains(r#"type="speculationrules""#),
        "fixture must emit MPA speculationrules"
    );
    assert_eq!(
        sharded_mpa_out.0, mono_mpa_out.0,
        "sharded MPA + virtual repeat HTML must match monolith byte-for-byte"
    );

    // One-shot `handler.render_streaming` parity:
    struct VecFlushWriter(Vec<u8>);
    impl ResponseWriter for VecFlushWriter {
        fn write(&mut self, content: &str) -> webui_handler::Result<()> {
            self.0.extend_from_slice(content.as_bytes());
            Ok(())
        }
        fn end(&mut self) -> webui_handler::Result<()> {
            Ok(())
        }
    }
    impl webui_handler::FlushWriter for VecFlushWriter {
        fn flush(&mut self) -> webui_handler::Result<()> {
            Ok(())
        }
    }
    let stream_opts = RenderOptions::new("index.html", "/mail");
    let mut mono_oneshot = VecFlushWriter(Vec::new());
    handler
        .render_streaming(&mono, &state, &stream_opts, &mut mono_oneshot)
        .expect("mono render_streaming");
    let mut sharded_oneshot = VecFlushWriter(Vec::new());
    handler
        .render_streaming(&sharded, &state, &stream_opts, &mut sharded_oneshot)
        .expect("sharded render_streaming");
    assert_eq!(
        sharded_oneshot.0, mono_oneshot.0,
        "sharded one-shot render_streaming must match monolith byte-for-byte"
    );

    // Borrowed `handler.stream_response` parity:
    let mut mono_borrowed_buf = VecFlushWriter(Vec::new());
    {
        let mut resp = handler
            .stream_response(&mono, &stream_opts, &mut mono_borrowed_buf)
            .expect("mono stream_response");
        let s1 = resp.start(&state).expect("mono start");
        let bid = s1.boundary.expect("mono boundary").instance_id;
        let _ = resp
            .resume(bid, &state, webui::BoundaryMode::Final)
            .expect("mono resume");
        let end = resp.advance().expect("mono advance");
        assert!(end.done);
    }
    let mut sharded_borrowed_buf = VecFlushWriter(Vec::new());
    {
        let mut resp = handler
            .stream_response(&sharded, &stream_opts, &mut sharded_borrowed_buf)
            .expect("sharded stream_response");
        let s1 = resp.start(&state).expect("sharded start");
        let bid = s1.boundary.expect("sharded boundary").instance_id;
        let _ = resp
            .resume(bid, &state, webui::BoundaryMode::Final)
            .expect("sharded resume");
        let end = resp.advance().expect("sharded advance");
        assert!(end.done);
    }
    assert_eq!(
        sharded_borrowed_buf.0, mono_borrowed_buf.0,
        "sharded borrowed stream_response must match monolith byte-for-byte"
    );
}

#[test]
fn non_shell_shard_dashed_and_complex_props_match_monolith() {
    let dir = TempDir::new().expect("tempdir");
    let files = [
        (
            "index.html",
            r#"<!DOCTYPE html><html><head><title>Props</title></head><body><route path="/" component="app-shell"><route path="/mail" component="mail-page"></route><route path="/calendar" component="calendar-page"></route></route></body></html>"#,
        ),
        (
            "app-shell.html",
            "<template><main><outlet></outlet></main></template>",
        ),
        (
            "mail-page.html",
            r#"<template><mail-card card-title="Urgent Inbox" :detail-items="{{items}}"></mail-card></template>"#,
        ),
        (
            "mail-card.html",
            r#"<template><h2>{{cardTitle}}</h2><ul><for each="entry in detailItems"><li>{{entry}}</li></for></ul></template>"#,
        ),
        ("calendar-page.html", "<template><p>Calendar</p></template>"),
    ];
    for (name, content) in files {
        fs::write(dir.path().join(name), content).expect("write fixture");
    }

    let built = build(BuildOptions {
        app_dir: dir.path().to_path_buf(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        protocol_shards: Some(ProtocolShardOptions::default()),
        ..BuildOptions::default()
    })
    .expect("build sharded props fixture");
    let shards_out = built.protocol_shards.as_ref().expect("shards output");

    let mono = Arc::new(Protocol::from_bytes(&built.protocol_bytes).expect("mono"));
    let sharded = Arc::new(Protocol::from_shell_bytes(&shards_out.shell.bytes).expect("sharded"));
    let mut route = sharded
        .prepare_shard_route("index.html", "/mail", ShardPlanMode::Buffered)
        .expect("prepare /mail");
    assert!(
        !route.required_shard_ids().is_empty(),
        "mail route must live in a non-shell shard"
    );
    for &id in route.missing_shard_ids() {
        let bytes = &shards_out
            .shards
            .iter()
            .find(|s| s.id == id)
            .expect("shard")
            .bytes;
        sharded.load_shard(id, bytes).expect("load shard");
    }
    assert!(route.refresh().expect("refresh"));

    let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
    let state = json!({ "items": ["alpha", "beta"] });
    let mono_html = render_doc(&handler, &mono, &state, "/mail").expect("mono render");
    let mut sharded_out = StringWriter(String::new());
    route
        .render_with(
            &handler,
            &state,
            &RenderOptions::new("index.html", "/mail"),
            &mut sharded_out,
        )
        .expect("sharded render");

    assert!(
        mono_html.contains("<h2>Urgent Inbox</h2>"),
        "expected camelCased dataTitle prop: {mono_html}"
    );
    assert!(
        mono_html.contains("<li>alpha</li>") && mono_html.contains("<li>beta</li>"),
        "expected camelCased :detail-items complex prop: {mono_html}"
    );
    assert_eq!(
        sharded_out.0, mono_html,
        "non-shell shard dashed and :complex props must match monolith byte-for-byte"
    );
}

#[test]
fn sharded_streaming_fast_v2_if_with_boundary_pairs_start_and_end_markers() {
    use webui_handler::plugin::fast_v2::FastV2HydrationPlugin;

    let dir = TempDir::new().expect("tempdir");
    let files = [
        (
            "index.html",
            r#"<!DOCTYPE html><html><head><title>FastStream</title></head><body><route path="/" component="app-shell"><route path="/mail" component="mail-page"></route><route path="/calendar" component="calendar-page"></route></route></body></html>"#,
        ),
        (
            "app-shell.html",
            r#"<f-template name="app-shell" shadowrootmode="open"><template><outlet></outlet></template></f-template>"#,
        ),
        (
            "mail-page.html",
            r#"<f-template name="mail-page" shadowrootmode="open"><template><f-when value="{{show}}"><boundary name="panel"><p>Ready {{msg}}</p></boundary></f-when></template></f-template>"#,
        ),
        (
            "calendar-page.html",
            r#"<f-template name="calendar-page" shadowrootmode="open"><template><p>Cal</p></template></f-template>"#,
        ),
    ];
    for (name, content) in files {
        fs::write(dir.path().join(name), content).expect("write fixture");
    }

    let built = build(BuildOptions {
        app_dir: dir.path().to_path_buf(),
        css: CssStrategy::Style,
        dom: DomStrategy::Shadow,
        plugin: Some(Plugin::FastV2),
        protocol_shards: Some(ProtocolShardOptions::default()),
        ..BuildOptions::default()
    })
    .expect("build sharded fast-v2 fixture");
    let shards_out = built.protocol_shards.as_ref().expect("shards output");

    let sharded = Arc::new(Protocol::from_shell_bytes(&shards_out.shell.bytes).expect("sharded"));
    let mut route = sharded
        .prepare_shard_route("index.html", "/mail", ShardPlanMode::Streaming)
        .expect("prepare streaming /mail");
    for &id in route.missing_shard_ids() {
        let bytes = &shards_out
            .shards
            .iter()
            .find(|s| s.id == id)
            .expect("shard")
            .bytes;
        sharded.load_shard(id, bytes).expect("load shard");
    }
    assert!(route.refresh().expect("refresh"));

    let handler = Arc::new(WebUIHandler::with_plugin(|| {
        Box::new(FastV2HydrationPlugin::new())
    }));
    let mut session = route
        .stream_response(
            Arc::clone(&handler),
            SessionOptions::new("index.html", "/mail"),
        )
        .expect("open sharded streaming session");
    let state = json!({ "show": true, "msg": "hi" });
    let mut output = String::new();
    let s1 = session.start(&state).expect("start");
    output.push_str(std::str::from_utf8(&s1.bytes).expect("utf8"));
    let bid = s1.boundary.expect("expected boundary").instance_id;
    let s2 = session
        .resume(bid, &state, webui::BoundaryMode::Final)
        .expect("resume");
    output.push_str(std::str::from_utf8(&s2.bytes).expect("utf8"));
    let s3 = session.advance().expect("finish");
    output.push_str(std::str::from_utf8(&s3.bytes).expect("utf8"));
    assert!(s3.done);

    let starts: Vec<&str> = output
        .match_indices("<!--fe-b$$start$$")
        .map(|(i, _)| {
            let tail = &output[i + "<!--fe-b$$start$$".len()..];
            let end = tail.find("$$fe-b-->").expect("end of start marker");
            &tail[..end]
        })
        .collect();
    let ends: Vec<&str> = output
        .match_indices("<!--fe-b$$end$$")
        .map(|(i, _)| {
            let tail = &output[i + "<!--fe-b$$end$$".len()..];
            let end = tail.find("$$fe-b-->").expect("end of end marker");
            &tail[..end]
        })
        .collect();
    assert!(
        !starts.is_empty(),
        "expected FAST v2 <if> binding markers in sharded streaming output: {output}"
    );
    let mut sorted_starts = starts.clone();
    let mut sorted_ends = ends.clone();
    sorted_starts.sort_unstable();
    sorted_ends.sort_unstable();
    assert_eq!(
        sorted_starts, sorted_ends,
        "sharded streaming FAST v2 start/end marker payloads must match: {output}"
    );
}

#[test]
fn shadow_dom_sharded_ssr_partial_nav_and_parameterized_route_hints_match_monolith() {
    let dir = TempDir::new().expect("tempdir");
    let files = [
        (
            "index.html",
            concat!(
                "<!DOCTYPE html><html><head><title>Shop</title></head><body>",
                "<route path=\"/\" component=\"shop-shell\">",
                "<route path=\"\" component=\"shop-home\" exact></route>",
                "<route path=\"product/:handle\" component=\"shop-product\" exact></route>",
                "<route path=\"about\" component=\"shop-about\" exact></route>",
                "</route></body></html>",
            ),
        ),
        (
            "shop-shell.html",
            "<template shadowrootmode=\"open\"><header>{{brand}}</header><main><outlet></outlet></main></template>",
        ),
        ("shop-shell.css", ":host { display: block; }"),
        (
            "shop-home.html",
            "<section>Home {{headline}}</section>",
        ),
        ("shop-home.css", ":host { color: navy; }"),
        (
            "shop-product.html",
            concat!(
                "<template shadowrootmode=\"open\"><article><h1>{{product.name}}</h1>",
                "<for each=\"row in rows\" virtual=\"fixed\" virtual-row-size=\"24px\">",
                "<div key=\"{{row.id}}\">{{row.label}}</div></for></article></template>",
            ),
        ),
        ("shop-product.css", ":host { padding: 8px; }"),
        (
            "shop-product.ts",
            "import { WebUIElement, observable } from '@microsoft/webui-framework';\nexport class ShopProduct extends WebUIElement { @observable rows: Array<{ id: string; label: string }> = []; }\n",
        ),
        (
            "shop-about.html",
            "<p>About {{brand}}</p>",
        ),
        ("shop-about.css", ":host { font-size: 14px; }"),
    ];
    for (name, content) in files {
        fs::write(dir.path().join(name), content).expect("write shadow fixture");
    }

    let built = build(BuildOptions {
        app_dir: dir.path().to_path_buf(),
        css: CssStrategy::Link,
        dom: DomStrategy::Shadow,
        plugin: Some(Plugin::WebUI),
        protocol_shards: Some(ProtocolShardOptions::default()),
        ..BuildOptions::default()
    })
    .expect("build shadow sharded fixture");
    let shards_out = built.protocol_shards.as_ref().expect("shards output");

    // Parameterized exact route `/product/:handle` must emit a `/product` 1-RTT hint.
    let product_shard = shards_out
        .shards
        .iter()
        .find(|s| s.name == "product")
        .expect("product shard");
    let product_hint = shards_out
        .route_hints
        .iter()
        .find(|h| h.prefix == "/product")
        .expect("expected /product routeHint for parameterized product/:handle route");
    assert!(
        product_hint.shard_ids.contains(&product_shard.id),
        "expected /product hint to include product shard {}, got {:?}",
        product_shard.id,
        product_hint.shard_ids
    );

    let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
    let mono = Arc::new(Protocol::from_bytes(&built.protocol_bytes).expect("monolithic"));
    let sharded = Arc::new(Protocol::from_shell_bytes(&shards_out.shell.bytes).expect("shell"));

    let state = json!({
        "brand": "Contoso",
        "headline": "Deals",
        "product": { "name": "Laptop" },
        "rows": [{ "id": "r1", "label": "Spec 1" }]
    });
    let state_json = serde_json::to_string(&state).expect("json");

    for path in ["/", "/product/pro-laptop", "/about"] {
        let mut route = sharded
            .prepare_shard_route("index.html", path, ShardPlanMode::Buffered)
            .expect("prepare shadow route");
        for &id in route.missing_shard_ids() {
            let bytes = &shards_out
                .shards
                .iter()
                .find(|s| s.id == id)
                .expect("shard bytes")
                .bytes;
            sharded.load_shard(id, bytes).expect("load shadow shard");
        }
        assert!(route.refresh().expect("refresh shadow route"));

        let mono_html = render_doc(&handler, &mono, &state, path).expect("mono shadow render");
        let mut sharded_out = StringWriter(String::new());
        route
            .render_with(
                &handler,
                &state,
                &RenderOptions::new("index.html", path),
                &mut sharded_out,
            )
            .expect("sharded shadow render");
        assert!(
            sharded_out.0.contains("shadowrootmode=\"open\""),
            "expected Shadow DOM markup on {path}"
        );
        assert_eq!(
            sharded_out.0, mono_html,
            "Shadow-DOM sharded SSR must match monolith byte-for-byte on {path}"
        );

        let mono_partial = mono
            .render_partial_json(&state_json, "index.html", path, "")
            .expect("mono shadow partial");
        let sharded_partial = route
            .render_partial_json(&state_json, "")
            .expect("sharded shadow partial");
        assert_eq!(
            sharded_partial, mono_partial,
            "Shadow-DOM sharded renderPartial must match monolith byte-for-byte on {path}"
        );
    }
}

#[test]
fn raw_svg_and_w_inline_dedup_plus_v6_shell_meta_preserve_byte_parity() {
    use webui_protocol::shards::decode_protocol_shell;
    use webui_protocol::CompactProtocol;

    let dir = TempDir::new().expect("tempdir");
    let svg_path = format!(
        "M10.25 2.5{}Z",
        "C12.5 4.25 16.75 8.5 14.5 12.25L8.25 16.5".repeat(6)
    );
    let svg = format!(
        r#"<svg class="ico" viewBox="0 0 24 24" aria-hidden="true"><path fill="currentColor" d="{svg_path}"></path></svg>"#
    );
    let skel_body = r#"<div class="sk-box" data-surface="placeholder" role="status" aria-busy="true"><span class="sk-avatar"></span><div class="sk-lines"><span class="sk-bar sk-lg"></span><span class="sk-bar sk-md"></span><span class="sk-bar sk-sm"></span></div></div>"#;

    let files = [
        (
            "index.html",
            r#"<!DOCTYPE html><html><head><title>Dedup</title></head><body><route path="/" component="app-shell"><route path="/alpha" component="alpha-page"></route><route path="/beta" component="beta-page"></route></route></body></html>"#,
        ),
        (
            "ui-skeleton.html",
            &format!(r#"<template w-inline="host">{skel_body}</template>"#),
        ),
        ("ui-skeleton.css", "ui-skeleton { display: block; }"),
        (
            "ui-setting-row.html",
            r#"<template w-inline="host"><div class="set-row" data-layout="horizontal"><div class="set-copy"><span class="set-title">{{label}}</span><span class="set-desc">{{description}}</span></div><div class="set-ctrl"><slot></slot></div></div></template>"#,
        ),
        ("ui-setting-row.css", "ui-setting-row { display: block; }"),
        (
            "app-shell.html",
            r#"<template><header>Shell</header><if condition="showOverlay" lazy><ov-a title="{{title}}"></ov-a><ov-b title="{{title}}"></ov-b><ov-c title="{{title}}"></ov-c></if><outlet></outlet></template>"#,
        ),
        ("app-shell.css", "app-shell { display: block; }"),
        (
            "ov-a.html",
            &format!(
                r#"<template><div class="ov-a"><button data-k="a">{svg}<span>A</span></button><ui-skeleton class="sk-oa"></ui-skeleton><if condition="loading"><p>{{{{title}}}}</p></if></div></template>"#
            ),
        ),
        (
            "ov-b.html",
            &format!(
                r#"<template><div class="ov-b"><button data-k="b">{svg}<span>B</span></button><ui-skeleton class="sk-ob"></ui-skeleton><if condition="loading"><p>{{{{title}}}}</p></if></div></template>"#
            ),
        ),
        (
            "ov-c.html",
            &format!(
                r#"<template><div class="ov-c"><button data-k="c">{svg}<span>C</span></button><ui-skeleton class="sk-oc"></ui-skeleton><if condition="loading"><p>{{{{title}}}}</p></if></div></template>"#
            ),
        ),
        (
            "alpha-page.html",
            &format!(
                concat!(
                    r#"<template><section class="alpha-a">{svg}<ui-skeleton class="sk-a1"></ui-skeleton>"#,
                    r#"<ui-setting-row label="Dark mode" description="Use dark colors"><input type="checkbox" ?checked="{{{{dark}}}}" /></ui-setting-row>"#,
                    r#"<ui-setting-row label="Compact" description="Dense layout"><input type="checkbox" ?checked="{{{{compact}}}}" /></ui-setting-row>"#,
                    r#"<ui-setting-row label="Hints" description="Show tips"><input type="checkbox" ?checked="{{{{hints}}}}" /></ui-setting-row>"#,
                    r#"<boundary name="feed" defer><fallback><div class="fb">{svg}<ui-skeleton class="sk-fb"></ui-skeleton></div></fallback>"#,
                    r#"<div class="live-feed">{svg}<ui-skeleton class="sk-live"></ui-skeleton><p>{{{{title}}}}</p></div></boundary>"#,
                    r#"<if condition="showMore"><div class="more">{svg}<ui-skeleton class="sk-a2"></ui-skeleton>{{{{title}}}}</div></if>"#,
                    r#"</section></template>"#,
                ),
                svg = svg
            ),
        ),
        (
            "beta-page.html",
            &format!(
                r#"<template><section class="beta-b">{svg}<ui-skeleton class="sk-b1"></ui-skeleton><p>{{{{title}}}}</p></section></template>"#
            ),
        ),
    ];
    for (name, content) in files {
        fs::write(dir.path().join(name), content).expect("write dedup fixture");
    }

    let built = build(BuildOptions {
        app_dir: dir.path().to_path_buf(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        protocol_shards: Some(ProtocolShardOptions::default()),
        ..BuildOptions::default()
    })
    .expect("build dedup fixture");

    // Verify BuildStats.fragment_count reflects the post-dedup emitted fragment count.
    let emitted_fragment_count: usize = built
        .protocol
        .fragments
        .values()
        .map(|list| list.fragments.len())
        .sum();
    assert_eq!(
        built.stats.fragment_count, emitted_fragment_count,
        "BuildStats.fragment_count must match post-deduplication emitted fragment ops"
    );

    // 1. Verify repeated mid-chunk SVG path & w-inline skeleton body each appear ONCE in monolith StringPool.
    let compact = CompactProtocol::from_bytes(&built.protocol_bytes).expect("decode monolith");
    let count_pool_occurrences = |body: &webui_protocol::CompactBodyBlock, needle: &str| -> usize {
        (1..=body.strings.len())
            .map(|i| {
                body.strings
                    .get(webui_protocol::StrId(u32::try_from(i).unwrap_or(0)))
                    .matches(needle)
                    .count()
            })
            .sum()
    };
    assert_eq!(
        count_pool_occurrences(&compact.body, &svg_path),
        1,
        "repeated mid-chunk SVG path must be deduplicated to 1 copy in monolithic StringPool"
    );
    assert_eq!(
        count_pool_occurrences(&compact.body, skel_body),
        1,
        "repeated <template w-inline=\"host\"> body must be deduplicated to 1 copy in monolithic StringPool"
    );

    // 2. Verify intra-shard deduplication inside `overlays` shard AND singleton coalescing inside `beta` shard!
    let shards_out = built.protocol_shards.as_ref().expect("shards output");
    let overlays_art = shards_out
        .shards
        .iter()
        .find(|s| s.name == "overlays")
        .expect("overlays shard");
    let overlays_shard =
        webui_protocol::ProtocolShard::from_bytes(&overlays_art.bytes).expect("decode overlays");
    assert_eq!(
        count_pool_occurrences(&overlays_shard.body, &svg_path),
        1,
        "3x repeated mid-chunk SVG path inside overlays shard must deduplicate to 1 copy"
    );
    assert_eq!(
        count_pool_occurrences(&overlays_shard.body, skel_body),
        1,
        "3x repeated w-inline body inside overlays shard must deduplicate to 1 copy"
    );
    let beta_art = shards_out
        .shards
        .iter()
        .find(|s| s.name == "beta")
        .expect("beta shard");
    let beta_shard =
        webui_protocol::ProtocolShard::from_bytes(&beta_art.bytes).expect("decode beta");
    assert!(
        beta_shard.body.ops.len() < built.protocol.fragments["beta-page"].fragments.len(),
        "singleton split Raw ops inside beta shard should re-coalesce"
    );

    // 3. Verify WUSHL02 v6 omits actual unnamed synthetic fragment IDs from shell wire bytes and rejects stale v5.
    let shell_decoded = decode_protocol_shell(&shards_out.shell.bytes).expect("decode v6 shell");
    assert!(
        shell_decoded
            .directory
            .iter()
            .any(|info| info.fragment_id.is_empty()),
        "v6 shell directory must omit unnamed synthetic fragment IDs"
    );
    let named_roots = built.protocol.named_root_ids_with_entry(Some("index.html"));
    let unnamed_ids: Vec<&str> = built
        .protocol
        .fragments
        .keys()
        .map(String::as_str)
        .filter(|id| !named_roots.contains(*id))
        .collect();
    assert!(
        !unnamed_ids.is_empty(),
        "fixture must generate unnamed synthetic fragment IDs (e.g. if-0)"
    );
    for id in &unnamed_ids {
        // Length-prefixed or raw synthetic ID bytes must not appear in shell wire bytes.
        let mut len_prefixed = Vec::with_capacity(id.len() + 1);
        len_prefixed.push(u8::try_from(id.len()).expect("short synthetic id"));
        len_prefixed.extend_from_slice(id.as_bytes());
        assert!(
            !shards_out
                .shell
                .bytes
                .windows(len_prefixed.len())
                .any(|w| w == len_prefixed.as_slice()),
            "v6 shell wire bytes must not serialize unnamed synthetic fragment ID `{id}`"
        );
    }
    let mut stale_v5 = shards_out.shell.bytes.clone();
    stale_v5[8..10].copy_from_slice(&5u16.to_le_bytes());
    assert!(
        decode_protocol_shell(&stale_v5).is_err(),
        "stale WUSHL02 v5 shell must be rejected"
    );

    // 4. Construct an unsplit baseline protocol (re-coalescing all adjacent Raw ops) and verify
    //    100% byte-for-byte parity across unsplit monolith, deduped monolith, and deduped sharded
    //    for buffered SSR, partial nav, AND progressive streaming with a deferred boundary!
    let mut unsplit_ir = built.protocol.clone();
    for list in unsplit_ir.fragments.values_mut() {
        let mut merged = Vec::with_capacity(list.fragments.len());
        for frag in list.fragments.drain(..) {
            if let Some(webui_protocol::web_ui_fragment::Fragment::Raw(ref r)) = frag.fragment {
                if let Some(webui_protocol::WebUIFragment {
                    fragment: Some(webui_protocol::web_ui_fragment::Fragment::Raw(prev)),
                }) = merged.last_mut()
                {
                    prev.value.push_str(&r.value);
                    continue;
                }
            }
            merged.push(frag);
        }
        list.fragments = merged;
    }
    unsplit_ir.assign_build_id().expect("unsplit build id");
    let unsplit_bytes = unsplit_ir.to_bytes().expect("unsplit bytes");
    let unsplit = Arc::new(Protocol::from_bytes(&unsplit_bytes).expect("unsplit proto"));
    let mono = Arc::new(Protocol::from_bytes(&built.protocol_bytes).expect("mono"));
    let sharded = Arc::new(Protocol::from_shell_bytes(&shards_out.shell.bytes).expect("sharded"));
    assert_eq!(
        &unsplit.build_id()[..23],
        &mono.build_id()[..23],
        "client build_id prefix must be invariant to Raw deduplication"
    );

    let handler = Arc::new(WebUIHandler::with_plugin(|| {
        Box::new(WebUIHydrationPlugin::new())
    }));
    let state = json!({
        "title": "Hello Dedup",
        "showOverlay": true,
        "loading": true,
        "showMore": true,
        "dark": true,
        "compact": false,
        "hints": true
    });
    let state_json = serde_json::to_string(&state).expect("json");
    let normalize_build_id = |html: &str, bid: &str| html.replace(bid, "<BUILD_ID>");

    for path in ["/alpha", "/beta"] {
        let mut route = sharded
            .prepare_shard_route("index.html", path, ShardPlanMode::Buffered)
            .expect("prepare");
        for shard_art in &shards_out.shards {
            sharded
                .load_shard(shard_art.id, &shard_art.bytes)
                .expect("load shard");
        }
        assert!(route.refresh().expect("refresh"));
        let unsplit_html = render_doc(&handler, &unsplit, &state, path).expect("unsplit render");
        let mono_html = render_doc(&handler, &mono, &state, path).expect("mono render");
        let mut sharded_out = StringWriter(String::new());
        route
            .render_with(
                &handler,
                &state,
                &RenderOptions::new("index.html", path),
                &mut sharded_out,
            )
            .expect("sharded render");
        assert!(mono_html.contains(&svg_path));
        assert!(mono_html.contains(skel_body));
        assert_eq!(sharded_out.0, mono_html);
        assert_eq!(
            normalize_build_id(&mono_html, mono.build_id()),
            normalize_build_id(&unsplit_html, unsplit.build_id()),
            "deduped monolith HTML must match unsplit baseline on {path}"
        );

        let unsplit_partial = unsplit
            .render_partial_json(&state_json, "index.html", path, "")
            .expect("unsplit partial");
        let mono_partial = mono
            .render_partial_json(&state_json, "index.html", path, "")
            .expect("mono partial");
        let sharded_partial = route
            .render_partial_json(&state_json, "")
            .expect("sharded partial");
        assert_eq!(sharded_partial, mono_partial);
        assert_eq!(
            normalize_build_id(&mono_partial, mono.build_id()),
            normalize_build_id(&unsplit_partial, unsplit.build_id()),
            "deduped monolith partial must match unsplit baseline on {path}"
        );
    }

    // Progressive streaming with deferred `<boundary name="feed" defer>` on `/alpha`:
    // compare unsplit monolith == deduped monolith == deduped sharded chunk-by-chunk!
    let stream_route = sharded
        .prepare_shard_route("index.html", "/alpha", ShardPlanMode::Streaming)
        .expect("prepare streaming /alpha");
    assert!(stream_route.is_ready());
    let mut unsplit_stream = StreamingSession::new(
        Arc::clone(&handler),
        Arc::clone(&unsplit),
        SessionOptions::new("index.html", "/alpha"),
    )
    .expect("unsplit stream");
    let mut mono_stream = StreamingSession::new(
        Arc::clone(&handler),
        Arc::clone(&mono),
        SessionOptions::new("index.html", "/alpha"),
    )
    .expect("mono stream");
    let mut sharded_stream = stream_route
        .stream_response(
            Arc::clone(&handler),
            SessionOptions::new("index.html", "/alpha"),
        )
        .expect("sharded stream");
    drop(stream_route);

    let u1 = unsplit_stream.start(&state).expect("u1");
    let m1 = mono_stream.start(&state).expect("m1");
    let s1 = sharded_stream.start(&state).expect("s1");
    assert_eq!(s1.bytes, m1.bytes);
    assert_eq!(
        normalize_build_id(
            std::str::from_utf8(&m1.bytes).expect("utf8"),
            mono.build_id()
        ),
        normalize_build_id(
            std::str::from_utf8(&u1.bytes).expect("utf8"),
            unsplit.build_id()
        ),
    );
    let u_bid = u1.boundary.as_ref().expect("u boundary").instance_id;
    let m_bid = m1.boundary.as_ref().expect("m boundary").instance_id;
    let s_bid = s1.boundary.as_ref().expect("s boundary").instance_id;
    assert_eq!(s_bid, m_bid);

    let u2 = unsplit_stream.advance().expect("u defer");
    let m2 = mono_stream.advance().expect("m defer");
    let s2 = sharded_stream.advance().expect("s defer");
    assert_eq!(s2.bytes, m2.bytes);
    assert_eq!(
        normalize_build_id(
            std::str::from_utf8(&m2.bytes).expect("utf8"),
            mono.build_id()
        ),
        normalize_build_id(
            std::str::from_utf8(&u2.bytes).expect("utf8"),
            unsplit.build_id()
        ),
    );

    let u3 = unsplit_stream
        .resume(u_bid, &state, webui::BoundaryMode::Final)
        .expect("u resume");
    let m3 = mono_stream
        .resume(m_bid, &state, webui::BoundaryMode::Final)
        .expect("m resume");
    let s3 = sharded_stream
        .resume(s_bid, &state, webui::BoundaryMode::Final)
        .expect("s resume");
    assert_eq!(s3.bytes, m3.bytes);
    assert_eq!(m3.bytes, u3.bytes);

    let u4 = unsplit_stream.advance().expect("u done");
    let m4 = mono_stream.advance().expect("m done");
    let s4 = sharded_stream.advance().expect("s done");
    assert!(u4.done && m4.done && s4.done);
    assert_eq!(s4.bytes, m4.bytes);
    assert_eq!(
        normalize_build_id(
            std::str::from_utf8(&m4.bytes).expect("utf8"),
            mono.build_id()
        ),
        normalize_build_id(
            std::str::from_utf8(&u4.bytes).expect("utf8"),
            unsplit.build_id()
        ),
    );

    // 5. Verify MissingShardError emits a non-empty `~f{slot:06}` fallback label when an
    //    unloaded shard is accessed through an unnamed synthetic slot!
    let overlays_id = overlays_art.id;
    assert!(sharded.evict_shard(overlays_id));
    let mut alpha_only_route = sharded
        .prepare_shard_route("index.html", "/alpha", ShardPlanMode::Buffered)
        .expect("prepare alpha without overlays");
    assert!(alpha_only_route.refresh().expect("alpha ready"));
    let mut missing_out = StringWriter(String::new());
    let missing_err = alpha_only_route
        .render_with(
            &handler,
            &state,
            &RenderOptions::new("index.html", "/alpha"),
            &mut missing_out,
        )
        .expect_err(
            "rendering with showOverlay=true and overlays evicted must report MissingShard",
        );
    assert!(
        matches!(missing_err, HandlerError::MissingShard(ref e) if !e.fragment_id.is_empty()),
        "MissingShardError must always have a non-empty fragment_id, got: {missing_err:?}"
    );
    drop(alpha_only_route);

    // 6. Verify two-phase `prepare_build() -> finish()` keeps `aot/_shared.client.mjs`
    //    `buildId` prefix aligned with the post-projection deduplicated `protocol.build_id`!
    let prepared = webui::prepare_build(BuildOptions {
        app_dir: dir.path().to_path_buf(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("prepare_build dedup fixture");
    let pre_shared_js = prepared
        .js_client_output()
        .expect("prepared js_client_output")
        .files
        .iter()
        .find(|f| f.path.ends_with("_shared.client.mjs"))
        .expect("_shared.client.mjs")
        .content
        .clone();
    let finished = prepared.finish(Vec::new()).expect("finish dedup fixture");
    assert!(
        pre_shared_js.contains(&finished.protocol.build_id[..23]),
        "prepared _shared.client.mjs buildId prefix must match finished deduplicated protocol.build_id `{}`",
        &finished.protocol.build_id[..23]
    );
}

#[test]
fn split_leading_doctype_raw_ops_match_monolith_in_sharded_render() {
    use std::collections::HashMap;
    use webui::{partition_protocol, WebUIProtocol};
    use webui_protocol::{
        ComponentData, ComponentStyleClosure, FragmentList, StyleChunk, WebUIFragment,
        WebUIFragmentRoute,
    };

    // Craft a protocol whose entry fragment splits `<!DOCTYPE html>` across two leading
    // Raw ops without a `head_end` boundary and with a non-empty `style_closures` entry:
    // monolithic rendering does NOT see a complete leading doctype on `fragments[0]` (emitting
    // `<style>` before `<!DOC`), so shard coalescing must preserve that leading Raw boundary
    // instead of merging `Raw("<!DOC") + Raw("TYPE html>...")` and shifting style placement.
    let mut fragments = HashMap::new();
    fragments.insert(
        "index.html".to_string(),
        FragmentList {
            contains_boundary: false,
            fragments: vec![
                WebUIFragment::raw("<!DOC"),
                WebUIFragment::raw("TYPE html><html><head><title>SplitDoc</title></head><body>"),
                WebUIFragment {
                    fragment: Some(webui_protocol::web_ui_fragment::Fragment::Route(Box::new(
                        WebUIFragmentRoute {
                            path: "/".to_string(),
                            fragment_id: "page-a".to_string(),
                            ..Default::default()
                        },
                    ))),
                },
                WebUIFragment::raw("</body></html>"),
            ],
        },
    );
    fragments.insert(
        "page-a".to_string(),
        FragmentList {
            contains_boundary: false,
            fragments: vec![WebUIFragment::raw("<main>Hello</main>")],
        },
    );
    let mut ir = WebUIProtocol::new(fragments);
    ir.css_strategy = CssStrategy::Style as i32;
    ir.components.insert(
        "page-a".to_string(),
        ComponentData {
            css: ".x{color:red}".to_string(),
            ..Default::default()
        },
    );
    ir.style_chunks.push(StyleChunk {
        name: "c0".to_string(),
        css: ".x{color:red}".to_string(),
        css_href: String::new(),
        component_tags: vec!["page-a".to_string()],
        css_strategy: None,
    });
    ir.style_closures.insert(
        "index.html".to_string(),
        ComponentStyleClosure {
            component_tags: vec!["page-a".to_string()],
            style_chunks: vec![0],
        },
    );
    ir.style_closures.insert(
        "page-a".to_string(),
        ComponentStyleClosure {
            component_tags: vec!["page-a".to_string()],
            style_chunks: vec![0],
        },
    );
    ir.assign_build_id().expect("assign build id");

    let mono_bytes = ir.to_bytes().expect("mono bytes");
    let shards = partition_protocol(
        &ir,
        "index.html",
        mono_bytes.len(),
        &ProtocolShardOptions::default(),
    )
    .expect("partition protocol");

    let mono = Arc::new(Protocol::from_bytes(&mono_bytes).expect("mono proto"));
    let sharded = Arc::new(Protocol::from_shell_bytes(&shards.shell.bytes).expect("sharded proto"));
    for s in &shards.shards {
        sharded.load_shard(s.id, &s.bytes).expect("load shard");
    }
    let mut route = sharded
        .prepare_shard_route("index.html", "/", ShardPlanMode::Buffered)
        .expect("prepare route");
    assert!(route.refresh().expect("route ready"));

    let handler = WebUIHandler::new();
    let state = json!({});
    let mono_html = render_doc(&handler, &mono, &state, "/").expect("mono render");
    let mut sharded_out = StringWriter(String::new());
    route
        .render_with(
            &handler,
            &state,
            &RenderOptions::new("index.html", "/"),
            &mut sharded_out,
        )
        .expect("sharded render");
    assert!(
        mono_html.starts_with("<style"),
        "expected unmerged split doctype to place style before <!DOC, got: {mono_html}"
    );
    assert_eq!(
        sharded_out.0, mono_html,
        "sharded render must preserve monolithic style placement for split leading Raw doctype ops"
    );
}

#[test]
fn route_pending_and_error_components_with_incoming_if_edges_stay_named_in_v6_shell() {
    use std::collections::HashMap;
    use webui::{partition_protocol, WebUIProtocol};
    use webui_protocol::{
        ConditionExpr, FragmentList, InitialStateStrategy, WebUIFragment, WebUIFragmentBoundary,
        WebUIFragmentRoute,
    };

    // Both `pending-view` and `error-view` are targeted by eager `<if>` edges and have NO
    // `components` or `client_fragments` metadata; they must still remain in `named_roots`
    // so v6 shard planning and streaming state planning never return `MissingFragment`.
    let mut fragments = HashMap::new();
    fragments.insert(
        "index.html".to_string(),
        FragmentList {
            contains_boundary: true,
            fragments: vec![
                WebUIFragment::raw("<!DOCTYPE html><html><head>"),
                WebUIFragment::signal("}}}webui:head_start", true),
                WebUIFragment::signal("}}}webui:head_end", true),
                WebUIFragment::raw("</head><body>"),
                WebUIFragment::if_cond(ConditionExpr::identifier("previewPending"), "pending-view"),
                WebUIFragment::if_cond(ConditionExpr::identifier("previewError"), "error-view"),
                WebUIFragment {
                    fragment: Some(webui_protocol::web_ui_fragment::Fragment::Route(Box::new(
                        WebUIFragmentRoute {
                            path: "/mail".to_string(),
                            fragment_id: "mail-page".to_string(),
                            pending_component: "pending-view".to_string(),
                            error_component: "error-view".to_string(),
                            ..Default::default()
                        },
                    ))),
                },
                WebUIFragment::signal("}}}webui:body_end", true),
                WebUIFragment::raw("</body></html>"),
            ],
        },
    );
    fragments.insert(
        "mail-page".to_string(),
        FragmentList {
            contains_boundary: true,
            fragments: vec![
                WebUIFragment {
                    fragment: Some(webui_protocol::web_ui_fragment::Fragment::Boundary(
                        Box::new(WebUIFragmentBoundary {
                            declaration_id: 0,
                            owner_fragment_id: "mail-page".to_string(),
                            name: "feed".to_string(),
                            key: None,
                            may_repeat: false,
                            deferrable: true,
                            fallback_fragment_id: String::new(),
                        }),
                    )),
                },
                WebUIFragment::raw("<p>"),
                WebUIFragment::signal("msg", false),
                WebUIFragment::raw("</p>"),
                WebUIFragment {
                    fragment: Some(webui_protocol::web_ui_fragment::Fragment::BoundaryEnd(0)),
                },
            ],
        },
    );
    fragments.insert(
        "pending-view".to_string(),
        FragmentList {
            contains_boundary: false,
            fragments: vec![WebUIFragment::raw("<span>Loading</span>")],
        },
    );
    fragments.insert(
        "error-view".to_string(),
        FragmentList {
            contains_boundary: false,
            fragments: vec![WebUIFragment::raw("<span>Error</span>")],
        },
    );

    let mut ir = WebUIProtocol::new(fragments);
    ir.initial_state_strategy = InitialStateStrategy::Components as i32;
    ir.assign_build_id().expect("assign build id");

    let named = ir.named_root_ids_with_entry(Some("index.html"));
    assert!(
        named.contains("pending-view") && named.contains("error-view"),
        "route pending_component and error_component must stay in named_roots despite incoming eager <if> edges"
    );

    let mono_bytes = ir.to_bytes().expect("mono bytes");
    let shards = partition_protocol(
        &ir,
        "index.html",
        mono_bytes.len(),
        &ProtocolShardOptions::default(),
    )
    .expect("partition protocol");

    let mono = Arc::new(Protocol::from_bytes(&mono_bytes).expect("mono proto"));
    let sharded = Arc::new(Protocol::from_shell_bytes(&shards.shell.bytes).expect("sharded proto"));
    for s in &shards.shards {
        sharded.load_shard(s.id, &s.bytes).expect("load shard");
    }

    let mut route = sharded
        .prepare_shard_route("index.html", "/mail", ShardPlanMode::Streaming)
        .expect("prepare streaming shard route must resolve pending/error names");
    assert!(route.refresh().expect("route ready"));

    let handler = Arc::new(WebUIHandler::new());
    let state = json!({ "msg": "hi", "previewPending": false, "previewError": false });
    let mut mono_stream = StreamingSession::new(
        Arc::clone(&handler),
        Arc::clone(&mono),
        SessionOptions::new("index.html", "/mail"),
    )
    .expect("mono streaming session");
    let mut sharded_stream = route
        .stream_response(
            Arc::clone(&handler),
            SessionOptions::new("index.html", "/mail"),
        )
        .expect(
            "sharded streaming session must plan pending/error components without MissingFragment",
        );

    let m1 = mono_stream.start(&state).expect("mono start");
    let s1 = sharded_stream.start(&state).expect("sharded start");
    assert_eq!(s1.bytes, m1.bytes);
}
