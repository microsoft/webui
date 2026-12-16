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
                !head_html.contains("shell-banner"),
                "head leaked shell-banner: {head_html}"
            );
            assert!(
                !head_html.contains("stream-feed"),
                "head leaked stream-feed: {head_html}"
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
                !shell_html.contains("shell-banner"),
                "false shell leaked shell-banner: {shell_html}"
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
                !head_html.contains("shell-banner"),
                "head must NOT pre-emit boundary-enclosed shell-banner CSS: {head_html}"
            );
            assert!(
                !head_html.contains("stream-feed"),
                "head must NOT pre-emit deferred boundary stream-feed CSS: {head_html}"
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
            assert!(
                shell_html.contains("data-webui-resource=\"shell-banner\""),
                "{shell_html}"
            );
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
    files.push((
        "asset-dialog/asset-dialog.html",
        "<dialog class=\"asset-dialog\">Modal</dialog>",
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

    // 2. Entry protocol retains content-feed (for showFeed=true) AND prunes asset-dialog!
    assert!(res.protocol.components.contains_key("content-feed"));
    assert!(!res.protocol.components.contains_key("asset-dialog"));
    assert!(!res.component_asset_files.is_empty());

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
