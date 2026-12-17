// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Integration tests for automatic entry-document `<if>` pruning.

#![allow(clippy::disallowed_methods)]

use std::fs;
use std::process::Command;
use std::sync::Arc;

use serde_json::{json, Value};
use tempfile::TempDir;
use webui::{
    build, emit_js_ssr_from_protobuf, BuildOptions, CssStrategy, DomStrategy, JsSsrOptions,
    JsSsrPlugin, Plugin,
};
use webui_handler::plugin::webui::WebUIHydrationPlugin;
use webui_handler::{
    BoundaryMode, Protocol, RenderOptions, ResponseWriter, SessionOptions, StreamingSession,
    WebUIHandler,
};

#[derive(Default)]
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

fn extract_webui_data(html: &str) -> Value {
    let (_, tail) = html
        .split_once(r#"<script type="application/json" id="webui-data">"#)
        .expect("missing #webui-data script");
    let (json_str, _) = tail.split_once("</script>").expect("unterminated script");
    serde_json::from_str(json_str).expect("valid #webui-data JSON")
}

fn render_rust(protocol: &Protocol, state: &Value, path: &str) -> String {
    let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
    let mut writer = StringWriter::default();
    handler
        .render(
            protocol,
            state,
            &RenderOptions::new("index.html", path),
            &mut writer,
        )
        .expect("rust render");
    writer.0
}

fn render_js(js_path: &std::path::Path, state: &Value, path: &str) -> String {
    let runner = format!(
        "import * as m from {}; console.log(JSON.stringify(m.render({}, {{ requestPath: {} }})));",
        serde_json::to_string(&format!(
            "file:///{}",
            js_path.to_string_lossy().replace('\\', "/")
        ))
        .unwrap(),
        serde_json::to_string(state).unwrap(),
        serde_json::to_string(path).unwrap(),
    );
    let out = Command::new("node")
        .args(["--input-type=module", "-e", &runner])
        .output()
        .expect("run node");
    assert!(
        out.status.success(),
        "node failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout).expect("utf8 stdout");
    serde_json::from_str(stdout.trim()).expect("json string from node")
}

fn render_partial_js(
    js_path: &std::path::Path,
    state: &Value,
    path: &str,
    inventory: &str,
) -> String {
    let runner = format!(
        "import * as m from {}; console.log(JSON.stringify(m.renderPartial({}, 'index.html', {}, {})));",
        serde_json::to_string(&format!(
            "file:///{}",
            js_path.to_string_lossy().replace('\\', "/")
        ))
        .unwrap(),
        serde_json::to_string(state).unwrap(),
        serde_json::to_string(path).unwrap(),
        serde_json::to_string(inventory).unwrap(),
    );
    let out = Command::new("node")
        .args(["--input-type=module", "-e", &runner])
        .output()
        .expect("run node");
    assert!(
        out.status.success(),
        "node failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout).expect("utf8 stdout");
    serde_json::from_str(stdout.trim()).expect("json string from node")
}

/// Realistic multi-cohort fixture:
/// - `<app-header>` (interactive, always rendered; contains reactive `<if condition="showNotice"><header-notice>`)
/// - `<shared-chip>` (used in both `<app-header>` and `<content-feed>`)
/// - `<if condition="showFeed"><content-feed>` (gated cohort with 4 components + heavy CSS + templates)
fn multi_cohort_files() -> Vec<(&'static str, &'static str)> {
    vec![
        (
            "index.html",
            r#"<!doctype html>
<html lang="en">
<head><meta charset="utf-8"><title>Multi-Cohort App</title></head>
<body>
  <app-header title="{{headerTitle}}"></app-header>
  <if condition="showFeed">
    <content-feed heading="{{feedHeading}}"></content-feed>
  </if>
</body>
</html>"#,
        ),
        (
            "app-header/app-header.html",
            r#"<header class="app-header">
  <h1>{{title}}</h1>
  <shared-chip label="{{badgeText}}"></shared-chip>
  <button @click="{toggleNotice()}">Toggle</button>
  <if condition="showNotice">
    <header-notice text="{{noticeText}}"></header-notice>
  </if>
</header>"#,
        ),
        (
            "app-header/app-header.css",
            ".app-header { display: flex; align-items: center; gap: 12px; padding: 16px; background: #111827; color: #f9fafb; }\n",
        ),
        (
            "app-header/app-header.ts",
            r#"import { WebUIElement, observable, attr } from '@microsoft/webui-framework';
export class AppHeader extends WebUIElement {
  @attr title = '';
  @observable showNotice = false;
  toggleNotice() { this.showNotice = !this.showNotice; }
}
customElements.define('app-header', AppHeader);"#,
        ),
        (
            "header-notice/header-notice.html",
            r#"<div class="header-notice">{{text}}</div>"#,
        ),
        (
            "header-notice/header-notice.css",
            ".header-notice { padding: 8px 12px; border-radius: 6px; background: #fef3c7; color: #92400e; }\n",
        ),
        (
            "header-notice/header-notice.ts",
            r#"import { WebUIElement, attr } from '@microsoft/webui-framework';
export class HeaderNotice extends WebUIElement {
  @attr text = '';
}
customElements.define('header-notice', HeaderNotice);"#,
        ),
        (
            "shared-chip/shared-chip.html",
            r#"<span class="shared-chip">{{label}}</span>"#,
        ),
        (
            "shared-chip/shared-chip.css",
            ".shared-chip { display: inline-flex; padding: 2px 8px; border-radius: 999px; font-size: 12px; background: #e5e7eb; }\n",
        ),
        (
            "content-feed/content-feed.html",
            r#"<section class="content-feed">
  <h2>{{heading}}</h2>
  <shared-chip label="{{feedCategory}}"></shared-chip>
  <for each="article in feedItems">
    <feed-card headline="{{article.title}}" summary="{{article.summary}}" author="{{article.author}}" tag="{{article.tag}}"></feed-card>
  </for>
</section>"#,
        ),
        (
            "content-feed/content-feed.css",
            concat!(
                ".content-feed { display: grid; grid-template-columns: repeat(auto-fill, minmax(280px, 1fr)); gap: 20px; padding: 24px; }\n",
                ".content-feed h2 { grid-column: 1 / -1; font-size: 24px; font-weight: 700; margin: 0 0 8px; }\n",
                ".content-feed-divider { border-top: 1px solid #d1d5db; margin: 16px 0; }\n",
            ),
        ),
        (
            "content-feed/content-feed.ts",
            r#"import { WebUIElement, observable } from '@microsoft/webui-framework';
export class ContentFeed extends WebUIElement {
  @observable feedItems: unknown[] = [];
  @observable feedCategory = '';
}
customElements.define('content-feed', ContentFeed);"#,
        ),
        (
            "feed-card/feed-card.html",
            r#"<article class="feed-card">
  <feed-badge tag="{{tag}}"></feed-badge>
  <h3>{{headline}}</h3>
  <p>{{summary}}</p>
  <button @click="{like()}">Like ({{likes}})</button>
  <feed-author name="{{author}}"></feed-author>
</article>"#,
        ),
        (
            "feed-card/feed-card.ts",
            r#"import { WebUIElement, observable, attr } from '@microsoft/webui-framework';
export class FeedCard extends WebUIElement {
  @attr headline = '';
  @observable likes = 0;
  like() { this.likes += 1; }
}
customElements.define('feed-card', FeedCard);"#,
        ),
        (
            "feed-card/feed-card.css",
            concat!(
                ".feed-card { display: flex; flex-direction: column; gap: 10px; padding: 18px; border: 1px solid #e5e7eb; border-radius: 12px; background: #ffffff; box-shadow: 0 2px 6px rgba(0,0,0,0.06); }\n",
                ".feed-card h3 { font-size: 18px; line-height: 1.3; margin: 0; color: #111827; }\n",
                ".feed-card p { font-size: 14px; line-height: 1.5; margin: 0; color: #4b5563; }\n",
            ),
        ),
        (
            "feed-badge/feed-badge.html",
            r#"<span class="feed-badge">{{tag}}</span>"#,
        ),
        (
            "feed-badge/feed-badge.css",
            ".feed-badge { align-self: flex-start; padding: 2px 10px; border-radius: 6px; font-weight: 600; font-size: 11px; text-transform: uppercase; background: #dbeafe; color: #1e40af; }\n",
        ),
        (
            "feed-author/feed-author.html",
            r#"<footer class="feed-author"><span class="feed-author-dot"></span><span>{{name}}</span></footer>"#,
        ),
        (
            "feed-author/feed-author.css",
            ".feed-author { display: flex; align-items: center; gap: 6px; font-size: 12px; color: #6b7280; }\n.feed-author-dot { width: 8px; height: 8px; border-radius: 50%; background: #10b981; }\n",
        ),
    ]
}

fn build_fixture(
    files: &[(&str, &str)],
    css: CssStrategy,
    dom: DomStrategy,
    css_bundle: bool,
) -> (TempDir, webui::BuildResult, Protocol, std::path::PathBuf) {
    let dir = TempDir::new().expect("tempdir");
    let app_dir = dir.path().join("app");
    for (name, content) in files {
        let p = app_dir.join(name);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&p, content).unwrap();
    }
    let res = build(BuildOptions {
        app_dir,
        entry: "index.html".to_owned(),
        css,
        dom,
        css_bundle,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("webui::build");
    let js_code = emit_js_ssr_from_protobuf(
        &res.protocol_bytes,
        &JsSsrOptions {
            default_entry: "index.html".to_owned(),
            plugin: JsSsrPlugin::WebUI,
        },
    )
    .expect("emit js ssr");
    let js_path = dir.path().join("app.ssr.mjs");
    fs::write(&js_path, js_code).unwrap();
    let protocol = Protocol::from_protobuf(&res.protocol_bytes).expect("decode protocol");
    (dir, res, protocol, js_path)
}

#[test]
fn multi_cohort_pruning_matrix_css_dom_bundle_and_js_parity() {
    let files = multi_cohort_files();
    let state_false = json!({
        "headerTitle": "Dashboard",
        "badgeText": "Beta",
        "showNotice": false,
        "noticeText": "Maintenance at 02:00",
        "showFeed": false,
        "feedHeading": "Latest Articles",
        "feedCategory": "Engineering",
        "feedItems": [
            { "title": "Item 1", "summary": "Summary 1", "author": "Alice", "tag": "Rust" },
            { "title": "Item 2", "summary": "Summary 2", "author": "Bob", "tag": "Web" }
        ]
    });
    let state_true = json!({
        "headerTitle": "Dashboard",
        "badgeText": "Beta",
        "showNotice": false,
        "noticeText": "Maintenance at 02:00",
        "showFeed": true,
        "feedHeading": "Latest Articles",
        "feedCategory": "Engineering",
        "feedItems": [
            { "title": "Item 1", "summary": "Summary 1", "author": "Alice", "tag": "Rust" },
            { "title": "Item 2", "summary": "Summary 2", "author": "Bob", "tag": "Web" }
        ]
    });

    let matrix = [
        ("light+link", CssStrategy::Link, DomStrategy::Light, false),
        ("light+style", CssStrategy::Style, DomStrategy::Light, false),
        (
            "light+module",
            CssStrategy::Module,
            DomStrategy::Light,
            false,
        ),
        (
            "light+link+bundle",
            CssStrategy::Link,
            DomStrategy::Light,
            true,
        ),
        (
            "light+style+bundle",
            CssStrategy::Style,
            DomStrategy::Light,
            true,
        ),
        ("shadow+link", CssStrategy::Link, DomStrategy::Shadow, false),
        (
            "shadow+style",
            CssStrategy::Style,
            DomStrategy::Shadow,
            false,
        ),
        (
            "shadow+module",
            CssStrategy::Module,
            DomStrategy::Shadow,
            false,
        ),
    ];

    for (label, css, dom, css_bundle) in matrix {
        let (_dir, res, protocol, js_path) = build_fixture(&files, css, dom, css_bundle);

        // Zero lazy packs generated!
        assert!(
            res.lazy_pack_files.is_empty(),
            "{label}: must emit 0 lazy packs"
        );
        assert!(
            res.lazy_scripts_module.is_none(),
            "{label}: must not emit lazy.webui.js"
        );

        let html_false = render_rust(&protocol, &state_false, "/");
        let html_true = render_rust(&protocol, &state_true, "/");
        let js_false = render_js(&js_path, &state_false, "/");
        let js_true = render_js(&js_path, &state_true, "/");

        // 100% byte-for-byte parity with AOT JS SSR!
        assert_eq!(
            html_false, js_false,
            "{label} [showFeed=false] Rust vs JS mismatch"
        );
        assert_eq!(
            html_true, js_true,
            "{label} [showFeed=true] Rust vs JS mismatch"
        );

        // Zero lazy style markers!
        assert!(!html_false.contains("data-webui-lazy-style"), "{label}");
        assert!(!html_true.contains("data-webui-lazy-style"), "{label}");

        // showFeed: false must contain ZERO feed components or exclusive feed CSS!
        for forbidden in ["content-feed", "feed-card", "feed-badge", "feed-author"] {
            assert!(
                !html_false.contains(forbidden),
                "{label}: showFeed=false leaked `{forbidden}` into HTML:\n{html_false}"
            );
        }

        let data_false = extract_webui_data(&html_false);
        let data_true = extract_webui_data(&html_true);

        // Build identity is identical across both requests!
        assert_eq!(data_false["buildId"], data_true["buildId"], "{label}");

        // Component-level reactive `<if condition="showNotice"><header-notice>` MUST stay in templates!
        let tmpls_false = data_false["templates"].as_object().expect("templates obj");
        assert!(tmpls_false.contains_key("app-header"), "{label}");
        assert!(
            tmpls_false.contains_key("header-notice"),
            "{label}: reactive component <if> inside <app-header> must NOT be pruned!"
        );
        assert!(html_false.contains("shared-chip"), "{label}");
        assert!(!tmpls_false.contains_key("content-feed"), "{label}");
        assert!(!tmpls_false.contains_key("feed-card"), "{label}");

        // State projection: showFeed=false omits content-feed's hydration keys (`feedItems`, `feedCategory`)!
        let st_false = data_false["state"].as_object().expect("state obj");
        assert!(
            !st_false.contains_key("feedItems"),
            "{label}: feedItems leaked"
        );
        assert!(
            !st_false.contains_key("feedCategory"),
            "{label}: feedCategory leaked"
        );
        let st_true = data_true["state"].as_object().expect("state obj");
        assert!(
            st_true.contains_key("feedItems"),
            "{label}: showFeed=true missing feedItems"
        );

        // showFeed: true includes all non-inlined feed templates and renders feed markup + #762 inlined leaf CSS eagerly!
        let tmpls_true = data_true["templates"].as_object().expect("templates obj");
        for required in ["app-header", "header-notice", "content-feed", "feed-card"] {
            assert!(
                tmpls_true.contains_key(required),
                "{label}: showFeed=true missing template `{required}`"
            );
        }
        // `#762` inlines scriptless Light-DOM leaves (`feed-badge`, `feed-author`) in Light mode,
        // while keeping their CSS in `html_true` and pruning it completely in `html_false`!
        assert!(
            html_true.contains("feed-badge"),
            "{label}: showFeed=true missing feed-badge"
        );
        assert!(
            html_true.contains("feed-author"),
            "{label}: showFeed=true missing feed-author"
        );
        if dom == DomStrategy::Shadow {
            assert!(tmpls_true.contains_key("feed-badge"), "{label}");
            assert!(tmpls_true.contains_key("feed-author"), "{label}");
        }
        assert!(html_true.contains("Latest Articles"), "{label}");
        assert!(html_true.contains("Item 1"), "{label}");

        // Verify inventory compatibility with render_partial!
        let inv_false = data_false["inventory"].as_str().unwrap();
        let inv_true = data_true["inventory"].as_str().unwrap();
        let partial_from_false = protocol
            .render_partial(state_true.clone(), "index.html", "/", inv_false)
            .expect("partial from false");
        let partial_from_false_js = render_partial_js(&js_path, &state_true, "/", inv_false);
        let pf_json: Value = serde_json::from_str(&partial_from_false).unwrap();
        let pf_js_json: Value = serde_json::from_str(&partial_from_false_js).unwrap();
        assert_eq!(pf_json, pf_js_json, "{label} partial parity");
        assert!(
            pf_json["templates"]
                .as_object()
                .unwrap()
                .contains_key("content-feed"),
            "{label}: partial using showFeed=false inventory must deliver content-feed"
        );
        assert!(
            !pf_json["templates"]
                .as_object()
                .unwrap()
                .contains_key("app-header"),
            "{label}: partial using showFeed=false inventory must NOT re-send app-header"
        );
        let partial_from_true = protocol
            .render_partial(state_true.clone(), "index.html", "/", inv_true)
            .expect("partial from true");
        let pt_json: Value = serde_json::from_str(&partial_from_true).unwrap();
        assert!(
            !pt_json["templates"]
                .as_object()
                .unwrap()
                .contains_key("content-feed"),
            "{label}: partial using showFeed=true inventory must omit content-feed"
        );

        // Verify `--css-bundle` groups contiguous feed-exclusive stylesheets
        // (`feed-card`, `feed-badge`, `feed-author`) into a single chunk instead
        // of shattering them across the already-owned `shared-chip` gap.
        if css_bundle {
            let bundled_feed_chunk =
                res.protocol.style_chunks.iter().any(|chunk| {
                    chunk.component_tags == ["feed-card", "feed-badge", "feed-author"]
                });
            assert!(
                bundled_feed_chunk,
                "{label}: expected contiguous feed-exclusive chunk, got {:?}",
                res.protocol
                    .style_chunks
                    .iter()
                    .map(|c| &c.component_tags)
                    .collect::<Vec<_>>()
            );
        }
    }
}

#[test]
fn edge_cases_nested_if_for_route_and_w_inline() {
    let files = vec![
        (
            "index.html",
            r#"<!doctype html>
<html>
<head><title>Edge Cases</title></head>
<body>
  <base-shell></base-shell>
  <if condition="outerFlag">
    <if condition="innerFlag">
      <nested-box></nested-box>
    </if>
  </if>
  <for each="row in rows">
    <if condition="row.enabled">
      <loop-badge label="{{row.name}}"></loop-badge>
    </if>
  </for>
  <if condition="showInlined">
    <inline-pill text="Hi"></inline-pill>
  </if>
  <if condition="showRoutes">
    <route path="/" component="home-page"></route>
    <route path="/about" component="about-page"></route>
  </if>
</body>
</html>"#,
        ),
        (
            "base-shell/base-shell.html",
            "<div class=\"base-shell\">Base</div>",
        ),
        (
            "base-shell/base-shell.css",
            ".base-shell { color: #111; }\n",
        ),
        (
            "nested-box/nested-box.html",
            "<div class=\"nested-box\">Nested</div>",
        ),
        (
            "nested-box/nested-box.css",
            ".nested-box { color: #222; }\n",
        ),
        (
            "loop-badge/loop-badge.html",
            "<span class=\"loop-badge\">{{label}}</span>",
        ),
        (
            "loop-badge/loop-badge.css",
            ".loop-badge { color: #333; }\n",
        ),
        (
            "inline-pill/inline-pill.html",
            "<template w-inline><span class=\"inline-pill\">{{text}}</span></template>",
        ),
        (
            "inline-pill/inline-pill.css",
            ".inline-pill { color: #444; }\n",
        ),
        (
            "home-page/home-page.html",
            "<main class=\"home-page\">Home</main>",
        ),
        ("home-page/home-page.css", ".home-page { color: #555; }\n"),
        (
            "about-page/about-page.html",
            "<main class=\"about-page\">About</main>",
        ),
        (
            "about-page/about-page.css",
            ".about-page { color: #666; }\n",
        ),
    ];

    for (css, bundle) in [
        (CssStrategy::Link, false),
        (CssStrategy::Style, false),
        (CssStrategy::Link, true),
    ] {
        let (_dir, _res, protocol, js_path) =
            build_fixture(&files, css, DomStrategy::Light, bundle);

        // 1. All false / empty rows -> only base-shell!
        let s0 = json!({
            "outerFlag": true,
            "innerFlag": false,
            "rows": [{ "enabled": false, "name": "a" }],
            "showInlined": false,
            "showRoutes": false
        });
        let h0 = render_rust(&protocol, &s0, "/");
        assert_eq!(h0, render_js(&js_path, &s0, "/"));
        assert!(h0.contains("base-shell"));
        for absent in [
            "nested-box",
            "loop-badge",
            "inline-pill",
            "home-page",
            "about-page",
        ] {
            assert!(!h0.contains(absent), "s0 leaked {absent}: {h0}");
        }
        let d0 = extract_webui_data(&h0);
        assert!(d0.get("chain").is_none(), "s0 should have no route chain");

        // 2. Empty rows also prunes loop-badge; nested both true includes nested-box; inlined true includes inline-pill CSS!
        let s1 = json!({
            "outerFlag": true,
            "innerFlag": true,
            "rows": [],
            "showInlined": true,
            "showRoutes": false
        });
        let h1 = render_rust(&protocol, &s1, "/");
        assert_eq!(h1, render_js(&js_path, &s1, "/"));
        assert!(h1.contains("nested-box"));
        assert!(h1.contains("inline-pill"));
        assert!(!h1.contains("loop-badge"));
        assert!(!h1.contains("home-page"));

        // 3. One enabled row + showRoutes=true -> loop-badge + home-page included, about-page excluded!
        let s2 = json!({
            "outerFlag": false,
            "innerFlag": true,
            "rows": [
                { "enabled": false, "name": "off" },
                { "enabled": true, "name": "on" }
            ],
            "showInlined": false,
            "showRoutes": true
        });
        let h2 = render_rust(&protocol, &s2, "/");
        assert_eq!(h2, render_js(&js_path, &s2, "/"));
        assert!(!h2.contains("nested-box"));
        assert!(h2.contains("loop-badge"));
        assert!(!h2.contains("inline-pill"));
        assert!(h2.contains("home-page"));
        let d2 = extract_webui_data(&h2);
        assert_eq!(d2["chain"][0]["component"], "home-page");
        assert!(!d2["templates"]
            .as_object()
            .unwrap()
            .contains_key("about-page"));
        assert!(!d2["componentStyles"]["resources"]
            .as_object()
            .unwrap()
            .contains_key("about-page"));
    }
}

#[test]
fn streaming_ssr_entry_if_outside_and_inside_deferred_boundary() {
    let files = vec![
        (
            "index.html",
            r#"<!doctype html>
<html>
<head><title>Streaming Entry If</title></head>
<body>
  <boundary name="shell">
    <if condition="showShellBanner">
      <shell-banner></shell-banner>
    </if>
  </boundary>
  <boundary name="feed" defer>
    <fallback><div class="loading">Loading...</div></fallback>
    <if condition="showFeed">
      <stream-feed></stream-feed>
    </if>
  </boundary>
</body>
</html>"#,
        ),
        (
            "shell-banner/shell-banner.html",
            "<div class=\"shell-banner\">Banner</div>",
        ),
        (
            "shell-banner/shell-banner.css",
            ".shell-banner { background: #1e293b; color: #fff; }\n",
        ),
        (
            "stream-feed/stream-feed.html",
            "<section class=\"stream-feed\">Feed</section>",
        ),
        (
            "stream-feed/stream-feed.css",
            ".stream-feed { padding: 20px; background: #f8fafc; }\n",
        ),
    ];

    for (css, bundle) in [
        (CssStrategy::Link, false),
        (CssStrategy::Style, false),
        (CssStrategy::Link, true),
    ] {
        let (_dir, _res, protocol, _js_path) =
            build_fixture(&files, css, DomStrategy::Light, bundle);

        let protocol = Arc::new(protocol);
        let handler = Arc::new(WebUIHandler::with_plugin(|| {
            Box::new(WebUIHydrationPlugin::new())
        }));

        // Case A: shellBanner=false, boundary resolves showFeed=false
        {
            let mut session = StreamingSession::new(
                Arc::clone(&handler),
                Arc::clone(&protocol),
                SessionOptions::new("index.html", "/"),
            )
            .expect("session");
            let step0 = session
                .start(&json!({ "showShellBanner": false }))
                .expect("start");
            let head_html = String::from_utf8(step0.bytes).unwrap();
            assert!(
                !head_html.contains("stream-feed"),
                "head leaked trailing deferred boundary stream-feed: {head_html}"
            );
            let b_shell = step0.boundary.expect("shell boundary").instance_id;
            let step_shell = session
                .resume(
                    b_shell,
                    &json!({ "showShellBanner": false }),
                    BoundaryMode::Final,
                )
                .expect("resume shell false");
            let shell_html = String::from_utf8(step_shell.bytes).unwrap();
            assert!(
                !shell_html.contains("<shell-banner") && !shell_html.contains("\"templates\""),
                "false shell leaked shell-banner markup or template: {shell_html}"
            );
            let step_feed_disc = session.advance().expect("advance to feed");
            let b_feed = step_feed_disc.boundary.expect("feed boundary").instance_id;
            // Calling advance() while a deferrable boundary is pending defers it to body_end!
            let _ = session.advance().expect("defer feed");
            let res = session
                .resume(
                    b_feed,
                    &json!({ "showShellBanner": false, "showFeed": false }),
                    BoundaryMode::Final,
                )
                .expect("resume feed false");
            let body_html = String::from_utf8(res.bytes).unwrap();
            assert!(
                !body_html.contains("stream-feed"),
                "false boundary leaked stream-feed: {body_html}"
            );
            let fin = session.advance().expect("finish");
            assert!(fin.done);
        }

        // Case B: shellBanner=true, boundary resolves showFeed=true (showFeed ONLY known at resume!)
        {
            let mut session = StreamingSession::new(
                Arc::clone(&handler),
                Arc::clone(&protocol),
                SessionOptions::new("index.html", "/"),
            )
            .expect("session");
            let step0 = session
                .start(&json!({ "showShellBanner": true }))
                .expect("start");
            let head_html = String::from_utf8(step0.bytes).unwrap();
            assert!(
                head_html.contains("data-webui-resource=\"shell-banner\""),
                "earlier deferrable boundary keeps eager head CSS to preserve cascade order: {head_html}"
            );
            assert!(
                !head_html.contains("stream-feed"),
                "head must NOT pre-emit trailing deferred boundary stream-feed CSS: {head_html}"
            );
            let b_shell = step0.boundary.expect("shell boundary").instance_id;
            let step_shell = session
                .resume(
                    b_shell,
                    &json!({ "showShellBanner": true }),
                    BoundaryMode::Final,
                )
                .expect("resume shell true");
            let shell_html = String::from_utf8(step_shell.bytes).unwrap();
            assert!(shell_html.contains("<shell-banner"), "{shell_html}");
            let step_feed_disc = session.advance().expect("advance to feed");
            let b_feed = step_feed_disc.boundary.expect("feed boundary").instance_id;
            let _ = session.advance().expect("defer feed");
            let res = session
                .resume(
                    b_feed,
                    &json!({ "showShellBanner": true, "showFeed": true }),
                    BoundaryMode::Final,
                )
                .expect("resume feed true");
            let body_html = String::from_utf8(res.bytes).unwrap();
            assert!(
                body_html.contains("data-webui-resource=\"stream-feed\""),
                "resumed boundary must emit stream-feed CSS inline: {body_html}"
            );
            assert!(body_html.contains("<stream-feed"), "{body_html}");
            let fin = session.advance().expect("finish");
            assert!(fin.done);
        }
    }
}

#[test]
fn component_asset_roots_and_required_capabilities_preserved() {
    let mut files = multi_cohort_files();
    // asset-dialog uses `feed-badge`, which in index.html ONLY lives inside
    // `<if condition="showFeed">`. Because that branch is prunable, the asset
    // planner must NOT externalize `feed-badge` as a guaranteed entry template.
    files.push((
        "asset-dialog/asset-dialog.html",
        "<dialog class=\"asset-dialog\"><feed-badge category=\"Modal\"></feed-badge></dialog>",
    ));
    files.push((
        "asset-dialog/asset-dialog.css",
        ".asset-dialog { padding: 24px; }\n",
    ));

    let dir = TempDir::new().expect("tempdir");
    let app_dir = dir.path().join("app");
    for (name, content) in &files {
        let p = app_dir.join(name);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&p, content).unwrap();
    }
    let res = build(BuildOptions {
        app_dir,
        entry: "index.html".to_owned(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        css_bundle: true,
        plugin: Some(Plugin::WebUI),
        component_asset_roots: vec!["asset-dialog".to_owned()],
        ..BuildOptions::default()
    })
    .expect("build with componentAssetRoots");

    // 1. RequiredCapabilities still derives LightLink for the build!
    assert_eq!(
        res.required_capabilities.styles,
        Some(webui::RequiredStyleCapability::LightLink),
        "RequiredCapabilities must still detect LightLink styles"
    );

    // 2. Entry protocol retains content-feed (for showFeed=true) AND prunes asset-dialog,
    //    while asset-dialog's generated asset bundles `feed-badge` instead of externalizing it!
    assert!(res.protocol.components.contains_key("content-feed"));
    assert!(!res.protocol.components.contains_key("asset-dialog"));
    assert!(!res.component_asset_files.is_empty());
    let all_asset_js: String = res
        .component_asset_files
        .iter()
        .map(|f| f.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        all_asset_js.contains("feed-badge")
            && !all_asset_js.contains("Component asset requires entry template"),
        "component asset must bundle feed-badge rather than externalizing a prunable entry-<if> component: {all_asset_js}"
    );

    // 3. Rendering showFeed=false omits content-feed while still emitting component asset style link/manifest!
    let protocol = Protocol::from_protobuf(&res.protocol_bytes).expect("decode");
    let html_false = render_rust(
        &protocol,
        &json!({ "headerTitle": "Dash", "badgeText": "v1", "showNotice": false, "showFeed": false }),
        "/",
    );
    assert!(!html_false.contains("content-feed"));
    assert!(html_false.contains("asset-dialog"));

    let html_true = render_rust(
        &protocol,
        &json!({ "headerTitle": "Dash", "badgeText": "v1", "showNotice": false, "showFeed": true, "feedHeading": "News", "feedCategory": "All", "feedItems": [] }),
        "/",
    );
    assert!(html_true.contains("content-feed"));
    assert!(html_true.contains("asset-dialog"));
}

#[test]
fn keep_client_templates_preserves_false_entry_if_for_imperative_mounts() {
    let files = multi_cohort_files();
    for (css, css_bundle) in [
        (CssStrategy::Link, false),
        (CssStrategy::Style, false),
        (CssStrategy::Module, false),
        (CssStrategy::Link, true),
    ] {
        let dir = TempDir::new().expect("tempdir");
        let app_dir = dir.path().join("app");
        for (name, content) in &files {
            let p = app_dir.join(name);
            if let Some(parent) = p.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(&p, content).unwrap();
        }
        let res = build(BuildOptions {
            app_dir,
            entry: "index.html".to_owned(),
            css,
            dom: DomStrategy::Light,
            css_bundle,
            keep_client_templates: true,
            plugin: Some(Plugin::WebUI),
            ..BuildOptions::default()
        })
        .expect("build with keep_client_templates");

        assert!(
            res.protocol
                .prunable_entry_if_fragments(&["index.html"])
                .is_empty(),
            "keep_client_templates must disable prunable entry <if> fragments"
        );
        let js_src = emit_js_ssr_from_protobuf(
            &res.protocol_bytes,
            &JsSsrOptions {
                plugin: JsSsrPlugin::WebUI,
                ..JsSsrOptions::default()
            },
        )
        .expect("js ssr");
        let js_path = dir.path().join("ssr.mjs");
        fs::write(&js_path, js_src).unwrap();
        let protocol = Protocol::from_protobuf(&res.protocol_bytes).expect("decode");

        let state_false = json!({
            "headerTitle": "Dash",
            "badgeText": "v1",
            "showNotice": false,
            "showFeed": false
        });
        let html_rust = render_rust(&protocol, &state_false, "/");
        let html_js = render_js(&js_path, &state_false, "/");
        assert_eq!(
            html_rust, html_js,
            "keep_client_templates parity ({css:?}, bundle={css_bundle})"
        );
        let data = extract_webui_data(&html_rust);
        assert!(
            data["templates"]
                .as_object()
                .unwrap()
                .contains_key("content-feed"),
            "keep_client_templates must preserve false-branch templates"
        );
        let index_closure: Vec<&str> = data["componentStyles"]["closures"]["index.html"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        let has_feed_css = index_closure.contains(&"content-feed")
            || res.protocol.style_chunks.iter().any(|chunk| {
                index_closure.contains(&chunk.name.as_str())
                    && chunk.component_tags.iter().any(|t| t == "content-feed")
            });
        assert!(
            has_feed_css,
            "keep_client_templates must preserve false-branch CSS ({css:?}, bundle={css_bundle}): closure={index_closure:?}"
        );
    }

    // FAST plugins (FastV2 / FastV3) also disable entry-<if> pruning so
    // imperative FAST client creation and renderPartial retain templates.
    for plugin in [Plugin::FastV2, Plugin::FastV3] {
        let dir = TempDir::new().expect("tempdir");
        let app_dir = dir.path().join("app");
        for (name, content) in &[
            (
                "page.html",
                "<!doctype html><html><head><title>FAST</title></head><body><if condition=\"show\"><fast-card></fast-card></if></body></html>",
            ),
            ("fast-card/fast-card.html", "<div>FAST</div>"),
            ("fast-card/fast-card.css", "div { color: navy; }\n"),
        ] {
            let p = app_dir.join(name);
            if let Some(parent) = p.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(&p, content).unwrap();
        }
        let res = build(BuildOptions {
            app_dir,
            entry: "page.html".to_owned(),
            css: CssStrategy::Link,
            dom: DomStrategy::Shadow,
            plugin: Some(plugin),
            ..BuildOptions::default()
        })
        .expect("build FAST");
        assert!(
            res.protocol
                .prunable_entry_if_fragments(&["page.html"])
                .is_empty(),
            "{plugin:?} must not prune entry <if> branches"
        );
        let protocol = Protocol::from_protobuf(&res.protocol_bytes).expect("decode");
        let partial = protocol
            .render_partial(json!({}), "page.html", "/", "")
            .expect("FAST partial");
        let pjson: Value = serde_json::from_str(&partial).unwrap();
        assert!(
            pjson["templates"]
                .as_object()
                .unwrap()
                .contains_key("fast-card"),
            "{plugin:?} render_partial with falsy entry <if> must keep fast-card template"
        );
    }
}

#[test]
fn entry_if_css_cascade_order_and_loop_order_independence() {
    let files = vec![
        (
            "index.html",
            r#"<!doctype html>
<html>
<head><title>Cascade Order</title></head>
<body>
  <first-box></first-box>
  <if condition="showA">
    <a-card></a-card>
  </if>
  <b-card></b-card>
  <for each="row in rows">
    <if condition="row.isC">
      <c-card></c-card>
    </if>
    <if condition="row.isD">
      <d-card></d-card>
    </if>
  </for>
</body>
</html>"#,
        ),
        ("first-box/first-box.html", "<div class=\"first\">1</div>"),
        ("first-box/first-box.css", ".first { color: #111; }\n"),
        ("a-card/a-card.html", "<div class=\"a\">A</div>"),
        ("a-card/a-card.css", ".a { color: #222; }\n"),
        ("b-card/b-card.html", "<div class=\"b\">B</div>"),
        ("b-card/b-card.css", ".b { color: #333; }\n"),
        ("c-card/c-card.html", "<div class=\"c\">C</div>"),
        ("c-card/c-card.css", ".c { color: #444; }\n"),
        ("d-card/d-card.html", "<div class=\"d\">D</div>"),
        ("d-card/d-card.css", ".d { color: #555; }\n"),
    ];

    for (css, bundle) in [
        (CssStrategy::Link, false),
        (CssStrategy::Style, false),
        (CssStrategy::Module, false),
        (CssStrategy::Link, true),
    ] {
        let (_dir, _res, protocol, js_path) =
            build_fixture(&files, css, DomStrategy::Light, bundle);

        // Rows trigger D before C in runtime iteration order, while protocol source order is
        // first-box -> a-card -> b-card -> c-card -> d-card.
        let state = json!({
            "showA": true,
            "rows": [
                { "isC": false, "isD": true },
                { "isC": true, "isD": false }
            ]
        });
        let html_rust = render_rust(&protocol, &state, "/");
        let html_js = render_js(&js_path, &state, "/");
        assert_eq!(
            html_rust, html_js,
            "cascade order parity ({css:?}, bundle={bundle})"
        );

        let head = html_rust.split("</head>").next().unwrap_or("");
        let pos_first = head
            .find("data-webui-resource=\"first-box\"")
            .expect("first-box");
        let pos_a = head.find("data-webui-resource=\"a-card\"").expect("a-card");
        let pos_b = head.find("data-webui-resource=\"b-card\"").expect("b-card");
        let pos_c = head.find("data-webui-resource=\"c-card\"").expect("c-card");
        let pos_d = head.find("data-webui-resource=\"d-card\"").expect("d-card");
        assert!(
            pos_first < pos_a && pos_a < pos_b && pos_b < pos_c && pos_c < pos_d,
            "head CSS must preserve exact source order ({css:?}, bundle={bundle}): {head}"
        );

        let data = extract_webui_data(&html_rust);
        let closure: Vec<&str> = data["componentStyles"]["closures"]["index.html"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(
            closure,
            vec!["first-box", "a-card", "b-card", "c-card", "d-card"],
            "componentStyles.closures[index.html] must match exact source order ({css:?}, bundle={bundle})"
        );
    }
}

#[test]
fn matches_route_preserves_routes_beneath_lazy_if() {
    let files = vec![
        (
            "index.html",
            r#"<!doctype html>
<html>
<head><title>Lazy Route</title></head>
<body>
  <if condition="showLazy" lazy>
    <route path="/lazy-page" component="lazy-page"></route>
  </if>
</body>
</html>"#,
        ),
        ("lazy-page/lazy-page.html", "<main>Lazy</main>"),
        ("lazy-page/lazy-page.css", "main { color: green; }\n"),
    ];
    let dir = TempDir::new().expect("tempdir");
    let app_dir = dir.path().join("app");
    for (name, content) in &files {
        let p = app_dir.join(name);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&p, content).unwrap();
    }
    let res = build(BuildOptions {
        app_dir,
        entry: "index.html".to_owned(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("build lazy route");
    let protocol = Protocol::from_protobuf(&res.protocol_bytes).expect("decode");

    assert!(
        protocol.matches_route("index.html", "/lazy-page"),
        "matches_route must still discover routes inside <if lazy>"
    );
    let html_true = render_rust(&protocol, &json!({ "showLazy": true }), "/lazy-page");
    assert!(html_true.contains("lazy-page"));
}

#[test]
fn streaming_boundary_entry_if_refreshes_route_chain_and_preserves_routed_w_inline() {
    // 1. Streaming boundary-enclosed entry <if> containing <route> must refresh the cached route
    //    chain when the boundary resolves showRoutes=true, so Checkpoint 1 publishes `chain`.
    let route_files = vec![
        (
            "index.html",
            r#"<!doctype html>
<html>
<head><title>Streaming Boundary Route</title></head>
<body>
  <boundary name="nav">
    <if condition="showRoutes">
      <route path="/" component="home-page"></route>
    </if>
  </boundary>
</body>
</html>"#,
        ),
        ("home-page/home-page.html", "<main>Home</main>"),
        ("home-page/home-page.css", "main { color: navy; }\n"),
    ];
    let (_dir, _res, protocol, _js_path) =
        build_fixture(&route_files, CssStrategy::Link, DomStrategy::Light, false);
    let protocol = Arc::new(protocol);
    let handler = Arc::new(WebUIHandler::with_plugin(|| {
        Box::new(WebUIHydrationPlugin::new())
    }));
    let mut session = StreamingSession::new(
        Arc::clone(&handler),
        Arc::clone(&protocol),
        SessionOptions::new("index.html", "/"),
    )
    .expect("session");
    let step0 = session.start(&json!({})).expect("start");
    let b_nav = step0.boundary.expect("nav boundary").instance_id;
    let step1 = session
        .resume(b_nav, &json!({ "showRoutes": true }), BoundaryMode::Final)
        .expect("resume nav");
    let step2 = session.advance().expect("finish");
    assert!(step2.done);
    let full = format!(
        "{}{}{}",
        String::from_utf8(step0.bytes).unwrap(),
        String::from_utf8(step1.bytes).unwrap(),
        String::from_utf8(step2.bytes).unwrap(),
    );
    assert!(
        full.contains("\"component\":\"home-page\""),
        "Checkpoint 1 must publish refreshed route chain after boundary entry <if> resolves: {full}"
    );

    // 2. Routed Link streaming page with boundary-enclosed entry <if> containing hostless
    //    <template w-inline> CSS keeps document-lifetime ownership in index.html's closure.
    let w_inline_files = vec![
        (
            "index.html",
            r#"<!doctype html>
<html>
<head><title>Routed Inline Boundary</title></head>
<body>
  <route path="/" component="home-page"></route>
  <boundary name="late" defer>
    <fallback><div>Loading</div></fallback>
    <if condition="showLate">
      <inline-pill text="Late"></inline-pill>
    </if>
  </boundary>
</body>
</html>"#,
        ),
        ("home-page/home-page.html", "<main>Home</main>"),
        ("home-page/home-page.css", "main { color: navy; }\n"),
        (
            "inline-pill/inline-pill.html",
            "<template w-inline><span class=\"pill\">{{text}}</span></template>",
        ),
        ("inline-pill/inline-pill.css", ".pill { color: teal; }\n"),
    ];
    let (_dir2, res2, _proto2, _js2) = build_fixture(
        &w_inline_files,
        CssStrategy::Link,
        DomStrategy::Light,
        false,
    );
    assert!(
        res2.protocol
            .style_closures
            .get("index.html")
            .is_some_and(|c| c.component_tags.iter().any(|t| t == "inline-pill")),
        "routed Link boundary-enclosed hostless w-inline CSS must stay in index.html closure"
    );
}

#[test]
fn hyphenated_entry_document_id_prunes_false_entry_if() {
    let files = vec![
        (
            "landing-page",
            r#"<!doctype html>
<html>
<head><title>Landing</title></head>
<body>
  <app-header title="{{title}}"></app-header>
  <if condition="showFeed">
    <content-feed></content-feed>
  </if>
</body>
</html>"#,
        ),
        ("app-header/app-header.html", "<header>{{title}}</header>"),
        ("app-header/app-header.css", "header { color: #111; }\n"),
        ("content-feed/content-feed.html", "<section>Feed</section>"),
        (
            "content-feed/content-feed.css",
            "section { color: #222; }\n",
        ),
    ];
    let dir = TempDir::new().expect("tempdir");
    let app_dir = dir.path().join("app");
    for (name, content) in &files {
        let p = app_dir.join(name);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&p, content).unwrap();
    }
    let res = build(BuildOptions {
        app_dir,
        entry: "landing-page".to_owned(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("build hyphenated entry");

    assert!(
        res.protocol.is_entry_document_fragment("landing-page"),
        "hyphenated entry document must be detected structurally"
    );
    assert!(
        !res.protocol
            .prunable_entry_if_fragments(&["landing-page"])
            .is_empty(),
        "hyphenated entry document <if> must be prunable"
    );

    let js_src = emit_js_ssr_from_protobuf(
        &res.protocol_bytes,
        &JsSsrOptions {
            plugin: JsSsrPlugin::WebUI,
            ..JsSsrOptions::default()
        },
    )
    .expect("js ssr");
    let js_path = dir.path().join("ssr.mjs");
    fs::write(&js_path, js_src).unwrap();
    let protocol = Protocol::from_protobuf(&res.protocol_bytes).expect("decode");

    let state_false = json!({ "title": "Hi", "showFeed": false });
    let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
    let mut writer = StringWriter::default();
    handler
        .render(
            &protocol,
            &state_false,
            &RenderOptions::new("landing-page", "/"),
            &mut writer,
        )
        .expect("rust render");
    let html_rust = writer.0;
    let out = Command::new("node")
        .arg("-e")
        .arg(
            "import(process.argv[1]).then(m => { process.stdout.write(m.render(JSON.parse(process.argv[2]), { entry: 'landing-page', requestPath: '/' })); })",
        )
        .arg(format!(
            "file:///{}",
            js_path.to_string_lossy().replace('\\', "/")
        ))
        .arg(serde_json::to_string(&state_false).unwrap())
        .output()
        .expect("node");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let html_js = String::from_utf8(out.stdout).unwrap();
    assert_eq!(html_rust, html_js);
    assert!(html_rust.contains("app-header"));
    assert!(!html_rust.contains("content-feed"));
}

#[test]
fn reused_named_for_preserves_component_reactive_visit_and_dual_entry_gate_css() {
    // 1. Named <for> visited first in entry scope (false) and later inside a matched
    //    inline <route> body (non-entry reactive scope) must keep the component's template intact.
    let files_scope = vec![
        (
            "index.html",
            r#"<!doctype html>
<html>
<head><title>Shared Scope</title></head>
<body>
  <for id="shared-items" each="row in entryRows">
    <if condition="row.show">
      <item-badge label="{{row.label}}"></item-badge>
    </if>
  </for>
  <route path="/" component="route-shell" exact>
    <boundary name="r-body">
      <for id="shared-items" each="row in routeRows" />
    </boundary>
  </route>
</body>
</html>"#,
        ),
        (
            "route-shell/route-shell.html",
            "<main class=\"shell\"></main>",
        ),
        (
            "item-badge/item-badge.html",
            "<span class=\"badge\">{{label}}</span>",
        ),
        ("item-badge/item-badge.css", ".badge { color: purple; }\n"),
    ];
    let (_d1, _r1, proto1, js1) =
        build_fixture(&files_scope, CssStrategy::Link, DomStrategy::Light, false);
    let state1 = json!({
        "entryRows": [{ "show": false, "label": "off" }],
        "routeRows": [{ "show": false, "label": "reactive" }]
    });
    let h1 = render_rust(&proto1, &state1, "/");
    let h1_js = render_js(&js1, &state1, "/");
    // Compare markup before `#webui-data` verbatim and parsed `#webui-data` JSON
    // for value equality so `serde_json/preserve_order` feature unification does
    // not cause key-order sensitivity on `chain` objects.
    let (h1_markup, _) = h1
        .split_once(r#"<script type="application/json" id="webui-data">"#)
        .expect("rust webui-data");
    let (h1_js_markup, _) = h1_js
        .split_once(r#"<script type="application/json" id="webui-data">"#)
        .expect("js webui-data");
    assert_eq!(h1_markup, h1_js_markup);
    let d1 = extract_webui_data(&h1);
    assert_eq!(d1, extract_webui_data(&h1_js));
    assert!(
        d1["templates"]
            .as_object()
            .unwrap()
            .contains_key("item-badge"),
        "route/component visit of reused named <for> must keep item-badge template: {h1}"
    );

    // 2. Named <for> reused under two entry gates: first gate false, second gate true
    //    must still expand the shared inner <if> in entry_style_plan (CSS + closure).
    let files_dual = vec![
        (
            "index.html",
            r#"<!doctype html>
<html>
<head><title>Dual Entry Gates</title></head>
<body>
  <if condition="gateA">
    <for id="dual-rows" each="row in rowsA">
      <if condition="row.show">
        <dual-badge></dual-badge>
      </if>
    </for>
  </if>
  <if condition="gateB">
    <for id="dual-rows" each="row in rowsB" />
  </if>
</body>
</html>"#,
        ),
        ("dual-badge/dual-badge.html", "<span class=\"db\">DB</span>"),
        ("dual-badge/dual-badge.css", ".db { color: orange; }\n"),
    ];
    let (_d2, _r2, proto2, js2) =
        build_fixture(&files_dual, CssStrategy::Link, DomStrategy::Light, false);
    let state2 = json!({
        "gateA": false,
        "rowsA": [{ "show": false }],
        "gateB": true,
        "rowsB": [{ "show": true }]
    });
    let h2 = render_rust(&proto2, &state2, "/");
    assert_eq!(h2, render_js(&js2, &state2, "/"));
    assert!(
        h2.contains("data-webui-resource=\"dual-badge\""),
        "second entry gate must still emit shared inner <if> CSS: {h2}"
    );
    let d2 = extract_webui_data(&h2);
    assert!(
        d2["componentStyles"]["closures"]["index.html"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "dual-badge"),
        "second entry gate must include dual-badge in merged entry closure: {d2}"
    );
}

#[test]
fn hostless_w_inline_before_entry_if_preserves_cascade_and_prunes_false_templates() {
    let files = vec![
        (
            "index.html",
            r#"<!doctype html>
<html>
<head><title>Hostless Order</title></head>
<body>
  <inline-pill text="Before"></inline-pill>
  <if condition="showA">
    <a-card secret="{{secretA}}"></a-card>
  </if>
  <b-card></b-card>
</body>
</html>"#,
        ),
        (
            "inline-pill/inline-pill.html",
            "<template w-inline><span class=\"pill\">{{text}}</span></template>",
        ),
        ("inline-pill/inline-pill.css", ".pill { color: #111; }\n"),
        (
            "a-card/a-card.html",
            "<div class=\"a-card\">{{secret}}</div>",
        ),
        (
            "a-card/a-card.ts",
            r#"import { WebUIElement, observable } from '@microsoft/webui-framework';
export class ACard extends WebUIElement { @observable secret = ''; }
ACard.define('a-card');"#,
        ),
        ("a-card/a-card.css", ".a-card { color: #222; }\n"),
        ("b-card/b-card.html", "<div class=\"b-card\">B</div>"),
        ("b-card/b-card.css", ".b-card { color: #333; }\n"),
    ];

    for (css, bundle) in [
        (CssStrategy::Link, false),
        (CssStrategy::Style, false),
        (CssStrategy::Link, true),
    ] {
        let (_dir, res, protocol, js_path) = build_fixture(&files, css, DomStrategy::Light, bundle);

        // True: inline-pill MUST precede a-card which precedes b-card in cascade order.
        let s_true = json!({ "showA": true, "secretA": "visible" });
        let h_true = render_rust(&protocol, &s_true, "/");
        assert_eq!(h_true, render_js(&js_path, &s_true, "/"));
        if !bundle {
            let head = h_true.split("</head>").next().unwrap_or("");
            let p_pill = head
                .find("data-webui-resource=\"inline-pill\"")
                .expect("inline-pill");
            let p_a = head.find("data-webui-resource=\"a-card\"").expect("a-card");
            let p_b = head.find("data-webui-resource=\"b-card\"").expect("b-card");
            assert!(
                p_pill < p_a && p_a < p_b,
                "hostless w-inline CSS must precede entry <if> CSS ({css:?}): {head}"
            );
        } else {
            let tags = &res.protocol.style_closures["index.html"].component_tags;
            assert_eq!(tags, &vec!["inline-pill", "a-card", "b-card"]);
        }

        // False: a-card template & projected state are STILL pruned even though CSS stays eager!
        let s_false = json!({ "showA": false, "secretA": "hidden-secret" });
        let h_false = render_rust(&protocol, &s_false, "/");
        assert_eq!(h_false, render_js(&js_path, &s_false, "/"));
        let d_false = extract_webui_data(&h_false);
        assert!(
            !d_false["templates"]
                .as_object()
                .unwrap()
                .contains_key("a-card"),
            "false entry <if> must still prune a-card template ({css:?}, bundle={bundle})"
        );
        assert!(
            !h_false.contains("hidden-secret"),
            "false entry <if> must still prune a-card projected state"
        );
    }
}

#[test]
fn streaming_boundary_cascade_order_late_route_chain_and_inline_loop_css() {
    // 1. Deferred second boundary enabling a <route> publishes chain on Checkpoint 2
    //    in both native Rust handler and AOT JS streaming.
    let route_files = vec![
        (
            "index.html",
            r#"<!doctype html>
<html>
<head><title>Late Route Chain</title></head>
<body>
  <boundary name="shell"><div class="shell">Shell</div></boundary>
  <boundary name="nav" defer>
    <fallback><div>Loading nav...</div></fallback>
    <if condition="showRoutes">
      <route path="/" component="home-page"></route>
    </if>
  </boundary>
</body>
</html>"#,
        ),
        ("home-page/home-page.html", "<main>Home</main>"),
        ("home-page/home-page.css", "main { color: navy; }\n"),
    ];
    let (_d1, _r1, proto1, js1) =
        build_fixture(&route_files, CssStrategy::Link, DomStrategy::Light, false);
    let proto1 = Arc::new(proto1);
    let handler = Arc::new(WebUIHandler::with_plugin(|| {
        Box::new(WebUIHydrationPlugin::new())
    }));
    let mut session = StreamingSession::new(
        Arc::clone(&handler),
        Arc::clone(&proto1),
        SessionOptions::new("index.html", "/"),
    )
    .expect("session");
    let st0 = session.start(&json!({})).expect("start");
    let b_shell = st0.boundary.expect("shell").instance_id;
    let st1 = session
        .resume(b_shell, &json!({}), BoundaryMode::Final)
        .expect("resume shell");
    let cp1_html = String::from_utf8(st1.bytes).unwrap();
    assert!(
        !cp1_html.contains("\"component\":\"home-page\""),
        "Checkpoint 1 must not publish unresolved route: {cp1_html}"
    );
    let st2 = session.advance().expect("discover nav");
    let b_nav = st2.boundary.expect("nav").instance_id;
    let _ = session.advance().expect("defer nav");
    let st3 = session
        .resume(b_nav, &json!({ "showRoutes": true }), BoundaryMode::Final)
        .expect("resume nav");
    let cp2_html = String::from_utf8(st3.bytes).unwrap();
    assert!(
        cp2_html.contains("\"component\":\"home-page\""),
        "Checkpoint 2 must publish late route chain: {cp2_html}"
    );

    // Verify AOT JS streaming publishes the exact same late route chain in Checkpoint 2.
    let js_stream_runner = format!(
        r#"import * as m from {};
const dec = (b) => Buffer.from(b).toString('utf8');
const s = m.streamResponse({{ entry: 'index.html', requestPath: '/' }});
const r0 = s.start({{}});
const r1 = s.resume(r0.boundary.instanceId, {{}}, 'final');
const r2 = s.advance();
s.advance();
const r3 = s.resume(r2.boundary.instanceId, {{ showRoutes: true }}, 'final');
console.log(JSON.stringify({{ cp1: dec(r1.bytes), cp2: dec(r3.bytes) }}));"#,
        serde_json::to_string(&format!(
            "file:///{}",
            js1.to_string_lossy().replace('\\', "/")
        ))
        .unwrap()
    );
    let js_out = Command::new("node")
        .args(["--input-type=module", "-e", &js_stream_runner])
        .output()
        .expect("node streaming");
    assert!(
        js_out.status.success(),
        "{}",
        String::from_utf8_lossy(&js_out.stderr)
    );
    let js_res: Value = serde_json::from_slice(&js_out.stdout).expect("json");
    assert!(
        !js_res["cp1"]
            .as_str()
            .unwrap()
            .contains("\"component\":\"home-page\""),
        "JS Checkpoint 1 must not publish unresolved route"
    );
    assert!(
        js_res["cp2"]
            .as_str()
            .unwrap()
            .contains("\"component\":\"home-page\""),
        "JS Checkpoint 2 must publish late route chain: {}",
        js_res["cp2"]
    );

    // 2. Single-use <for> -> <if> -> styled hostless w-inline inside a streaming boundary
    //    must emit its branch CSS in AOT JS Style builds (inlined non-boundary arm).
    let inline_loop_files = vec![
        (
            "index.html",
            r#"<!doctype html>
<html>
<head><title>Inline Loop Streaming</title></head>
<body>
  <boundary name="list" defer>
    <fallback><div>Loading</div></fallback>
    <for each="row in rows">
      <if condition="row.show">
        <inline-pill text="{{row.text}}"></inline-pill>
      </if>
    </for>
  </boundary>
</body>
</html>"#,
        ),
        (
            "inline-pill/inline-pill.html",
            "<template w-inline><span class=\"pill\">{{text}}</span></template>",
        ),
        ("inline-pill/inline-pill.css", ".pill { color: #0a7; }\n"),
    ];
    let (_d2, _r2, _proto2, js2) = build_fixture(
        &inline_loop_files,
        CssStrategy::Style,
        DomStrategy::Light,
        false,
    );
    let js_loop_runner = format!(
        r#"import * as m from {};
const dec = (b) => Buffer.from(b).toString('utf8');
const s = m.streamResponse({{ entry: 'index.html', requestPath: '/' }});
const r0 = s.start({{}});
s.advance();
const r1 = s.resume(r0.boundary.instanceId, {{ rows: [{{ show: true, text: 'Hi' }}] }}, 'final');
console.log(JSON.stringify(dec(r1.bytes)));"#,
        serde_json::to_string(&format!(
            "file:///{}",
            js2.to_string_lossy().replace('\\', "/")
        ))
        .unwrap()
    );
    let js_loop_out = Command::new("node")
        .args(["--input-type=module", "-e", &js_loop_runner])
        .output()
        .expect("node loop streaming");
    assert!(
        js_loop_out.status.success(),
        "{}",
        String::from_utf8_lossy(&js_loop_out.stderr)
    );
    let loop_html: String = serde_json::from_slice(&js_loop_out.stdout).expect("json");
    assert!(
        loop_html.contains("data-webui-resource=\"inline-pill\""),
        "AOT JS inline streaming <for>-><if> must emit w-inline branch CSS: {loop_html}"
    );

    // 3. Routed Link streaming boundary with hostless w-inline + sibling component:
    //    keeps w-inline CSS in index.html closure while STILL pruning sibling component template!
    let mixed_files = vec![
        (
            "index.html",
            r#"<!doctype html>
<html>
<head><title>Routed Mixed Boundary</title></head>
<body>
  <route path="/" component="home-page"></route>
  <boundary name="late" defer>
    <fallback><div>Loading</div></fallback>
    <if condition="showLate">
      <inline-pill text="Late"></inline-pill>
      <late-widget secret="{{lateSecret}}"></late-widget>
    </if>
  </boundary>
</body>
</html>"#,
        ),
        ("home-page/home-page.html", "<main>Home</main>"),
        ("home-page/home-page.css", "main { color: navy; }\n"),
        (
            "inline-pill/inline-pill.html",
            "<template w-inline><span class=\"pill\">{{text}}</span></template>",
        ),
        ("inline-pill/inline-pill.css", ".pill { color: teal; }\n"),
        (
            "late-widget/late-widget.html",
            "<section class=\"lw\">{{secret}}</section>",
        ),
        (
            "late-widget/late-widget.ts",
            r#"import { WebUIElement, observable } from '@microsoft/webui-framework';
export class LateWidget extends WebUIElement { @observable secret = ''; }
LateWidget.define('late-widget');"#,
        ),
        ("late-widget/late-widget.css", ".lw { color: #555; }\n"),
    ];
    let (_d3, res3, proto3, js3) =
        build_fixture(&mixed_files, CssStrategy::Link, DomStrategy::Light, false);
    assert!(
        res3.protocol.style_closures["index.html"]
            .component_tags
            .iter()
            .any(|t| t == "inline-pill"),
        "routed Link hostless w-inline CSS must stay in index.html closure"
    );
    assert!(
        res3.protocol.style_closures["index.html"]
            .component_tags
            .iter()
            .any(|t| t == "late-widget"),
        "routed Link streaming boundary Light-DOM CSS must stay in index.html closure for RouteLinks lifetime"
    );
    let s3_false = json!({ "showLate": false, "lateSecret": "secret-val" });
    let h3_false = render_rust(&proto3, &s3_false, "/");
    assert_eq!(h3_false, render_js(&js3, &s3_false, "/"));
    let d3_false = extract_webui_data(&h3_false);
    assert!(
        !d3_false["templates"]
            .as_object()
            .unwrap()
            .contains_key("late-widget"),
        "conservative CSS retention must NOT disable template pruning for false branch"
    );
    assert!(
        !h3_false.contains("secret-val"),
        "conservative CSS retention must NOT disable state pruning for false branch"
    );

    // 4. Route-only entry <if> (empty entry_style_plan) must still resolve entry conditions
    //    before head-time route discovery so showRoutes=false omits route CSS and chain.
    let route_only_files = vec![
        (
            "index.html",
            r#"<!doctype html>
<html>
<head><title>Route Only Gate</title></head>
<body>
  <if condition="showRoutes">
    <route path="/" component="home-page"></route>
  </if>
</body>
</html>"#,
        ),
        ("home-page/home-page.html", "<main>Home</main>"),
        ("home-page/home-page.css", "main { color: navy; }\n"),
    ];
    let (_d4, _r4, proto4, js4) = build_fixture(
        &route_only_files,
        CssStrategy::Link,
        DomStrategy::Light,
        false,
    );
    let h4_false = render_rust(&proto4, &json!({ "showRoutes": false }), "/");
    let h4_false_js = render_js(&js4, &json!({ "showRoutes": false }), "/");
    assert_eq!(h4_false, h4_false_js);
    assert!(
        !h4_false.contains("home-page"),
        "false route-only entry <if> must omit home-page CSS and chain: {h4_false}"
    );
    let h4_true = render_rust(&proto4, &json!({ "showRoutes": true }), "/");
    assert!(h4_true.contains("home-page.css"));
    assert!(h4_true.contains("\"component\":\"home-page\""));

    // 5. Repeated component after hostless w-inline does NOT clear hostless cascade ambiguity,
    //    and <if outer><boundary><if inner><a-card/></if></boundary></if><b-card/> preserves head order.
    let repeated_files = vec![
        (
            "index.html",
            r#"<!doctype html>
<html>
<head><title>Repeated Anchor</title></head>
<body>
  <same-box></same-box>
  <inline-pill text="Mid"></inline-pill>
  <same-box></same-box>
  <if condition="showA">
    <a-card></a-card>
  </if>
  <tail-box></tail-box>
</body>
</html>"#,
        ),
        ("same-box/same-box.html", "<div class=\"sb\">S</div>"),
        ("same-box/same-box.css", ".sb { color: #111; }\n"),
        (
            "inline-pill/inline-pill.html",
            "<template w-inline><span class=\"pill\">{{text}}</span></template>",
        ),
        ("inline-pill/inline-pill.css", ".pill { color: #222; }\n"),
        ("a-card/a-card.html", "<div class=\"ac\">A</div>"),
        ("a-card/a-card.css", ".ac { color: #333; }\n"),
        ("tail-box/tail-box.html", "<div class=\"tb\">T</div>"),
        ("tail-box/tail-box.css", ".tb { color: #444; }\n"),
    ];
    let (_d5, _r5, proto5, js5) = build_fixture(
        &repeated_files,
        CssStrategy::Link,
        DomStrategy::Light,
        false,
    );
    let h5 = render_rust(&proto5, &json!({ "showA": true }), "/");
    assert_eq!(h5, render_js(&js5, &json!({ "showA": true }), "/"));
    let head5 = h5.split("</head>").next().unwrap_or("");
    let p_sb = head5.find("data-webui-resource=\"same-box\"").unwrap();
    let p_ip = head5.find("data-webui-resource=\"inline-pill\"").unwrap();
    let p_ac = head5.find("data-webui-resource=\"a-card\"").unwrap();
    let p_tb = head5.find("data-webui-resource=\"tail-box\"").unwrap();
    assert!(
        p_sb < p_ip && p_ip < p_ac && p_ac < p_tb,
        "repeated same-box must not reverse inline-pill vs a-card cascade: {head5}"
    );

    let nested_b_files = vec![
        (
            "index.html",
            r#"<!doctype html>
<html>
<head><title>Nested Boundary</title></head>
<body>
  <if condition="outer">
    <boundary name="b">
      <if condition="inner"><a-card></a-card></if>
    </boundary>
  </if>
  <boundary name="b2"><b-card></b-card></boundary>
</body>
</html>"#,
        ),
        ("a-card/a-card.html", "<div class=\"ac\">A</div>"),
        ("a-card/a-card.css", ".ac { color: #111; }\n"),
        ("b-card/b-card.html", "<div class=\"bc\">B</div>"),
        ("b-card/b-card.css", ".bc { color: #222; }\n"),
    ];
    let (_d6, _res6, proto6, _js6) = build_fixture(
        &nested_b_files,
        CssStrategy::Link,
        DomStrategy::Light,
        false,
    );
    let proto6 = Arc::new(proto6);
    // When outer=true (evaluated in <head>), inner's CSS is absorbed into outer so
    // <head> emits a-card BEFORE b-card even though inner sits inside <boundary>!
    let mut sess6 = StreamingSession::new(
        Arc::clone(&handler),
        Arc::clone(&proto6),
        SessionOptions::new("index.html", "/"),
    )
    .expect("session6");
    let step6 = sess6.start(&json!({ "outer": true })).expect("start6");
    let head6 = String::from_utf8(step6.bytes).unwrap();
    let p_a6 = head6
        .find("data-webui-resource=\"a-card\"")
        .expect("a-card in head when outer=true");
    let p_b6 = head6
        .find("data-webui-resource=\"b-card\"")
        .expect("b-card in head");
    assert!(
        p_a6 < p_b6,
        "boundary nested inside outer entry <if> before <b-card> must preserve head cascade order: {head6}"
    );
    // And when outer=false, a-card CSS is still completely pruned from <head>!
    let mut sess6_off = StreamingSession::new(
        Arc::clone(&handler),
        Arc::clone(&proto6),
        SessionOptions::new("index.html", "/"),
    )
    .expect("session6_off");
    let step6_off = sess6_off
        .start(&json!({ "outer": false }))
        .expect("start6_off");
    let head6_off = String::from_utf8(step6_off.bytes).unwrap();
    assert!(
        !head6_off.contains("a-card"),
        "false outer entry <if> must still prune nested boundary a-card CSS: {head6_off}"
    );

    // 6. Nested empty-closure outer <if> inside a streaming <boundary> must record outer
    //    in checkpoint_entry_if_styles so Checkpoint 1's merged entry closure includes inner CSS.
    let nested_empty_outer = vec![
        (
            "index.html",
            r#"<!doctype html>
<html>
<head><title>Nested Empty Outer</title></head>
<body>
  <boundary name="b">
    <if condition="a">
      <if condition="b"><a-card></a-card></if>
    </if>
  </boundary>
</body>
</html>"#,
        ),
        ("a-card/a-card.html", "<div class=\"ac\">A</div>"),
        ("a-card/a-card.css", ".ac { color: #111; }\n"),
    ];
    let (_d7, _r7, proto7, _js7) = build_fixture(
        &nested_empty_outer,
        CssStrategy::Link,
        DomStrategy::Light,
        false,
    );
    let proto7 = Arc::new(proto7);
    let mut sess7 = StreamingSession::new(
        Arc::clone(&handler),
        Arc::clone(&proto7),
        SessionOptions::new("index.html", "/"),
    )
    .expect("session7");
    let st7_0 = sess7.start(&json!({})).expect("start7");
    let b7 = st7_0.boundary.expect("b").instance_id;
    let st7_1 = sess7
        .resume(b7, &json!({ "a": true, "b": true }), BoundaryMode::Final)
        .expect("resume7");
    let cp7 = String::from_utf8(st7_1.bytes).unwrap();
    assert!(
        cp7.contains("\"index.html\":[\"a-card\"]"),
        "Checkpoint 1 must merge nested inner CSS through empty-closure outer <if>: {cp7}"
    );

    // 7. Hostless w-inline before nested <if outer><if inner><a-card/></if><b-card/></if>
    //    must keep inline-pill before a-card before b-card.
    let nested_hostless = vec![
        (
            "index.html",
            r#"<!doctype html>
<html>
<head><title>Nested Hostless</title></head>
<body>
  <inline-pill text="First"></inline-pill>
  <if condition="outer">
    <if condition="inner"><a-card></a-card></if>
    <b-card></b-card>
  </if>
</body>
</html>"#,
        ),
        (
            "inline-pill/inline-pill.html",
            "<template w-inline><span class=\"pill\">{{text}}</span></template>",
        ),
        ("inline-pill/inline-pill.css", ".pill { color: #111; }\n"),
        ("a-card/a-card.html", "<div class=\"ac\">A</div>"),
        ("a-card/a-card.css", ".ac { color: #222; }\n"),
        ("b-card/b-card.html", "<div class=\"bc\">B</div>"),
        ("b-card/b-card.css", ".bc { color: #333; }\n"),
    ];
    let (_d8, _r8, proto8, js8) = build_fixture(
        &nested_hostless,
        CssStrategy::Link,
        DomStrategy::Light,
        false,
    );
    let h8 = render_rust(&proto8, &json!({ "outer": true, "inner": true }), "/");
    assert_eq!(
        h8,
        render_js(&js8, &json!({ "outer": true, "inner": true }), "/")
    );
    let head8 = h8.split("</head>").next().unwrap_or("");
    let p_ip8 = head8.find("data-webui-resource=\"inline-pill\"").unwrap();
    let p_ac8 = head8.find("data-webui-resource=\"a-card\"").unwrap();
    let p_bc8 = head8.find("data-webui-resource=\"b-card\"").unwrap();
    assert!(
        p_ip8 < p_ac8 && p_ac8 < p_bc8,
        "hostless ordering must carry through retained outer <if> into inner <if>: {head8}"
    );

    // 8. Two active entry gates each containing a matching route must publish the exact
    //    same forward document-order chain `[route-a, route-b]` in SSR and render_partial
    //    across both native Rust handler and AOT JS.
    let dual_route_files = vec![
        (
            "index.html",
            r#"<!doctype html>
<html>
<head><title>Dual Gated Routes</title></head>
<body>
  <if condition="showA">
    <route path="/" component="route-a"></route>
  </if>
  <if condition="showB">
    <route path="/" component="route-b"></route>
  </if>
</body>
</html>"#,
        ),
        ("route-a/route-a.html", "<section>A</section>"),
        ("route-a/route-a.css", "section { color: red; }\n"),
        ("route-b/route-b.html", "<aside>B</aside>"),
        ("route-b/route-b.css", "aside { color: blue; }\n"),
    ];
    let (_d9, _r9, proto9, js9) = build_fixture(
        &dual_route_files,
        CssStrategy::Link,
        DomStrategy::Light,
        false,
    );
    let s9 = json!({ "showA": true, "showB": true });
    let h9 = render_rust(&proto9, &s9, "/");
    let h9_js = render_js(&js9, &s9, "/");
    let d9 = extract_webui_data(&h9);
    assert_eq!(d9, extract_webui_data(&h9_js));
    let ssr_chain: Vec<&str> = d9["chain"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["component"].as_str().unwrap())
        .collect();
    assert_eq!(ssr_chain, vec!["route-a", "route-b"]);
    let p9_rust: Value = serde_json::from_str(
        &proto9
            .render_partial(s9.clone(), "index.html", "/", "")
            .unwrap(),
    )
    .unwrap();
    let p9_js: Value = serde_json::from_str(&render_partial_js(&js9, &s9, "/", "")).unwrap();
    assert_eq!(p9_rust, p9_js);
    let partial_chain: Vec<&str> = p9_rust["chain"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["component"].as_str().unwrap())
        .collect();
    assert_eq!(
        partial_chain, ssr_chain,
        "partial chain order must match SSR document order"
    );

    // 9. Post-boundary entry <if> predicted true at start() but flipped false on resume()
    //    must NOT be advertised in Checkpoint 1's route chain (both native Rust and AOT JS).
    let flip_files = vec![
        (
            "index.html",
            r#"<!doctype html>
<html>
<head><title>Flip Post-Boundary Route</title></head>
<body>
  <boundary name="b1"><div class="b1">B1</div></boundary>
  <if condition="showRoutes">
    <boundary name="b2">
      <route path="/" component="home-page"></route>
    </boundary>
  </if>
</body>
</html>"#,
        ),
        ("home-page/home-page.html", "<main>Home</main>"),
        ("home-page/home-page.css", "main { color: navy; }\n"),
    ];
    let (_d10, _r10, proto10, js10) =
        build_fixture(&flip_files, CssStrategy::Link, DomStrategy::Light, false);
    let proto10 = Arc::new(proto10);
    let mut sess10 = StreamingSession::new(
        Arc::clone(&handler),
        Arc::clone(&proto10),
        SessionOptions::new("index.html", "/"),
    )
    .expect("session10");
    let st10_0 = sess10
        .start(&json!({ "showRoutes": true }))
        .expect("start10");
    let b10 = st10_0.boundary.expect("b1").instance_id;
    let st10_1 = sess10
        .resume(b10, &json!({ "showRoutes": false }), BoundaryMode::Final)
        .expect("resume10");
    let st10_2 = sess10.advance().expect("finish10");
    assert!(st10_2.done);
    let cp10_html = format!(
        "{}{}",
        String::from_utf8(st10_1.bytes).unwrap(),
        String::from_utf8(st10_2.bytes).unwrap()
    );
    assert!(
        !cp10_html.contains("\"component\":\"home-page\""),
        "flipped post-boundary entry <if> must not publish unrendered route in Rust checkpoint: {cp10_html}"
    );

    let js_flip_runner = format!(
        r#"import * as m from {};
const dec = (b) => Buffer.from(b).toString('utf8');
const s = m.streamResponse({{ entry: 'index.html', requestPath: '/' }});
const r0 = s.start({{ showRoutes: true }});
const r1 = s.resume(r0.boundary.instanceId, {{ showRoutes: false }}, 'final');
const r2 = s.advance();
console.log(JSON.stringify({{ cp: dec(r1.bytes) + dec(r2.bytes), done: r2.done }}));"#,
        serde_json::to_string(&format!(
            "file:///{}",
            js10.to_string_lossy().replace('\\', "/")
        ))
        .unwrap()
    );
    let js_flip_out = Command::new("node")
        .args(["--input-type=module", "-e", &js_flip_runner])
        .output()
        .expect("node flip");
    assert!(
        js_flip_out.status.success(),
        "{}",
        String::from_utf8_lossy(&js_flip_out.stderr)
    );
    let js_flip: Value = serde_json::from_slice(&js_flip_out.stdout).expect("json");
    assert_eq!(js_flip["done"], true);
    assert!(
        !js_flip["cp"]
            .as_str()
            .unwrap()
            .contains("\"component\":\"home-page\""),
        "flipped post-boundary entry <if> must not publish unrendered route in JS checkpoint: {}",
        js_flip["cp"]
    );

    // 10. Post-boundary <for> with `items: null` at start() and a valid array on resume()
    //     must NOT throw during head-time streaming selection (both Rust and AOT JS), and
    //     sibling entry <if>s inside a streaming boundary <for> retain source-order CSS.
    let post_b_for_files = vec![
        (
            "index.html",
            r#"<!doctype html>
<html>
<head><title>Post Boundary For</title></head>
<body>
  <boundary name="b1"><div class="b1">B1</div></boundary>
  <for each="row in items">
    <if condition="row.isA"><a-card></a-card></if>
    <if condition="row.isB"><b-card></b-card></if>
  </for>
</body>
</html>"#,
        ),
        ("a-card/a-card.html", "<div class=\"ac\">A</div>"),
        ("a-card/a-card.css", ".ac { color: #111; }\n"),
        ("b-card/b-card.html", "<div class=\"bc\">B</div>"),
        ("b-card/b-card.css", ".bc { color: #222; }\n"),
    ];
    let (_d11, res11, proto11, js11) = build_fixture(
        &post_b_for_files,
        CssStrategy::Link,
        DomStrategy::Light,
        false,
    );
    assert_eq!(
        res11.protocol.style_closures["index.html"].component_tags,
        vec!["a-card", "b-card"],
        "sibling entry <if>s in post-boundary <for> must retain source-order head CSS"
    );
    let proto11 = Arc::new(proto11);
    let mut sess11 = StreamingSession::new(
        Arc::clone(&handler),
        Arc::clone(&proto11),
        SessionOptions::new("index.html", "/"),
    )
    .expect("session11");
    let st11_0 = sess11
        .start(&json!({ "items": null }))
        .expect("start11 with null items");
    let b11 = st11_0.boundary.expect("b1").instance_id;
    let _ = sess11
        .resume(b11, &json!({ "items": [] }), BoundaryMode::Final)
        .expect("resume11");
    let st11_2 = sess11.advance().expect("finish11");
    assert!(st11_2.done);

    let js_null_runner = format!(
        r#"import * as m from {};
const s = m.streamResponse({{ entry: 'index.html', requestPath: '/' }});
const r0 = s.start({{ items: null }});
s.resume(r0.boundary.instanceId, {{ items: [] }}, 'final');
const r2 = s.advance();
console.log(JSON.stringify({{ done: r2.done }}));"#,
        serde_json::to_string(&format!(
            "file:///{}",
            js11.to_string_lossy().replace('\\', "/")
        ))
        .unwrap()
    );
    let js_null_out = Command::new("node")
        .args(["--input-type=module", "-e", &js_null_runner])
        .output()
        .expect("node null items");
    assert!(
        js_null_out.status.success(),
        "{}",
        String::from_utf8_lossy(&js_null_out.stderr)
    );

    // 11. Conditional-owned boundary (with no nested entry <if>) before a post-boundary <for>
    //     with `items: null` at start() must also stop head-time speculation (Rust + AOT JS).
    let cond_b_files = vec![
        (
            "index.html",
            r#"<!doctype html>
<html>
<head><title>Cond Boundary Before For</title></head>
<body>
  <if condition="showWrap">
    <boundary name="wb"><div class="wb">WB</div></boundary>
  </if>
  <for each="row in items">
    <if condition="row.show"><a-card></a-card></if>
  </for>
</body>
</html>"#,
        ),
        ("a-card/a-card.html", "<div class=\"ac\">A</div>"),
        ("a-card/a-card.css", ".ac { color: #111; }\n"),
    ];
    let (_d12, _r12, proto12, js12) =
        build_fixture(&cond_b_files, CssStrategy::Link, DomStrategy::Light, false);
    let proto12 = Arc::new(proto12);
    let mut sess12 = StreamingSession::new(
        Arc::clone(&handler),
        Arc::clone(&proto12),
        SessionOptions::new("index.html", "/"),
    )
    .expect("session12");
    let st12_0 = sess12
        .start(&json!({ "showWrap": true, "items": null }))
        .expect("start12 with cond boundary and null items");
    let b12 = st12_0.boundary.expect("wb").instance_id;
    let _ = sess12
        .resume(
            b12,
            &json!({ "showWrap": true, "items": [] }),
            BoundaryMode::Final,
        )
        .expect("resume12");
    assert!(sess12.advance().expect("finish12").done);

    let js12_runner = format!(
        r#"import * as m from {};
const s = m.streamResponse({{ entry: 'index.html', requestPath: '/' }});
const r0 = s.start({{ showWrap: true, items: null }});
s.resume(r0.boundary.instanceId, {{ showWrap: true, items: [] }}, 'final');
const r2 = s.advance();
console.log(JSON.stringify({{ done: r2.done }}));"#,
        serde_json::to_string(&format!(
            "file:///{}",
            js12.to_string_lossy().replace('\\', "/")
        ))
        .unwrap()
    );
    let js12_out = Command::new("node")
        .args(["--input-type=module", "-e", &js12_runner])
        .output()
        .expect("node cond boundary");
    assert!(
        js12_out.status.success(),
        "{}",
        String::from_utf8_lossy(&js12_out.stderr)
    );

    // 12. Component-owned boundary before `<if condition="show"><a-card/></if><b-card/>`
    //     must retain eager head cascade order `[a-card, b-card]` since streaming stops at
    //     the component-owned suspension point.
    let comp_b_files = vec![
        (
            "index.html",
            r#"<!doctype html>
<html>
<head><title>Component Boundary Cascade</title></head>
<body>
  <shell-card></shell-card>
  <if condition="show"><a-card></a-card></if>
  <b-card></b-card>
</body>
</html>"#,
        ),
        (
            "shell-card/shell-card.html",
            "<section><boundary name=\"inner\"><span>Shell</span></boundary></section>",
        ),
        ("a-card/a-card.html", "<div class=\"ac\">A</div>"),
        ("a-card/a-card.css", ".ac { color: #111; }\n"),
        ("b-card/b-card.html", "<div class=\"bc\">B</div>"),
        ("b-card/b-card.css", ".bc { color: #222; }\n"),
    ];
    let (_d13, res13, _proto13, _js13) =
        build_fixture(&comp_b_files, CssStrategy::Link, DomStrategy::Light, false);
    assert_eq!(
        res13.protocol.style_closures["index.html"].component_tags,
        vec!["a-card", "b-card"],
        "entry <if> after boundary-bearing component before <b-card> must keep head cascade order"
    );

    // 13. Boundary-bearing <route> before a post-route <for> with `items: null` at start()
    //     must stop head-time speculation (both Rust handler and AOT JS).
    let route_b_files = vec![
        (
            "index.html",
            r#"<!doctype html>
<html>
<head><title>Route Boundary Before For</title></head>
<body>
  <route path="/" component="r-page" exact></route>
  <for each="row in items">
    <if condition="row.show"><a-card></a-card></if>
  </for>
</body>
</html>"#,
        ),
        (
            "r-page/r-page.html",
            "<main><boundary name=\"rb\"><span>RB</span></boundary></main>",
        ),
        ("a-card/a-card.html", "<div class=\"ac\">A</div>"),
        ("a-card/a-card.css", ".ac { color: #111; }\n"),
    ];
    let (_d14, _r14, proto14, js14) =
        build_fixture(&route_b_files, CssStrategy::Link, DomStrategy::Light, false);
    let proto14 = Arc::new(proto14);
    let mut sess14 = StreamingSession::new(
        Arc::clone(&handler),
        Arc::clone(&proto14),
        SessionOptions::new("index.html", "/"),
    )
    .expect("session14");
    let st14_0 = sess14
        .start(&json!({ "items": null }))
        .expect("start14 with route boundary and null items");
    let b14 = st14_0.boundary.expect("rb").instance_id;
    let _ = sess14
        .resume(b14, &json!({ "items": [] }), BoundaryMode::Final)
        .expect("resume14");
    assert!(sess14.advance().expect("finish14").done);

    let js14_runner = format!(
        r#"import * as m from {};
const s = m.streamResponse({{ entry: 'index.html', requestPath: '/' }});
const r0 = s.start({{ items: null }});
s.resume(r0.boundary.instanceId, {{ items: [] }}, 'final');
const r2 = s.advance();
console.log(JSON.stringify({{ done: r2.done }}));"#,
        serde_json::to_string(&format!(
            "file:///{}",
            js14.to_string_lossy().replace('\\', "/")
        ))
        .unwrap()
    );
    let js14_out = Command::new("node")
        .args(["--input-type=module", "-e", &js14_runner])
        .output()
        .expect("node route boundary");
    assert!(
        js14_out.status.success(),
        "{}",
        String::from_utf8_lossy(&js14_out.stderr)
    );

    // 14. Style-strategy Light-DOM cascade: `<boundary> -> styled <if> -> matched <route>`
    //     must emit the `<if>` component's `<style>` BEFORE the matched route's `<style>`
    //     in `<head>` (matching source order & pre-pruning baseline) for both Rust and AOT JS.
    let style_route_files = vec![
        (
            "index.html",
            r#"<!doctype html>
<html>
<head><title>Boundary If Before Route Style</title></head>
<body>
  <boundary name="b1"><div class="b1">B1</div></boundary>
  <if condition="showIf"><boundary name="b2"><if-card></if-card></boundary></if>
  <boundary name="b3"><route path="/" component="route-card" exact></route></boundary>
</body>
</html>"#,
        ),
        ("if-card/if-card.html", "<div class=\"shared\">IF</div>"),
        (
            "if-card/if-card.css",
            ".shared { color: rgb(11, 22, 33); }\n",
        ),
        (
            "route-card/route-card.html",
            "<div class=\"shared\">ROUTE</div>",
        ),
        (
            "route-card/route-card.css",
            ".shared { color: rgb(44, 55, 66); }\n",
        ),
    ];
    let (_d15, res15, proto15, js15) = build_fixture(
        &style_route_files,
        CssStrategy::Style,
        DomStrategy::Light,
        false,
    );
    assert_eq!(
        res15.protocol.style_closures["index.html"].component_tags,
        vec!["if-card"],
        "post-boundary <if> preceding a document-target styled <route> must stay eager in index.html closure"
    );
    let proto15 = Arc::new(proto15);
    let mut sess15 = StreamingSession::new(
        Arc::clone(&handler),
        Arc::clone(&proto15),
        SessionOptions::new("index.html", "/"),
    )
    .expect("session15");
    let st15_0 = sess15.start(&json!({ "showIf": true })).expect("start15");
    let mut bytes15 = st15_0.bytes;
    let mut pending = st15_0.boundary;
    while let Some(b) = pending {
        let step = sess15
            .resume(
                b.instance_id,
                &json!({ "showIf": true }),
                BoundaryMode::Final,
            )
            .expect("resume15");
        bytes15.extend_from_slice(&step.bytes);
        if step.done {
            pending = None;
        } else if step.boundary.is_some() {
            pending = step.boundary;
        } else {
            let adv = sess15.advance().expect("advance15");
            bytes15.extend_from_slice(&adv.bytes);
            pending = adv.boundary;
        }
    }
    let html15 = String::from_utf8(bytes15).expect("utf8 html15");
    let if_pos = html15
        .find("rgb(11, 22, 33)")
        .expect("if-card style present in Rust stream");
    let route_pos = html15
        .find("rgb(44, 55, 66)")
        .expect("route-card style present in Rust stream");
    assert!(
        if_pos < route_pos,
        "Rust Style stream must emit post-boundary <if> CSS before later matched <route> CSS: {html15}"
    );

    let js15_runner = format!(
        r#"import * as m from {};
const dec = (b) => new TextDecoder().decode(b);
const s = m.streamResponse({{ entry: 'index.html', requestPath: '/' }});
let r = s.start({{ showIf: true }});
let html = dec(r.bytes);
while (!r.done) {{
  r = r.boundary ? s.resume(r.boundary.instanceId, {{ showIf: true }}, 'final') : s.advance();
  html += dec(r.bytes);
}}
console.log(JSON.stringify({{ html, done: r.done }}));"#,
        serde_json::to_string(&format!(
            "file:///{}",
            js15.to_string_lossy().replace('\\', "/")
        ))
        .unwrap()
    );
    let js15_out = Command::new("node")
        .args(["--input-type=module", "-e", &js15_runner])
        .output()
        .expect("node style route cascade");
    assert!(
        js15_out.status.success(),
        "{}",
        String::from_utf8_lossy(&js15_out.stderr)
    );
    let js15_val: Value = serde_json::from_slice(&js15_out.stdout).expect("json15");
    let js15_html = js15_val["html"].as_str().expect("html15");
    let js_if_pos = js15_html
        .find("rgb(11, 22, 33)")
        .expect("if-card style present in AOT JS stream");
    let js_route_pos = js15_html
        .find("rgb(44, 55, 66)")
        .expect("route-card style present in AOT JS stream");
    assert!(
        js_if_pos < js_route_pos,
        "AOT JS Style stream must emit post-boundary <if> CSS before later matched <route> CSS: {js15_html}"
    );

    // 15. Trigger A: `<route path="/" component="r-page" exact>` where `r-page` has Light CSS
    //     and owns `<boundary name="rb">`, followed by `<if condition="show"><footer-card/></if>`.
    //     `emit_active_route_styles` runs after the entry style plan in `<head>`, so `footer-card`
    //     must stay eager in `index.html` and precede `r-page` CSS in both Rust and AOT JS.
    let trig_a_files = vec![
        (
            "index.html",
            r#"<!doctype html>
<html>
<head><title>Route Before If Style</title></head>
<body>
  <route path="/" component="r-page" exact></route>
  <if condition="show"><boundary name="b2"><footer-card></footer-card></boundary></if>
</body>
</html>"#,
        ),
        (
            "r-page/r-page.html",
            "<main class=\"shared\"><boundary name=\"rb\"><span>Page</span></boundary></main>",
        ),
        ("r-page/r-page.css", ".shared { color: rgb(71, 72, 73); }\n"),
        (
            "footer-card/footer-card.html",
            "<footer class=\"shared\">Footer</footer>",
        ),
        (
            "footer-card/footer-card.css",
            ".shared { color: rgb(81, 82, 83); }\n",
        ),
    ];
    let (_d16, res16, proto16, js16) =
        build_fixture(&trig_a_files, CssStrategy::Style, DomStrategy::Light, false);
    assert_eq!(
        res16.protocol.style_closures["index.html"].component_tags,
        vec!["footer-card"],
        "Trigger A: post-route entry <if> must stay eager in index.html ahead of trailing route CSS"
    );
    let proto16 = Arc::new(proto16);
    let mut sess16 = StreamingSession::new(
        Arc::clone(&handler),
        Arc::clone(&proto16),
        SessionOptions::new("index.html", "/"),
    )
    .expect("session16");
    let st16_0 = sess16.start(&json!({ "show": true })).expect("start16");
    let mut bytes16 = st16_0.bytes;
    let mut pending16 = st16_0.boundary;
    while let Some(b) = pending16 {
        let step = sess16
            .resume(b.instance_id, &json!({ "show": true }), BoundaryMode::Final)
            .expect("resume16");
        bytes16.extend_from_slice(&step.bytes);
        if step.done {
            pending16 = None;
        } else if step.boundary.is_some() {
            pending16 = step.boundary;
        } else {
            let adv = sess16.advance().expect("advance16");
            bytes16.extend_from_slice(&adv.bytes);
            pending16 = adv.boundary;
        }
    }
    let html16 = String::from_utf8(bytes16).expect("utf8 html16");
    let a_footer_pos = html16
        .find("rgb(81, 82, 83)")
        .expect("footer-card CSS in Rust stream");
    let a_route_pos = html16
        .find("rgb(71, 72, 73)")
        .expect("r-page CSS in Rust stream");
    assert!(
        a_footer_pos < a_route_pos,
        "Trigger A Rust: footer-card CSS must precede r-page CSS: {html16}"
    );
    let js16_runner = format!(
        r#"import * as m from {};
const dec = (b) => new TextDecoder().decode(b);
const s = m.streamResponse({{ entry: 'index.html', requestPath: '/' }});
let r = s.start({{ show: true }});
let html = dec(r.bytes);
while (!r.done) {{
  r = r.boundary ? s.resume(r.boundary.instanceId, {{ show: true }}, 'final') : s.advance();
  html += dec(r.bytes);
}}
console.log(JSON.stringify({{ html, done: r.done }}));"#,
        serde_json::to_string(&format!(
            "file:///{}",
            js16.to_string_lossy().replace('\\', "/")
        ))
        .unwrap()
    );
    let js16_out = Command::new("node")
        .args(["--input-type=module", "-e", &js16_runner])
        .output()
        .expect("node trig A");
    assert!(
        js16_out.status.success(),
        "{}",
        String::from_utf8_lossy(&js16_out.stderr)
    );
    let js16_val: Value = serde_json::from_slice(&js16_out.stdout).expect("json16");
    let js16_html = js16_val["html"].as_str().expect("html16");
    assert!(
        js16_html.find("rgb(81, 82, 83)").unwrap() < js16_html.find("rgb(71, 72, 73)").unwrap(),
        "Trigger A AOT JS: footer-card CSS must precede r-page CSS: {js16_html}"
    );

    // 16. Trigger B (mixed-native vs entry-only native & AOT JS) + `<if lazy>`-wrapped route:
    //     Unmatched boundary-bearing sibling `<route path="/other">` followed by matched styled
    //     `<route path="/">` and `<if condition="show"><footer-card/></if>`. Both AOT JS and
    //     mixed-native (with `<if lazy>`) must emit `footer-card` CSS in `<head>` before route CSS.
    let trig_b_js_files = vec![
        (
            "index.html",
            r#"<!doctype html>
<html>
<head><title>Unmatched Route Sibling</title></head>
<body>
  <route path="/other" component="other-page" exact></route>
  <route path="/" component="home-page" exact></route>
  <if condition="show"><boundary name="b2"><footer-card></footer-card></boundary></if>
</body>
</html>"#,
        ),
        (
            "other-page/other-page.html",
            "<section><boundary name=\"ob\"><span>Other</span></boundary></section>",
        ),
        (
            "home-page/home-page.html",
            "<main class=\"shared\"><boundary name=\"hb\"><span>Home</span></boundary></main>",
        ),
        (
            "home-page/home-page.css",
            ".shared { color: rgb(91, 92, 93); }\n",
        ),
        (
            "footer-card/footer-card.html",
            "<footer class=\"shared\">Footer</footer>",
        ),
        (
            "footer-card/footer-card.css",
            ".shared { color: rgb(101, 102, 103); }\n",
        ),
    ];
    let (_d17, res17, _proto17, js17) = build_fixture(
        &trig_b_js_files,
        CssStrategy::Style,
        DomStrategy::Light,
        false,
    );
    assert_eq!(
        res17.protocol.style_closures["index.html"].component_tags,
        vec!["footer-card"],
        "Trigger B: entry <if> after unmatched boundary-bearing route must stay eager in index.html"
    );
    let js17_runner = format!(
        r#"import * as m from {};
const dec = (b) => new TextDecoder().decode(b);
const s = m.streamResponse({{ entry: 'index.html', requestPath: '/' }});
let r = s.start({{ show: true }});
let html = dec(r.bytes);
while (!r.done) {{
  r = r.boundary ? s.resume(r.boundary.instanceId, {{ show: true }}, 'final') : s.advance();
  html += dec(r.bytes);
}}
console.log(JSON.stringify({{ html, done: r.done }}));"#,
        serde_json::to_string(&format!(
            "file:///{}",
            js17.to_string_lossy().replace('\\', "/")
        ))
        .unwrap()
    );
    let js17_out = Command::new("node")
        .args(["--input-type=module", "-e", &js17_runner])
        .output()
        .expect("node trig B");
    assert!(
        js17_out.status.success(),
        "{}",
        String::from_utf8_lossy(&js17_out.stderr)
    );
    let js17_val: Value = serde_json::from_slice(&js17_out.stdout).expect("json17");
    let js17_html = js17_val["html"].as_str().expect("html17");
    let js_b_head_end = js17_html.find("</head>").expect("head end in JS B");
    let js_b_footer = js17_html.find("rgb(101, 102, 103)").expect("JS B footer");
    let js_b_home = js17_html.find("rgb(91, 92, 93)").expect("JS B home");
    assert!(
        js_b_footer < js_b_home && js_b_home < js_b_head_end,
        "Trigger B AOT JS: footer-card CSS must precede home-page CSS in <head>: {js17_html}"
    );

    // Mixed-native variant (adds an `<if lazy>` wrapping the styled route, exercising both
    // `Selection::step` on the unmatched boundary-bearing route AND lazy-wrapped route discovery).
    let mixed_dir = TempDir::new().expect("mixed tempdir");
    let mixed_app = mixed_dir.path().join("app");
    for (name, content) in [
        (
            "index.html",
            r#"<!doctype html>
<html>
<head><title>Mixed Native Route Cascade</title></head>
<body>
  <route path="/other" component="other-page" exact></route>
  <if condition="show"><boundary name="b2"><footer-card></footer-card></boundary></if>
  <if condition="showRoute" lazy><route path="/" component="home-page" exact></route></if>
</body>
</html>"#,
        ),
        (
            "other-page/other-page.html",
            "<section><boundary name=\"ob\"><span>Other</span></boundary></section>",
        ),
        (
            "home-page/home-page.html",
            "<main class=\"shared\"><boundary name=\"hb\"><span>Home</span></boundary></main>",
        ),
        (
            "home-page/home-page.css",
            ".shared { color: rgb(91, 92, 93); }\n",
        ),
        (
            "footer-card/footer-card.html",
            "<footer class=\"shared\">Footer</footer>",
        ),
        (
            "footer-card/footer-card.css",
            ".shared { color: rgb(101, 102, 103); }\n",
        ),
    ] {
        let p = mixed_app.join(name);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&p, content).unwrap();
    }
    let mixed_res = build(BuildOptions {
        app_dir: mixed_app,
        entry: "index.html".to_owned(),
        css: CssStrategy::Style,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("mixed build");
    assert_eq!(
        mixed_res.protocol.style_closures["index.html"].component_tags,
        vec!["footer-card"],
        "mixed-native + lazy-wrapped route: footer-card must stay eager in index.html closure"
    );
    let mixed_proto =
        Arc::new(Protocol::from_protobuf(&mixed_res.protocol_bytes).expect("mixed protocol"));
    let mut sess18 = StreamingSession::new(
        Arc::clone(&handler),
        Arc::clone(&mixed_proto),
        SessionOptions::new("index.html", "/"),
    )
    .expect("session18");
    let mixed_state = json!({ "show": true, "showRoute": true });
    let st18_0 = sess18.start(&mixed_state).expect("start18");
    let mut bytes18 = st18_0.bytes;
    let mut pending18 = st18_0.boundary;
    while let Some(b) = pending18 {
        let step = sess18
            .resume(b.instance_id, &mixed_state, BoundaryMode::Final)
            .expect("resume18");
        bytes18.extend_from_slice(&step.bytes);
        if step.done {
            pending18 = None;
        } else if step.boundary.is_some() {
            pending18 = step.boundary;
        } else {
            let adv = sess18.advance().expect("advance18");
            bytes18.extend_from_slice(&adv.bytes);
            pending18 = adv.boundary;
        }
    }
    let html18 = String::from_utf8(bytes18).expect("utf8 html18");
    let mix_head_end = html18.find("</head>").expect("head end in mixed native");
    let mix_footer = html18
        .find("rgb(101, 102, 103)")
        .expect("mixed native footer CSS");
    let mix_home = html18
        .find("rgb(91, 92, 93)")
        .expect("mixed native home CSS");
    assert!(
        mix_footer < mix_home && mix_home < mix_head_end,
        "Trigger B mixed-native: footer-card CSS must precede lazy-wrapped route CSS in <head>: {html18}"
    );

    // Control: an `<if lazy>` wrapping ONLY an ordinary styled Light component (no `<route>`)
    // must NOT force an unrelated post-boundary entry `<if>` eager in `index.html`.
    let lazy_ctrl_dir = TempDir::new().expect("lazy ctrl tempdir");
    let lazy_ctrl_app = lazy_ctrl_dir.path().join("app");
    for (name, content) in [
        (
            "index.html",
            r#"<!doctype html>
<html>
<head><title>Lazy Non-Route Control</title></head>
<body>
  <boundary name="b1"><div class="b1">B1</div></boundary>
  <if condition="show"><footer-card></footer-card></if>
  <if condition="showLazy" lazy><lazy-card></lazy-card></if>
</body>
</html>"#,
        ),
        ("footer-card/footer-card.html", "<footer>Footer</footer>"),
        ("footer-card/footer-card.css", "footer { color: #111; }\n"),
        ("lazy-card/lazy-card.html", "<aside>Lazy</aside>"),
        ("lazy-card/lazy-card.css", "aside { color: #222; }\n"),
    ] {
        let p = lazy_ctrl_app.join(name);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&p, content).unwrap();
    }
    let lazy_ctrl_res = build(BuildOptions {
        app_dir: lazy_ctrl_app,
        entry: "index.html".to_owned(),
        css: CssStrategy::Style,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("lazy ctrl build");
    assert!(
        lazy_ctrl_res.protocol.style_closures["index.html"]
            .component_tags
            .is_empty(),
        "ordinary lazy-body CSS (without a route) must NOT force post-boundary entry <if> eager"
    );

    // 17. Active entry `<if lazy>` wrapping only a `<boundary>` before a post-boundary `<for>`
    //     whose collection is `null` at `start()` must stop head-time speculation cleanly.
    let lazy_b_dir = TempDir::new().expect("lazy boundary tempdir");
    let lazy_b_app = lazy_b_dir.path().join("app");
    for (name, content) in [
        (
            "index.html",
            r#"<!doctype html>
<html>
<head><title>Lazy Boundary Before For</title></head>
<body>
  <if condition="showLazy" lazy>
    <boundary name="lb"><div class="lb">LB</div></boundary>
  </if>
  <for each="row in items">
    <if condition="row.show"><a-card></a-card></if>
  </for>
</body>
</html>"#,
        ),
        ("a-card/a-card.html", "<div class=\"ac\">A</div>"),
        ("a-card/a-card.css", ".ac { color: #111; }\n"),
    ] {
        let p = lazy_b_app.join(name);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&p, content).unwrap();
    }
    let lazy_b_res = build(BuildOptions {
        app_dir: lazy_b_app,
        entry: "index.html".to_owned(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("lazy boundary build");
    let lazy_b_proto =
        Arc::new(Protocol::from_protobuf(&lazy_b_res.protocol_bytes).expect("lazy b proto"));
    let mut sess19 = StreamingSession::new(
        Arc::clone(&handler),
        Arc::clone(&lazy_b_proto),
        SessionOptions::new("index.html", "/"),
    )
    .expect("session19");
    let st19_0 = sess19
        .start(&json!({ "showLazy": true, "items": null }))
        .expect("start19 with lazy boundary and null items");
    let b19 = st19_0.boundary.expect("lb").instance_id;
    let _ = sess19
        .resume(
            b19,
            &json!({ "showLazy": true, "items": [] }),
            BoundaryMode::Final,
        )
        .expect("resume19");
    assert!(sess19.advance().expect("finish19").done);

    // 18. A protocol with unpopulated `style_closures` (e.g. low-level HtmlParser/FAST callers
    //     without CSS) must NOT enable entry `<if>` pruning.
    let mut unpop = lazy_ctrl_res.protocol.clone();
    unpop.style_closures.clear();
    for comp in unpop.components.values_mut() {
        comp.css.clear();
        comp.css_href.clear();
    }
    let entry_ifs = unpop.entry_if_fragments(&["index.html"]);
    assert!(!entry_ifs.is_empty(), "fixture must contain an entry <if>");
    assert!(
        unpop
            .prunable_entry_if_fragments(&["index.html"])
            .is_empty(),
        "empty style_closures must not mark entry <if>s as prunable"
    );
    let unpop_proto = Protocol::new(unpop);
    let partial_json = unpop_proto
        .render_partial(json!({ "show": false }), "index.html", "/", "")
        .expect("render_partial with empty style_closures");
    let partial_val: Value = serde_json::from_str(&partial_json).expect("partial json");
    assert!(
        partial_val["templates"]
            .as_object()
            .is_some_and(|t| t.contains_key("footer-card")),
        "unpopulated style_closures must retain false-branch templates in render_partial: {partial_json}"
    );

    // 19. Active `<if lazy>` wrapping a `<boundary>` before `<if condition="show"><footer-card/></if><late-card/>`
    //     must treat the lazy boundary as a suspension point in both `collect_entry_cascade_events`
    //     (preserving `[footer-card, late-card]` head cascade order in Style strategy) and
    //     `boundary_hostless_routed_link_ifs` (retaining post-lazy-boundary CSS in routed Link mode).
    let lazy_cascade_dir = TempDir::new().expect("lazy cascade tempdir");
    let lazy_cascade_app = lazy_cascade_dir.path().join("app");
    for (name, content) in [
        (
            "index.html",
            r#"<!doctype html>
<html>
<head><title>Lazy Boundary Cascade</title></head>
<body>
  <if condition="showLazy" lazy>
    <boundary name="lb"><div class="lb">LB</div></boundary>
  </if>
  <if condition="show"><boundary name="fb"><footer-card></footer-card></boundary></if>
  <boundary name="lcb"><late-card></late-card></boundary>
</body>
</html>"#,
        ),
        (
            "footer-card/footer-card.html",
            "<footer class=\"shared\">Footer</footer>",
        ),
        (
            "footer-card/footer-card.css",
            ".shared { color: rgb(121, 122, 123); }\n",
        ),
        (
            "late-card/late-card.html",
            "<aside class=\"shared\">Late</aside>",
        ),
        (
            "late-card/late-card.css",
            ".shared { color: rgb(131, 132, 133); }\n",
        ),
    ] {
        let p = lazy_cascade_app.join(name);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&p, content).unwrap();
    }
    let lazy_cascade_res = build(BuildOptions {
        app_dir: lazy_cascade_app,
        entry: "index.html".to_owned(),
        css: CssStrategy::Style,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("lazy cascade build");
    assert_eq!(
        lazy_cascade_res.protocol.style_closures["index.html"].component_tags,
        vec!["footer-card", "late-card"],
        "entry <if> after boundary-bearing <if lazy> before <late-card> must keep head cascade order"
    );
    let lazy_cascade_proto =
        Arc::new(Protocol::from_protobuf(&lazy_cascade_res.protocol_bytes).expect("lc proto"));
    let mut sess20 = StreamingSession::new(
        Arc::clone(&handler),
        Arc::clone(&lazy_cascade_proto),
        SessionOptions::new("index.html", "/"),
    )
    .expect("session20");
    let lc_state = json!({ "showLazy": true, "show": true });
    let st20_0 = sess20.start(&lc_state).expect("start20");
    let mut bytes20 = st20_0.bytes;
    let mut pending20 = st20_0.boundary;
    while let Some(b) = pending20 {
        let step = sess20
            .resume(b.instance_id, &lc_state, BoundaryMode::Final)
            .expect("resume20");
        bytes20.extend_from_slice(&step.bytes);
        if step.done {
            pending20 = None;
        } else if step.boundary.is_some() {
            pending20 = step.boundary;
        } else {
            let adv = sess20.advance().expect("advance20");
            bytes20.extend_from_slice(&adv.bytes);
            pending20 = adv.boundary;
        }
    }
    let html20 = String::from_utf8(bytes20).expect("utf8 html20");
    let lc_head_end = html20.find("</head>").expect("head end");
    let lc_footer = html20.find("rgb(121, 122, 123)").expect("footer CSS");
    let lc_late = html20.find("rgb(131, 132, 133)").expect("late CSS");
    assert!(
        lc_footer < lc_late && lc_late < lc_head_end,
        "mixed-native Style stream must emit footer-card CSS before late-card CSS in <head>: {html20}"
    );

    // Routed Link counterpart: `<if lazy>` boundary before a styled entry `<if>` must also
    // retain document ownership in `index.html`'s closure (`boundary_hostless_routed_link_ifs`).
    let lazy_link_dir = TempDir::new().expect("lazy link tempdir");
    let lazy_link_app = lazy_link_dir.path().join("app");
    for (name, content) in [
        (
            "index.html",
            r#"<!doctype html>
<html>
<head><title>Lazy Boundary Routed Link</title></head>
<body>
  <if condition="showLazy" lazy>
    <boundary name="lb"><div class="lb">LB</div></boundary>
  </if>
  <if condition="show"><footer-card></footer-card></if>
  <route path="/" component="home-page" exact></route>
</body>
</html>"#,
        ),
        ("footer-card/footer-card.html", "<footer>Footer</footer>"),
        ("footer-card/footer-card.css", "footer { color: #111; }\n"),
        ("home-page/home-page.html", "<main>Home</main>"),
    ] {
        let p = lazy_link_app.join(name);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&p, content).unwrap();
    }
    let lazy_link_res = build(BuildOptions {
        app_dir: lazy_link_app,
        entry: "index.html".to_owned(),
        css: CssStrategy::Link,
        dom: DomStrategy::Light,
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("lazy link build");
    assert_eq!(
        lazy_link_res.protocol.style_closures["index.html"].component_tags,
        vec!["footer-card"],
        "routed Link entry must retain post-lazy-boundary <if> CSS in index.html closure"
    );
}
