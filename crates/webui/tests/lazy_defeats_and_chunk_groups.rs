// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use tempfile::TempDir;
use webui::{
    build, prepare_build, BuildOptions, ChunkGroupKind, Plugin, ProjectionManifestSource,
    LAZY_STATIC_IMPORT_DEFEAT,
};

fn create_app(files: &[(&str, &str)]) -> TempDir {
    let dir = TempDir::new().expect("temp dir");
    for (rel, content) in files {
        let full = dir.path().join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(&full, content).expect("write file");
    }
    dir
}

fn webui_component(tag: &str, class_name: &str, extra_imports: &str) -> String {
    format!(
        "{extra_imports}\nimport {{ WebUIElement, observable }} from '@microsoft/webui-framework';\nexport class {class_name} extends WebUIElement {{ @observable active = false; }}\n{class_name}.define('{tag}');\n"
    )
}

fn build_app(dir: &Path) -> webui::BuildResult {
    build(BuildOptions {
        app_dir: dir.to_path_buf(),
        plugin: Some(Plugin::WebUI),
        modules_out: Some(dir.join(".webui")),
        metafile: true,
        ..BuildOptions::default()
    })
    .expect("webui build")
}

fn defeat_warnings(result: &webui::BuildResult) -> Vec<&webui::Diagnostic> {
    result
        .warnings
        .iter()
        .filter(|w| w.error_code() == Some(LAZY_STATIC_IMPORT_DEFEAT))
        .collect()
}

// ── Feature 1: Silent <if lazy> static-import defeat warnings ────────────────

#[test]
fn warns_on_direct_eager_static_import_of_lazy_only_component() {
    let app = create_app(&[
        (
            "index.html",
            r#"<!doctype html><html><body><app-shell></app-shell><script type="module" src="/index.js"></script></body></html>"#,
        ),
        ("index.ts", "import './app-shell/app-shell.js';\n"),
        (
            "app-shell/app-shell.html",
            r#"<if condition="open" lazy><emoji-picker></emoji-picker></if>"#,
        ),
        (
            "app-shell/app-shell.ts",
            &webui_component(
                "app-shell",
                "AppShell",
                "// leftover static import (extensionless, like Vite/TS apps)\nimport '../emoji-picker/emoji-picker';",
            ),
        ),
        ("emoji-picker/emoji-picker.html", "<div>Emoji</div>"),
        (
            "emoji-picker/emoji-picker.ts",
            &webui_component("emoji-picker", "EmojiPicker", ""),
        ),
    ]);

    let result = build_app(app.path());
    let defeats = defeat_warnings(&result);
    assert_eq!(defeats.len(), 1, "expected 1 defeat warning: {defeats:?}");

    let w = defeats[0];
    assert_eq!(w.severity(), webui::Severity::Warning);
    assert_eq!(w.error_code(), Some(LAZY_STATIC_IMPORT_DEFEAT));
    assert_eq!(w.component_name(), Some("app-shell/app-shell.ts"));
    assert_eq!(w.position_line_column(), Some((2, 1)));
    assert_eq!(
        w.snippet_text(),
        Some("import '../emoji-picker/emoji-picker';")
    );
    assert!(
        w.title().contains("<emoji-picker>")
            && w.title().contains("app-shell::lazy:@0")
            && w.title().contains("app-shell/app-shell.ts"),
        "unexpected title: {}",
        w.title()
    );
    assert!(
        w.help_text()
            .is_some_and(|h| h.contains("import type") && h.contains("lazy.webui.js")),
        "unexpected help: {:?}",
        w.help_text()
    );
}

#[test]
fn warns_on_entry_script_and_route_component_and_transitive_barrel_defeats() {
    let app = create_app(&[
        (
            "index.html",
            concat!(
                "<!doctype html><html><body><app-shell></app-shell>",
                r#"<route path="/chats" component="chats-page" exact />"#,
                r#"<script type="module" src="/assets/bootstrap.js"></script></body></html>"#,
            ),
        ),
        (
            "bootstrap.ts",
            "import './app-shell/app-shell.js';\nimport './gif-picker/gif-picker.js';\n",
        ),
        (
            "app-shell/app-shell.html",
            r#"<outlet /><if condition="gifOpen" lazy><gif-picker></gif-picker></if>"#,
        ),
        (
            "app-shell/app-shell.ts",
            &webui_component("app-shell", "AppShell", ""),
        ),
        (
            "chats-page/chats-page.html",
            r#"<if condition="attachOpen" lazy><attach-modal></attach-modal></if>"#,
        ),
        (
            "chats-page/chats-page.ts",
            &webui_component(
                "chats-page",
                "ChatsPage",
                "import { helper } from '../shared/barrel';\nexport const h = helper;",
            ),
        ),
        (
            "shared/barrel.ts",
            "export const helper = 1;\nexport * from '../attach-modal/attach-modal';\n",
        ),
        ("gif-picker/gif-picker.html", "<div>GIF</div>"),
        (
            "gif-picker/gif-picker.ts",
            &webui_component("gif-picker", "GifPicker", ""),
        ),
        ("attach-modal/attach-modal.html", "<dialog></dialog>"),
        (
            "attach-modal/attach-modal.ts",
            &webui_component("attach-modal", "AttachModal", ""),
        ),
    ]);

    let result = build_app(app.path());
    let defeats = defeat_warnings(&result);
    assert_eq!(defeats.len(), 2, "expected 2 defeat warnings: {defeats:?}");

    let attach = defeats
        .iter()
        .find(|w| w.title().contains("<attach-modal>"))
        .expect("attach-modal defeat");
    assert_eq!(attach.component_name(), Some("shared/barrel.ts"));
    assert_eq!(attach.position_line_column(), Some((2, 1)));
    assert!(
        attach.title().contains("chats-page/chats-page.ts")
            && attach.title().contains("chats-page::lazy:@0"),
        "transitive defeat should name eager root and lazy region: {}",
        attach.title()
    );

    let gif = defeats
        .iter()
        .find(|w| w.title().contains("<gif-picker>"))
        .expect("gif-picker defeat");
    assert_eq!(gif.component_name(), Some("bootstrap.ts"));
    assert_eq!(gif.position_line_column(), Some((2, 1)));
    assert!(
        gif.title().contains("app-shell::lazy:@0"),
        "entry defeat should name region: {}",
        gif.title()
    );
}

#[test]
fn warns_on_nested_lazy_owner_statically_importing_inner_lazy_child() {
    let app = create_app(&[
        ("index.html", "<app-shell></app-shell>"),
        (
            "app-shell/app-shell.html",
            r#"<if condition="open" lazy><outer-dialog></outer-dialog></if>"#,
        ),
        (
            "app-shell/app-shell.ts",
            &webui_component("app-shell", "AppShell", ""),
        ),
        (
            "outer-dialog/outer-dialog.html",
            r#"<outer-header></outer-header><if condition="advanced" lazy><inner-panel></inner-panel></if>"#,
        ),
        (
            "outer-dialog/outer-dialog.ts",
            &webui_component(
                "outer-dialog",
                "OuterDialog",
                // Importing same-region child `outer-header` is valid;
                // importing nested-lazy child `inner-panel` is a defeat.
                "import '../outer-header/outer-header';\nimport '../inner-panel/inner-panel';",
            ),
        ),
        ("outer-header/outer-header.html", "<h2>Header</h2>"),
        (
            "outer-header/outer-header.ts",
            &webui_component("outer-header", "OuterHeader", ""),
        ),
        ("inner-panel/inner-panel.html", "<section>Inner</section>"),
        (
            "inner-panel/inner-panel.ts",
            &webui_component("inner-panel", "InnerPanel", ""),
        ),
    ]);

    let result = build_app(app.path());
    let defeats = defeat_warnings(&result);
    assert_eq!(
        defeats.len(),
        1,
        "only nested-lazy defeat should warn: {defeats:?}"
    );
    assert!(defeats[0].title().contains("<inner-panel>"));
    assert!(defeats[0].title().contains("outer-dialog::lazy:@0"));
    assert_eq!(
        defeats[0].component_name(),
        Some("outer-dialog/outer-dialog.ts")
    );
    assert!(!defeats[0].title().contains("outer-header"));
}

#[test]
fn warns_on_explicit_component_module_package_specifier_import() {
    let app = create_app(&[
        ("index.html", "<app-shell></app-shell>"),
        (
            "app-shell/app-shell.html",
            r#"<if condition="open" lazy><vendor-picker></vendor-picker></if>"#,
        ),
        (
            "app-shell/app-shell.ts",
            &webui_component(
                "app-shell",
                "AppShell",
                "import '@contoso/ui/vendor-picker.js';",
            ),
        ),
        ("vendor-picker/vendor-picker.html", "<div>Vendor</div>"),
    ]);

    let result = build(BuildOptions {
        app_dir: app.path().to_path_buf(),
        plugin: Some(Plugin::WebUI),
        component_modules: BTreeMap::from([(
            "vendor-picker".to_string(),
            "@contoso/ui/vendor-picker.js".to_string(),
        )]),
        ..BuildOptions::default()
    })
    .expect("build");

    let defeats = defeat_warnings(&result);
    assert_eq!(defeats.len(), 1, "{defeats:?}");
    assert!(defeats[0].title().contains("<vendor-picker>"));
    assert!(defeats[0].title().contains("app-shell::lazy:@0"));
}

#[test]
fn zero_false_positives_for_clean_lazy_type_only_dynamic_and_shared_eager_components() {
    let app = create_app(&[
        (
            "index.html",
            concat!(
                "<!doctype html><html><body><site-header></site-header><app-shell></app-shell>",
                r#"<route path="/reports" component="reports-page" exact />"#,
                r#"<script type="module" src="/index.js"></script></body></html>"#,
            ),
        ),
        (
            "index.ts",
            concat!(
                "import './.webui/lazy.webui.js';\n",
                "import './site-header/site-header.js';\n",
                "import './app-shell/app-shell.js';\n",
                "import './shared-badge/shared-badge.js';\n",
                "import './route-chart/route-chart.js';\n",
                "import type { EmojiPicker } from './emoji-picker/emoji-picker';\n",
                "import { type EmojiProps } from './emoji-picker/emoji-picker.js';\n",
                "export type { EmojiPicker, EmojiProps };\n",
                "// import './emoji-picker/emoji-picker';\n",
                "const text = \"import './emoji-picker/emoji-picker'\";\n",
                "import rawSource from './emoji-picker/emoji-picker.ts?raw';\n",
                "export const loadLazy = () => import('./emoji-picker/emoji-picker.js');\n",
                "export { text, rawSource };\n",
            ),
        ),
        (
            "site-header/site-header.html",
            "<shared-badge></shared-badge>",
        ),
        (
            "site-header/site-header.ts",
            &webui_component("site-header", "SiteHeader", ""),
        ),
        ("shared-badge/shared-badge.html", "<span>Badge</span>"),
        (
            "shared-badge/shared-badge.ts",
            &webui_component("shared-badge", "SharedBadge", ""),
        ),
        (
            "reports-page/reports-page.html",
            "<route-chart></route-chart>",
        ),
        (
            "reports-page/reports-page.ts",
            &webui_component(
                "reports-page",
                "ReportsPage",
                "import '../route-chart/route-chart';",
            ),
        ),
        ("route-chart/route-chart.html", "<canvas></canvas>"),
        (
            "route-chart/route-chart.ts",
            &webui_component("route-chart", "RouteChart", ""),
        ),
        (
            "app-shell/app-shell.html",
            concat!(
                "<outlet />",
                r#"<if condition="open" lazy>"#,
                "<shared-badge></shared-badge>",
                "<route-chart></route-chart>",
                "<emoji-picker></emoji-picker>",
                "</if>",
            ),
        ),
        (
            "app-shell/app-shell.ts",
            &webui_component(
                "app-shell",
                "AppShell",
                "import type { EmojiPicker } from '../emoji-picker/emoji-picker';\nexport type P = EmojiPicker;\nimport '../cycle-a';",
            ),
        ),
        // Cyclic eager imports must terminate cleanly without false positives.
        ("cycle-a.ts", "import './cycle-b';\nexport const a = 1;\n"),
        ("cycle-b.ts", "import './cycle-a';\nexport const b = 2;\n"),
        (
            "emoji-picker/emoji-picker.html",
            "<emoji-cell></emoji-cell>",
        ),
        (
            "emoji-picker/emoji-picker.ts",
            &webui_component(
                "emoji-picker",
                "EmojiPicker",
                // Lazy-only component importing another component in the SAME lazy region is valid.
                "import './emoji-cell';\nexport interface EmojiProps { id: string; }",
            ),
        ),
        ("emoji-picker/emoji-cell.html", "<button>😀</button>"),
        (
            "emoji-picker/emoji-cell.ts",
            &webui_component("emoji-cell", "EmojiCell", ""),
        ),
    ]);

    let result = build_app(app.path());
    let defeats = defeat_warnings(&result);
    assert!(
        defeats.is_empty(),
        "expected ZERO false-positive defeat warnings, got: {defeats:#?}"
    );
}

#[test]
fn manifest_check_catches_bundler_aliased_eager_inclusion() {
    use webui_protocol::projection_manifest::{
        sha256_bytes as sha, ProjectionAdapter, ProjectionComponent, ProjectionManifest,
        ProjectionProducer, PRODUCER_NAME, SCHEMA_ID,
    };

    let app = create_app(&[
        (
            "index.html",
            r#"<!doctype html><html><body><app-shell></app-shell><script type="module" src="/index.js"></script></body></html>"#,
        ),
        (
            "app-shell/app-shell.html",
            r#"<if condition="open" lazy><aliased-panel></aliased-panel></if>"#,
        ),
        // Aliased specifier cannot be resolved by relative path scanning alone.
        (
            "app-shell/app-shell.ts",
            &webui_component("app-shell", "AppShell", "import '@/aliased-panel';"),
        ),
        ("aliased-panel/aliased-panel.html", "<div>Aliased</div>"),
        (
            "aliased-panel/aliased-panel.ts",
            &webui_component("aliased-panel", "AliasedPanel", ""),
        ),
        ("dist/index.js", "// bundled eager entry"),
        ("dist/shared-eager.js", "// bundled eager chunk"),
    ]);

    let shell_bytes = fs::read(app.path().join("app-shell/app-shell.ts")).expect("read shell");
    let panel_bytes =
        fs::read(app.path().join("aliased-panel/aliased-panel.ts")).expect("read panel");
    let entry_bytes = fs::read(app.path().join("dist/index.js")).expect("read entry");
    let shared_bytes = fs::read(app.path().join("dist/shared-eager.js")).expect("read shared");

    let mut manifest = ProjectionManifest {
        schema: SCHEMA_ID.to_string(),
        producer: ProjectionProducer {
            name: PRODUCER_NAME.to_string(),
            version: "3.5.0".to_string(),
        },
        adapter: ProjectionAdapter {
            name: "vite".to_string(),
            bundler: "vite@8.0.0".to_string(),
        },
        root: ".".to_string(),
        analysis_hash: format!("sha256:{}", "a".repeat(64)),
        build_id: String::new(),
        inputs: BTreeMap::from([
            ("app-shell/app-shell.ts".to_string(), sha(&shell_bytes)),
            (
                "aliased-panel/aliased-panel.ts".to_string(),
                sha(&panel_bytes),
            ),
        ]),
        outputs: BTreeMap::from([
            ("dist/index.js".to_string(), sha(&entry_bytes)),
            ("dist/shared-eager.js".to_string(), sha(&shared_bytes)),
        ]),
        components: BTreeMap::from([
            (
                "app-shell".to_string(),
                ProjectionComponent {
                    module: "app-shell/app-shell.ts".to_string(),
                    outputs: vec!["dist/index.js".to_string()],
                    hydration_keys: vec!["active".to_string()],
                    navigation_keys: vec!["active".to_string()],
                    ..Default::default()
                },
            ),
            (
                "aliased-panel".to_string(),
                ProjectionComponent {
                    module: "aliased-panel/aliased-panel.ts".to_string(),
                    outputs: vec!["dist/shared-eager.js".to_string()],
                    hydration_keys: vec!["active".to_string()],
                    navigation_keys: vec!["active".to_string()],
                    ..Default::default()
                },
            ),
        ]),
        entry_closures: BTreeMap::from([(
            "dist/index.js".to_string(),
            vec!["dist/shared-eager.js".to_string()],
        )]),
    };
    manifest.build_id = manifest.compute_build_id();
    let manifest_json = serde_json::to_string(&manifest).expect("serialize manifest");

    let prepared = prepare_build(BuildOptions {
        app_dir: app.path().to_path_buf(),
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("prepare");
    let result = prepared
        .finish(vec![ProjectionManifestSource::Inline {
            manifest_path: app.path().join("projection.json"),
            json: manifest_json,
        }])
        .expect("finish");

    let defeats = defeat_warnings(&result);
    assert_eq!(defeats.len(), 1, "{defeats:?}");
    assert!(defeats[0].title().contains("<aliased-panel>"));
    assert!(defeats[0].title().contains("dist/shared-eager.js"));
    assert!(defeats[0].title().contains("app-shell::lazy:@0"));
}

#[test]
fn multi_entry_manifest_and_sources_only_check_entries_reachable_from_current_page() {
    use webui_protocol::projection_manifest::{
        sha256_bytes as sha, ProjectionAdapter, ProjectionComponent, ProjectionManifest,
        ProjectionProducer, PRODUCER_NAME, SCHEMA_ID,
    };

    let app = create_app(&[
        (
            "home.html",
            r#"<!doctype html><html><body><home-shell></home-shell><script type="module" src="/home.js"></script></body></html>"#,
        ),
        (
            "scriptless.html",
            r#"<!doctype html><html><body><home-shell></home-shell></body></html>"#,
        ),
        // Unrelated page entry script in the same directory statically imports
        // `<heavy-chart>`, which is lazy on `home.html` and must not warn there.
        ("index.ts", "import './heavy-chart/heavy-chart';\n"),
        ("home.ts", "import './home-shell/home-shell.js';\n"),
        (
            "home-shell/home-shell.html",
            r#"<if condition="open" lazy><heavy-chart></heavy-chart></if>"#,
        ),
        (
            "home-shell/home-shell.ts",
            &webui_component("home-shell", "HomeShell", ""),
        ),
        ("heavy-chart/heavy-chart.html", "<canvas></canvas>"),
        (
            "heavy-chart/heavy-chart.ts",
            &webui_component("heavy-chart", "HeavyChart", ""),
        ),
        ("dist/home.js", "// home entry"),
        ("dist/home-shared.js", "// home shared"),
        ("dist/admin.js", "// admin entry"),
        ("dist/admin-shared.js", "// admin shared with heavy-chart"),
    ]);

    let make_manifest = |chart_outputs: Vec<String>| -> String {
        let shell_bytes = fs::read(app.path().join("home-shell/home-shell.ts")).expect("shell");
        let chart_bytes = fs::read(app.path().join("heavy-chart/heavy-chart.ts")).expect("chart");
        let home_bytes = fs::read(app.path().join("dist/home.js")).expect("home");
        let home_shared_bytes =
            fs::read(app.path().join("dist/home-shared.js")).expect("home-shared");
        let admin_bytes = fs::read(app.path().join("dist/admin.js")).expect("admin");
        let admin_shared_bytes =
            fs::read(app.path().join("dist/admin-shared.js")).expect("admin-shared");

        let mut manifest = ProjectionManifest {
            schema: SCHEMA_ID.to_string(),
            producer: ProjectionProducer {
                name: PRODUCER_NAME.to_string(),
                version: "3.5.0".to_string(),
            },
            adapter: ProjectionAdapter {
                name: "vite".to_string(),
                bundler: "vite@8.0.0".to_string(),
            },
            root: ".".to_string(),
            analysis_hash: format!("sha256:{}", "b".repeat(64)),
            build_id: String::new(),
            inputs: BTreeMap::from([
                ("home-shell/home-shell.ts".to_string(), sha(&shell_bytes)),
                ("heavy-chart/heavy-chart.ts".to_string(), sha(&chart_bytes)),
            ]),
            outputs: BTreeMap::from([
                ("dist/home.js".to_string(), sha(&home_bytes)),
                ("dist/home-shared.js".to_string(), sha(&home_shared_bytes)),
                ("dist/admin.js".to_string(), sha(&admin_bytes)),
                ("dist/admin-shared.js".to_string(), sha(&admin_shared_bytes)),
            ]),
            components: BTreeMap::from([
                (
                    "home-shell".to_string(),
                    ProjectionComponent {
                        module: "home-shell/home-shell.ts".to_string(),
                        outputs: vec!["dist/home.js".to_string()],
                        hydration_keys: vec!["active".to_string()],
                        navigation_keys: vec!["active".to_string()],
                        ..Default::default()
                    },
                ),
                (
                    "heavy-chart".to_string(),
                    ProjectionComponent {
                        module: "heavy-chart/heavy-chart.ts".to_string(),
                        outputs: chart_outputs,
                        hydration_keys: vec!["active".to_string()],
                        navigation_keys: vec!["active".to_string()],
                        ..Default::default()
                    },
                ),
            ]),
            entry_closures: BTreeMap::from([
                (
                    "dist/home.js".to_string(),
                    vec!["dist/home-shared.js".to_string()],
                ),
                (
                    "dist/admin.js".to_string(),
                    vec!["dist/admin-shared.js".to_string()],
                ),
            ]),
        };
        manifest.build_id = manifest.compute_build_id();
        serde_json::to_string(&manifest).expect("serialize manifest")
    };

    // 1. `<heavy-chart>` is only eager in `dist/admin-shared.js` (unrelated page):
    //    building `home.html` must NOT emit a false-positive defeat warning.
    let unrelated_manifest = make_manifest(vec!["dist/admin-shared.js".to_string()]);
    let home_clean = prepare_build(BuildOptions {
        app_dir: app.path().to_path_buf(),
        entry: "home.html".to_string(),
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("prepare home")
    .finish(vec![ProjectionManifestSource::Inline {
        manifest_path: app.path().join("projection.json"),
        json: unrelated_manifest.clone(),
    }])
    .expect("finish home");
    assert!(
        defeat_warnings(&home_clean).is_empty(),
        "unrelated entry closure must not warn on home.html: {:?}",
        defeat_warnings(&home_clean)
    );

    // 2. A page with no `<script type="module">` tags must also not warn.
    let scriptless_clean = prepare_build(BuildOptions {
        app_dir: app.path().to_path_buf(),
        entry: "scriptless.html".to_string(),
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("prepare scriptless")
    .finish(vec![ProjectionManifestSource::Inline {
        manifest_path: app.path().join("projection.json"),
        json: unrelated_manifest,
    }])
    .expect("finish scriptless");
    assert!(
        defeat_warnings(&scriptless_clean).is_empty(),
        "page without entry scripts must not warn: {:?}",
        defeat_warnings(&scriptless_clean)
    );

    // 3. When `<heavy-chart>` IS in `dist/home-shared.js` (this page's closure),
    //    the warning MUST fire naming `dist/home-shared.js` and not `dist/admin-shared.js`.
    let defeated_manifest = make_manifest(vec![
        "dist/admin-shared.js".to_string(),
        "dist/home-shared.js".to_string(),
    ]);
    let home_defeated = prepare_build(BuildOptions {
        app_dir: app.path().to_path_buf(),
        entry: "home.html".to_string(),
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("prepare home defeated")
    .finish(vec![ProjectionManifestSource::Inline {
        manifest_path: app.path().join("projection.json"),
        json: defeated_manifest,
    }])
    .expect("finish home defeated");
    let defeats = defeat_warnings(&home_defeated);
    assert_eq!(defeats.len(), 1, "{defeats:?}");
    assert!(defeats[0].title().contains("dist/home-shared.js"));
    assert!(!defeats[0].title().contains("dist/admin-shared.js"));
}

#[test]
fn relative_component_module_overrides_resolve_extensionless_and_ts_mapped_files() {
    let app = create_app(&[
        ("index.html", "<app-shell></app-shell>"),
        (
            "app-shell/app-shell.html",
            concat!(
                r#"<if condition="open" lazy>"#,
                "<emoji-picker></emoji-picker>",
                "<attach-modal></attach-modal>",
                "<index-panel></index-panel>",
                "<query-panel></query-panel>",
                "</if>",
            ),
        ),
        (
            "app-shell/app-shell.ts",
            &webui_component("app-shell", "AppShell", ""),
        ),
        ("emoji-picker/emoji-picker.html", "<div>Emoji</div>"),
        (
            "custom/picker.ts",
            &webui_component("emoji-picker", "EmojiPicker", ""),
        ),
        ("attach-modal/attach-modal.html", "<dialog></dialog>"),
        (
            "custom/modal.ts",
            &webui_component("attach-modal", "AttachModal", ""),
        ),
        ("index-panel/index-panel.html", "<section></section>"),
        (
            "custom/index-panel/index.ts",
            &webui_component("index-panel", "IndexPanel", ""),
        ),
        ("query-panel/query-panel.html", "<aside></aside>"),
        (
            "custom/query-panel.ts",
            &webui_component("query-panel", "QueryPanel", ""),
        ),
    ]);

    let result = build(BuildOptions {
        app_dir: app.path().to_path_buf(),
        plugin: Some(Plugin::WebUI),
        modules_out: Some(app.path().join(".webui")),
        component_modules: BTreeMap::from([
            // Extensionless relative override -> resolves to `custom/picker.ts`
            ("emoji-picker".to_string(), "../custom/picker".to_string()),
            // TS `.js` specifier -> resolves to `custom/modal.ts`
            ("attach-modal".to_string(), "../custom/modal.js".to_string()),
            // Directory index override -> resolves to `custom/index-panel/index.ts`
            (
                "index-panel".to_string(),
                "../custom/index-panel".to_string(),
            ),
            // Relative override with query string -> resolves to `custom/query-panel.ts`
            (
                "query-panel".to_string(),
                "../custom/query-panel.ts?raw=1".to_string(),
            ),
        ]),
        ..BuildOptions::default()
    })
    .expect("build");

    let lazy_group = result
        .chunk_groups
        .iter()
        .find(|g| g.name == "lazy-app-shell-0")
        .unwrap_or_else(|| panic!("missing lazy-app-shell-0 in {:#?}", result.chunk_groups));
    assert_eq!(lazy_group.kind, ChunkGroupKind::Lazy);

    let file_of = |tag: &str| -> &str {
        lazy_group
            .components
            .iter()
            .find(|c| c.tag == tag)
            .and_then(|c| c.file.as_deref())
            .unwrap_or_else(|| panic!("missing resolved file for <{tag}> in {lazy_group:#?}"))
    };
    assert!(
        file_of("emoji-picker").ends_with("/custom/picker.ts"),
        "got {}",
        file_of("emoji-picker")
    );
    assert!(
        file_of("attach-modal").ends_with("/custom/modal.ts"),
        "got {}",
        file_of("attach-modal")
    );
    assert!(
        file_of("index-panel").ends_with("/custom/index-panel/index.ts"),
        "got {}",
        file_of("index-panel")
    );
    assert!(
        file_of("query-panel").ends_with("/custom/query-panel.ts?raw=1"),
        "got {}",
        file_of("query-panel")
    );
}

#[test]
fn route_pending_and_error_boundary_components_are_excluded_from_route_chunks() {
    let app = create_app(&[
        (
            "index.html",
            concat!(
                "<!doctype html><html><body><app-shell></app-shell>",
                r#"<route path="/chats" component="chats-page" pending="chats-skeleton" error="chats-error" exact />"#,
                "</body></html>",
            ),
        ),
        ("app-shell/app-shell.html", "<outlet />"),
        (
            "app-shell/app-shell.ts",
            &webui_component("app-shell", "AppShell", ""),
        ),
        (
            "chats-page/chats-page.html",
            "<chat-row></chat-row><shared-spinner></shared-spinner>",
        ),
        (
            "chats-page/chats-page.ts",
            &webui_component("chats-page", "ChatsPage", ""),
        ),
        ("chat-row/chat-row.html", "<div>Row</div>"),
        (
            "chat-row/chat-row.ts",
            &webui_component("chat-row", "ChatRow", ""),
        ),
        (
            "chats-skeleton/chats-skeleton.html",
            "<shared-spinner></shared-spinner>",
        ),
        (
            "chats-skeleton/chats-skeleton.ts",
            &webui_component("chats-skeleton", "ChatsSkeleton", ""),
        ),
        ("chats-error/chats-error.html", "<p>Error</p>"),
        (
            "chats-error/chats-error.ts",
            &webui_component("chats-error", "ChatsError", ""),
        ),
        ("shared-spinner/shared-spinner.html", "<span>...</span>"),
        (
            "shared-spinner/shared-spinner.ts",
            &webui_component("shared-spinner", "SharedSpinner", ""),
        ),
    ]);

    let result = build_app(app.path());
    let chats_group = result
        .chunk_groups
        .iter()
        .find(|g| g.name == "route-chats")
        .expect("route-chats group");
    let chats_tags: Vec<&str> = chats_group
        .components
        .iter()
        .map(|c| c.tag.as_str())
        .collect();
    assert_eq!(chats_tags, ["chat-row", "chats-page"]);

    // Boundary components and helpers shared with boundaries must not appear in
    // any route or lazy chunk group.
    for group in &result.chunk_groups {
        for comp in &group.components {
            assert!(
                !matches!(
                    comp.tag.as_str(),
                    "chats-skeleton" | "chats-error" | "shared-spinner"
                ),
                "boundary component <{}> leaked into chunk group '{}'",
                comp.tag,
                group.name
            );
        }
    }
}

#[test]
fn merged_manifests_with_identical_relative_output_keys_under_different_roots_do_not_false_warn() {
    use webui_protocol::projection_manifest::{
        sha256_bytes as sha, ProjectionAdapter, ProjectionComponent, ProjectionManifest,
        ProjectionProducer, PRODUCER_NAME, SCHEMA_ID,
    };

    let app = create_app(&[
        (
            "index.html",
            r#"<!doctype html><html><body><app-shell></app-shell><script type="module" src="/index.js"></script></body></html>"#,
        ),
        (
            "app-shell/app-shell.html",
            r#"<if condition="open" lazy><lazy-widget></lazy-widget></if>"#,
        ),
        (
            "app-shell/app-shell.ts",
            &webui_component("app-shell", "AppShell", ""),
        ),
        ("lazy-widget/lazy-widget.html", "<div>Widget</div>"),
        (
            "lazy-widget/lazy-widget.ts",
            &webui_component("lazy-widget", "LazyWidget", ""),
        ),
    ]);

    // Manifest 1 (root A): owns `app-shell`, entry `dist/index.js` -> `dist/shared.js`.
    let root_a = TempDir::new().expect("root_a");
    fs::create_dir_all(root_a.path().join("src")).expect("mkdir");
    fs::create_dir_all(root_a.path().join("dist")).expect("mkdir");
    let shell_src = b"export const shell = 1;";
    let idx_out = b"import './shared.js';";
    let shared_a_out = b"export const a = 1;";
    fs::write(root_a.path().join("src/app-shell.ts"), shell_src).expect("write");
    fs::write(root_a.path().join("dist/index.js"), idx_out).expect("write");
    fs::write(root_a.path().join("dist/shared.js"), shared_a_out).expect("write");
    let mut manifest_a = ProjectionManifest {
        schema: SCHEMA_ID.to_string(),
        producer: ProjectionProducer {
            name: PRODUCER_NAME.to_string(),
            version: "3.5.0".to_string(),
        },
        adapter: ProjectionAdapter {
            name: "vite".to_string(),
            bundler: "vite@8.0.0".to_string(),
        },
        root: ".".to_string(),
        analysis_hash: format!("sha256:{}", "c".repeat(64)),
        build_id: String::new(),
        inputs: BTreeMap::from([("src/app-shell.ts".to_string(), sha(shell_src))]),
        outputs: BTreeMap::from([
            ("dist/index.js".to_string(), sha(idx_out)),
            ("dist/shared.js".to_string(), sha(shared_a_out)),
        ]),
        components: BTreeMap::from([(
            "app-shell".to_string(),
            ProjectionComponent {
                module: "src/app-shell.ts".to_string(),
                outputs: vec!["dist/index.js".to_string()],
                hydration_keys: vec!["active".to_string()],
                navigation_keys: vec!["active".to_string()],
                ..Default::default()
            },
        )]),
        entry_closures: BTreeMap::from([(
            "dist/index.js".to_string(),
            vec!["dist/shared.js".to_string()],
        )]),
    };
    manifest_a.build_id = manifest_a.compute_build_id();

    // Manifest 2 (root B): owns `lazy-widget` in its OWN `dist/shared.js` (a
    // completely different physical file from root A's `dist/shared.js`).
    let root_b = TempDir::new().expect("root_b");
    fs::create_dir_all(root_b.path().join("src")).expect("mkdir");
    fs::create_dir_all(root_b.path().join("dist")).expect("mkdir");
    let widget_src = b"export const widget = 2;";
    let shared_b_out = b"export const b = 2;";
    fs::write(root_b.path().join("src/lazy-widget.ts"), widget_src).expect("write");
    fs::write(root_b.path().join("dist/shared.js"), shared_b_out).expect("write");
    let mut manifest_b = ProjectionManifest {
        schema: SCHEMA_ID.to_string(),
        producer: ProjectionProducer {
            name: PRODUCER_NAME.to_string(),
            version: "3.5.0".to_string(),
        },
        adapter: ProjectionAdapter {
            name: "vite".to_string(),
            bundler: "vite@8.0.0".to_string(),
        },
        root: ".".to_string(),
        analysis_hash: format!("sha256:{}", "d".repeat(64)),
        build_id: String::new(),
        inputs: BTreeMap::from([("src/lazy-widget.ts".to_string(), sha(widget_src))]),
        outputs: BTreeMap::from([("dist/shared.js".to_string(), sha(shared_b_out))]),
        components: BTreeMap::from([(
            "lazy-widget".to_string(),
            ProjectionComponent {
                module: "src/lazy-widget.ts".to_string(),
                outputs: vec!["dist/shared.js".to_string()],
                hydration_keys: vec!["active".to_string()],
                navigation_keys: vec!["active".to_string()],
                ..Default::default()
            },
        )]),
        entry_closures: BTreeMap::new(),
    };
    manifest_b.build_id = manifest_b.compute_build_id();

    let result = prepare_build(BuildOptions {
        app_dir: app.path().to_path_buf(),
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("prepare")
    .finish(vec![
        ProjectionManifestSource::Inline {
            manifest_path: root_a.path().join("projection.json"),
            json: serde_json::to_string(&manifest_a).expect("json a"),
        },
        ProjectionManifestSource::Inline {
            manifest_path: root_b.path().join("projection.json"),
            json: serde_json::to_string(&manifest_b).expect("json b"),
        },
    ])
    .expect("finish");

    assert!(
        defeat_warnings(&result).is_empty(),
        "independent roots reusing relative key dist/shared.js must not trigger false warning: {:?}",
        defeat_warnings(&result)
    );
}

#[test]
fn effective_component_module_overrides_replace_unused_siblings_for_defeat_detection() {
    let app = create_app(&[
        ("index.html", "<app-shell></app-shell>"),
        (
            "app-shell/app-shell.html",
            r#"<if condition="open" lazy><outer-dialog></outer-dialog><unused-lazy></unused-lazy></if>"#,
        ),
        // Unused sibling of `app-shell` imports `unused-lazy` (must NOT warn once overridden).
        (
            "app-shell/app-shell.ts",
            &webui_component(
                "app-shell",
                "AppShellUnused",
                "import '../custom/unused-lazy';",
            ),
        ),
        // Active override of `app-shell` imports the active override of `outer-dialog` (MUST warn)
        // AND imports the unused sibling of `unused-lazy` (must NOT warn).
        (
            "custom/app-shell-override.ts",
            &webui_component(
                "app-shell",
                "AppShellOverride",
                "import './outer-dialog-override';\nimport '../unused-lazy/unused-lazy';",
            ),
        ),
        (
            "outer-dialog/outer-dialog.html",
            r#"<if condition="inner" lazy><inner-panel></inner-panel></if>"#,
        ),
        // Unused sibling of `outer-dialog` (clean).
        (
            "outer-dialog/outer-dialog.ts",
            &webui_component("outer-dialog", "OuterDialogUnused", ""),
        ),
        // Active override of `outer-dialog` statically imports `inner-panel` (MUST warn).
        (
            "custom/outer-dialog-override.ts",
            &webui_component(
                "outer-dialog",
                "OuterDialogOverride",
                "import '../inner-panel/inner-panel';",
            ),
        ),
        ("inner-panel/inner-panel.html", "<div>Inner</div>"),
        (
            "inner-panel/inner-panel.ts",
            &webui_component("inner-panel", "InnerPanel", ""),
        ),
        ("unused-lazy/unused-lazy.html", "<div>Unused</div>"),
        (
            "unused-lazy/unused-lazy.ts",
            &webui_component("unused-lazy", "UnusedLazySibling", ""),
        ),
        (
            "custom/unused-lazy.ts",
            &webui_component("unused-lazy", "UnusedLazyOverride", ""),
        ),
    ]);

    let result = build(BuildOptions {
        app_dir: app.path().to_path_buf(),
        plugin: Some(Plugin::WebUI),
        modules_out: Some(app.path().join(".webui")),
        component_modules: BTreeMap::from([
            (
                "app-shell".to_string(),
                "../custom/app-shell-override".to_string(),
            ),
            (
                "outer-dialog".to_string(),
                "../custom/outer-dialog-override".to_string(),
            ),
            (
                "unused-lazy".to_string(),
                "../custom/unused-lazy".to_string(),
            ),
        ]),
        ..BuildOptions::default()
    })
    .expect("build");

    let defeats = defeat_warnings(&result);
    assert_eq!(
        defeats.len(),
        2,
        "expected 2 override defeats: {defeats:#?}"
    );
    assert!(defeats.iter().any(|w| {
        w.component_name() == Some("custom/app-shell-override.ts")
            && w.title().contains("<outer-dialog>")
    }));
    assert!(defeats.iter().any(|w| {
        w.component_name() == Some("custom/outer-dialog-override.ts")
            && w.title().contains("<inner-panel>")
    }));
    assert!(!defeats.iter().any(|w| w.title().contains("<unused-lazy>")));
}

#[test]
fn scriptless_index_html_ignores_unrelated_index_ts_and_skips_non_script_assets() {
    let app = create_app(&[
        // No `<script type="module">` tag in `index.html`: unrelated `index.ts`
        // must NOT be treated as an active page entry!
        (
            "index.html",
            "<!doctype html><html><body><app-shell></app-shell></body></html>",
        ),
        ("index.ts", "import './emoji-picker/emoji-picker';\n"),
        (
            "app-shell/app-shell.html",
            r#"<if condition="open" lazy><emoji-picker></emoji-picker></if>"#,
        ),
        // Imports non-script assets (.css and .json) whose contents resemble an import;
        // non-script assets must not be queued or parsed as TypeScript.
        (
            "app-shell/app-shell.ts",
            &webui_component(
                "app-shell",
                "AppShell",
                "import './styles.css';\nimport data from './data.json';\nexport { data };",
            ),
        ),
        (
            "app-shell/styles.css",
            "/* import '../emoji-picker/emoji-picker'; */\n.shell { color: red; }\n",
        ),
        (
            "app-shell/data.json",
            r#"{ "note": "import '../emoji-picker/emoji-picker';" }"#,
        ),
        ("emoji-picker/emoji-picker.html", "<div>Emoji</div>"),
        (
            "emoji-picker/emoji-picker.ts",
            &webui_component("emoji-picker", "EmojiPicker", ""),
        ),
    ]);

    let result = build_app(app.path());
    assert!(
        defeat_warnings(&result).is_empty(),
        "scriptless index.html and non-script assets must not warn: {:?}",
        defeat_warnings(&result)
    );
}

#[test]
fn low_priority_module_scripts_are_checked_for_defeats_without_entering_module_preloads() {
    use webui_protocol::projection_manifest::{
        sha256_bytes as sha, ProjectionAdapter, ProjectionComponent, ProjectionManifest,
        ProjectionProducer, PRODUCER_NAME, SCHEMA_ID,
    };

    let app = create_app(&[
        (
            "index.html",
            concat!(
                "<!doctype html><html><head>",
                r#"<script type="module" src="/critical.js"></script>"#,
                r#"<script type="module" src="/low-entry.js" fetchpriority="low"></script>"#,
                "</head><body><app-shell></app-shell></body></html>",
            ),
        ),
        ("critical.ts", "import './app-shell/app-shell.js';\n"),
        // Source-level defeat in a fetchpriority="low" entry script.
        ("low-entry.ts", "import './emoji-picker/emoji-picker';\n"),
        (
            "app-shell/app-shell.html",
            r#"<if condition="open" lazy><emoji-picker></emoji-picker><manifest-panel></manifest-panel></if>"#,
        ),
        (
            "app-shell/app-shell.ts",
            &webui_component("app-shell", "AppShell", ""),
        ),
        ("emoji-picker/emoji-picker.html", "<div>Emoji</div>"),
        (
            "emoji-picker/emoji-picker.ts",
            &webui_component("emoji-picker", "EmojiPicker", ""),
        ),
        ("manifest-panel/manifest-panel.html", "<div>Panel</div>"),
        (
            "manifest-panel/manifest-panel.ts",
            &webui_component("manifest-panel", "ManifestPanel", ""),
        ),
        ("dist/critical.js", "// critical entry"),
        ("dist/critical-chunk.js", "// critical chunk"),
        ("dist/low-entry.js", "// low-priority entry"),
        ("dist/low-chunk.js", "// low-priority shared chunk"),
    ]);

    let shell_b = fs::read(app.path().join("app-shell/app-shell.ts")).expect("read");
    let emoji_b = fs::read(app.path().join("emoji-picker/emoji-picker.ts")).expect("read");
    let panel_b = fs::read(app.path().join("manifest-panel/manifest-panel.ts")).expect("read");
    let crit_b = fs::read(app.path().join("dist/critical.js")).expect("read");
    let crit_chunk_b = fs::read(app.path().join("dist/critical-chunk.js")).expect("read");
    let low_b = fs::read(app.path().join("dist/low-entry.js")).expect("read");
    let low_chunk_b = fs::read(app.path().join("dist/low-chunk.js")).expect("read");

    let mut manifest = ProjectionManifest {
        schema: SCHEMA_ID.to_string(),
        producer: ProjectionProducer {
            name: PRODUCER_NAME.to_string(),
            version: "3.5.0".to_string(),
        },
        adapter: ProjectionAdapter {
            name: "vite".to_string(),
            bundler: "vite@8.0.0".to_string(),
        },
        root: ".".to_string(),
        analysis_hash: format!("sha256:{}", "e".repeat(64)),
        build_id: String::new(),
        inputs: BTreeMap::from([
            ("app-shell/app-shell.ts".to_string(), sha(&shell_b)),
            ("emoji-picker/emoji-picker.ts".to_string(), sha(&emoji_b)),
            (
                "manifest-panel/manifest-panel.ts".to_string(),
                sha(&panel_b),
            ),
        ]),
        outputs: BTreeMap::from([
            ("dist/critical.js".to_string(), sha(&crit_b)),
            ("dist/critical-chunk.js".to_string(), sha(&crit_chunk_b)),
            ("dist/low-entry.js".to_string(), sha(&low_b)),
            ("dist/low-chunk.js".to_string(), sha(&low_chunk_b)),
        ]),
        components: BTreeMap::from([
            (
                "app-shell".to_string(),
                ProjectionComponent {
                    module: "app-shell/app-shell.ts".to_string(),
                    outputs: vec!["dist/critical.js".to_string()],
                    hydration_keys: vec!["active".to_string()],
                    navigation_keys: vec!["active".to_string()],
                    ..Default::default()
                },
            ),
            (
                "emoji-picker".to_string(),
                ProjectionComponent {
                    module: "emoji-picker/emoji-picker.ts".to_string(),
                    outputs: vec!["dist/low-entry.js".to_string()],
                    hydration_keys: vec!["active".to_string()],
                    navigation_keys: vec!["active".to_string()],
                    ..Default::default()
                },
            ),
            (
                "manifest-panel".to_string(),
                ProjectionComponent {
                    module: "manifest-panel/manifest-panel.ts".to_string(),
                    outputs: vec!["dist/low-chunk.js".to_string()],
                    hydration_keys: vec!["active".to_string()],
                    navigation_keys: vec!["active".to_string()],
                    ..Default::default()
                },
            ),
        ]),
        entry_closures: BTreeMap::from([
            (
                "dist/critical.js".to_string(),
                vec!["dist/critical-chunk.js".to_string()],
            ),
            (
                "dist/low-entry.js".to_string(),
                vec!["dist/low-chunk.js".to_string()],
            ),
        ]),
    };
    manifest.build_id = manifest.compute_build_id();

    let result = prepare_build(BuildOptions {
        app_dir: app.path().to_path_buf(),
        plugin: Some(Plugin::WebUI),
        ..BuildOptions::default()
    })
    .expect("prepare")
    .finish(vec![ProjectionManifestSource::Inline {
        manifest_path: app.path().join("projection.json"),
        json: serde_json::to_string(&manifest).expect("json"),
    }])
    .expect("finish");

    // Preload hints must STILL exclude `low-chunk.js`!
    assert_eq!(result.protocol.module_preloads, ["/critical-chunk.js"]);

    // Defeat detection MUST catch both the source defeat (`emoji-picker` in `low-entry.ts`)
    // and the manifest defeat (`manifest-panel` in `dist/low-chunk.js`).
    let defeats = defeat_warnings(&result);
    assert_eq!(defeats.len(), 2, "{defeats:#?}");
    assert!(defeats.iter().any(|w| {
        w.component_name() == Some("low-entry.ts") && w.title().contains("<emoji-picker>")
    }));
    assert!(defeats.iter().any(|w| {
        w.title().contains("<manifest-panel>") && w.title().contains("dist/low-chunk.js")
    }));
}

// ── Feature 2: Bundler-agnostic route/pack chunk-group manifest ────────────

#[test]
fn derives_route_and_lazy_pack_chunk_groups_without_crossing_lazy_boundaries() {
    let app = create_app(&[
        (
            "index.html",
            concat!(
                "<!doctype html><html><body><app-shell></app-shell>",
                r#"<route path="/chats" component="chats-page">"#,
                r#"<route path=":id" component="chat-thread" exact />"#,
                "</route>",
                r#"<route path="/settings" component="settings-page" exact />"#,
                r#"<route path="/contacts" component="contacts-page" exact />"#,
                "</body></html>",
            ),
        ),
        (
            "app-shell/app-shell.html",
            "<nav-rail></nav-rail><user-avatar></user-avatar><outlet />",
        ),
        (
            "app-shell/app-shell.ts",
            &webui_component("app-shell", "AppShell", ""),
        ),
        ("nav-rail/nav-rail.html", "<nav></nav>"),
        (
            "nav-rail/nav-rail.ts",
            &webui_component("nav-rail", "NavRail", ""),
        ),
        ("user-avatar/user-avatar.html", "<img />"),
        (
            "user-avatar/user-avatar.ts",
            &webui_component("user-avatar", "UserAvatar", ""),
        ),
        // /chats: 3 exclusive scripted components + 1 scriptless divider + shared search-box + user-avatar + 2 lazy regions
        (
            "chats-page/chats-page.html",
            concat!(
                "<user-avatar></user-avatar><search-box></search-box>",
                "<chat-list></chat-list><chat-composer></chat-composer><chat-divider></chat-divider>",
                "<outlet />",
                r#"<if condition="pickerOpen" lazy><emoji-picker></emoji-picker><emoji-tabs></emoji-tabs><lazy-tooltip></lazy-tooltip></if>"#,
                r#"<if condition="attachOpen" lazy><attach-modal></attach-modal><rich-editor></rich-editor></if>"#,
            ),
        ),
        (
            "chats-page/chats-page.ts",
            &webui_component("chats-page", "ChatsPage", ""),
        ),
        ("chat-list/chat-list.html", "<chat-row></chat-row>"),
        (
            "chat-list/chat-list.ts",
            &webui_component("chat-list", "ChatList", ""),
        ),
        ("chat-row/chat-row.html", "<div>Row</div>"),
        (
            "chat-row/chat-row.ts",
            &webui_component("chat-row", "ChatRow", ""),
        ),
        ("chat-composer/chat-composer.html", "<textarea></textarea>"),
        (
            "chat-composer/chat-composer.ts",
            &webui_component("chat-composer", "ChatComposer", ""),
        ),
        // Scriptless component must be omitted from JS chunk groups.
        ("chat-divider/chat-divider.html", "<hr />"),
        // Nested route /chats/:id
        (
            "chat-thread/chat-thread.html",
            "<thread-header></thread-header>",
        ),
        (
            "chat-thread/chat-thread.ts",
            &webui_component("chat-thread", "ChatThread", ""),
        ),
        ("thread-header/thread-header.html", "<h3>Thread</h3>"),
        (
            "thread-header/thread-header.ts",
            &webui_component("thread-header", "ThreadHeader", ""),
        ),
        // /settings: uses rich-editor eagerly (also used lazily on /chats!) + its own lazy region sharing lazy-tooltip
        (
            "settings-page/settings-page.html",
            concat!(
                "<user-avatar></user-avatar><profile-form></profile-form><rich-editor></rich-editor>",
                r#"<if condition="exportOpen" lazy><export-dialog></export-dialog><lazy-tooltip></lazy-tooltip></if>"#,
            ),
        ),
        (
            "settings-page/settings-page.ts",
            &webui_component("settings-page", "SettingsPage", ""),
        ),
        ("profile-form/profile-form.html", "<form></form>"),
        (
            "profile-form/profile-form.ts",
            &webui_component("profile-form", "ProfileForm", ""),
        ),
        ("rich-editor/rich-editor.html", "<div>Editor</div>"),
        (
            "rich-editor/rich-editor.ts",
            &webui_component("rich-editor", "RichEditor", ""),
        ),
        // /contacts: shares search-box with /chats
        (
            "contacts-page/contacts-page.html",
            "<search-box></search-box><contact-card></contact-card>",
        ),
        (
            "contacts-page/contacts-page.ts",
            &webui_component("contacts-page", "ContactsPage", ""),
        ),
        ("contact-card/contact-card.html", "<div>Contact</div>"),
        (
            "contact-card/contact-card.ts",
            &webui_component("contact-card", "ContactCard", ""),
        ),
        ("search-box/search-box.html", "<input />"),
        (
            "search-box/search-box.ts",
            &webui_component("search-box", "SearchBox", ""),
        ),
        // Lazy-only components
        ("emoji-picker/emoji-picker.html", "<div>Emoji</div>"),
        (
            "emoji-picker/emoji-picker.ts",
            &webui_component("emoji-picker", "EmojiPicker", ""),
        ),
        ("emoji-tabs/emoji-tabs.html", "<div>Tabs</div>"),
        (
            "emoji-tabs/emoji-tabs.ts",
            &webui_component("emoji-tabs", "EmojiTabs", ""),
        ),
        ("attach-modal/attach-modal.html", "<dialog></dialog>"),
        (
            "attach-modal/attach-modal.ts",
            &webui_component("attach-modal", "AttachModal", ""),
        ),
        ("export-dialog/export-dialog.html", "<dialog></dialog>"),
        (
            "export-dialog/export-dialog.ts",
            &webui_component("export-dialog", "ExportDialog", ""),
        ),
        ("lazy-tooltip/lazy-tooltip.html", "<span>Tip</span>"),
        (
            "lazy-tooltip/lazy-tooltip.ts",
            &webui_component("lazy-tooltip", "LazyTooltip", ""),
        ),
    ]);

    let prepared = prepare_build(BuildOptions {
        app_dir: app.path().to_path_buf(),
        plugin: Some(Plugin::WebUI),
        modules_out: Some(app.path().join(".webui")),
        metafile: true,
        ..BuildOptions::default()
    })
    .expect("prepare");
    let prepared_groups = prepared.chunk_groups().to_vec();
    let result = prepared.finish(Vec::new()).expect("finish");
    assert_eq!(result.chunk_groups, prepared_groups);
    assert!(defeat_warnings(&result).is_empty());

    let group_tags = |name: &str| -> Vec<&str> {
        result
            .chunk_groups
            .iter()
            .find(|g| g.name == name)
            .unwrap_or_else(|| panic!("missing group '{name}' in {:#?}", result.chunk_groups))
            .components
            .iter()
            .map(|c| c.tag.as_str())
            .collect()
    };

    // Entry group absorbs startup components (including user-avatar shared across routes).
    assert_eq!(
        group_tags("entry"),
        ["app-shell", "nav-rail", "user-avatar"]
    );

    // Co-loaded route components coalesce per route without crossing <route> or <if lazy>.
    assert_eq!(
        group_tags("route-chats"),
        ["chat-composer", "chat-list", "chat-row", "chats-page"]
    );
    assert_eq!(
        group_tags("route-chats-id"),
        ["chat-thread", "thread-header"]
    );
    assert_eq!(
        group_tags("route-contacts"),
        ["contact-card", "contacts-page"]
    );
    assert_eq!(
        group_tags("route-settings"),
        ["profile-form", "settings-page"]
    );

    // Cross-route shared components coalesce by exact consumer set; rich-editor
    // (eager on /settings + lazy on /chats) stays out of route-settings so /chats
    // lazy activation never drags in /settings!
    let shared_groups: Vec<&webui::ChunkGroup> = result
        .chunk_groups
        .iter()
        .filter(|g| g.kind == ChunkGroupKind::Shared)
        .collect();
    assert_eq!(shared_groups.len(), 2, "{shared_groups:#?}");
    assert!(shared_groups.iter().any(|g| {
        g.routes == ["/chats", "/contacts"]
            && g.components
                .iter()
                .map(|c| c.tag.as_str())
                .collect::<Vec<_>>()
                == ["search-box"]
    }));
    assert!(shared_groups.iter().any(|g| {
        g.routes == ["/settings"]
            && g.regions == ["chats-page::lazy:@1"]
            && g.components
                .iter()
                .map(|c| c.tag.as_str())
                .collect::<Vec<_>>()
                == ["rich-editor"]
    }));

    // Lazy-only components stay strictly isolated per pack (and lazy-shared for multi-pack).
    assert_eq!(
        group_tags("lazy-chats-page-0"),
        ["emoji-picker", "emoji-tabs"]
    );
    assert_eq!(group_tags("lazy-chats-page-1"), ["attach-modal"]);
    assert_eq!(group_tags("lazy-settings-page-0"), ["export-dialog"]);

    let lazy_shared: Vec<&webui::ChunkGroup> = result
        .chunk_groups
        .iter()
        .filter(|g| g.kind == ChunkGroupKind::LazyShared)
        .collect();
    assert_eq!(lazy_shared.len(), 1);
    assert_eq!(
        lazy_shared[0].regions,
        ["chats-page::lazy:@0", "settings-page::lazy:@0"]
    );
    assert_eq!(
        lazy_shared[0]
            .components
            .iter()
            .map(|c| c.tag.as_str())
            .collect::<Vec<_>>(),
        ["lazy-tooltip"]
    );

    // Every scripted component appears in AT MOST ONE group, and scriptless chat-divider is absent.
    let mut seen = BTreeSet::new();
    for group in &result.chunk_groups {
        for comp in &group.components {
            assert!(
                seen.insert(comp.tag.as_str()),
                "duplicate component <{}> across chunk groups",
                comp.tag
            );
            assert!(comp.file.as_ref().is_some_and(|f| !f.contains('\\')));
            assert!(!comp.module.contains('\\'));
        }
    }
    assert!(!seen.contains("chat-divider"));

    // Metafile JSON includes `chunkGroups` matching `result.chunk_groups`.
    let metafile: serde_json::Value =
        serde_json::from_str(result.metafile.as_deref().expect("metafile")).expect("json");
    let meta_groups = metafile["chunkGroups"]
        .as_array()
        .expect("chunkGroups array in metafile");
    assert_eq!(meta_groups.len(), result.chunk_groups.len());
}
