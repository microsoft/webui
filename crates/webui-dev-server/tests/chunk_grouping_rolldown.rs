// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! End-to-end Rolldown 1.3.2 bundler proof for WebUI route/pack chunk grouping.
//!
//! Compares Rolldown's default code-splitting (BEFORE) against grouping driven
//! directly by `PreparedBuild::chunk_groups()` (AFTER) on a realistic
//! multi-route + `<if lazy>` application fixture:
//! - Measures exact total emitted chunks and exact per-route cold JS chunk counts.
//! - Proves strict `<if lazy>` isolation in the emitted Rolldown chunks (zero
//!   lazy-only modules in entry/route/shared chunks, zero static imports from
//!   eager chunks into lazy chunks, and per-pack lazy chunk coalescing).

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rolldown::{Bundler, BundlerOptions, InputItem};
use rolldown_common::{
    CodeSplittingMode, ManualCodeSplittingOptions, MatchGroup, MatchGroupName, MatchGroupTest,
    Output, OutputChunk, OutputFormat, Platform,
};
use tempfile::TempDir;
use webui::{prepare_build, BuildOptions, ChunkGroup, ChunkGroupKind, Plugin};

fn normalize_id(raw: &str) -> String {
    let stripped = raw
        .split(['?', '#'])
        .next()
        .unwrap_or(raw)
        .strip_prefix(r"\\?\")
        .unwrap_or(raw)
        .replace('\\', "/");
    let bytes = stripped.as_bytes();
    if bytes.len() >= 3 && bytes[1] == b':' && bytes[2] == b'/' && bytes[0].is_ascii_uppercase() {
        let mut out = String::with_capacity(stripped.len());
        out.push((bytes[0] as char).to_ascii_lowercase());
        out.push_str(&stripped[1..]);
        out
    } else {
        stripped
    }
}

fn component_ts(tag: &str, class_name: &str, helper_import: &str) -> String {
    format!(
        "{helper_import}\nexport class {class_name} {{\n  static tag = '{tag}';\n  render() {{ return '{tag}:' + {class_name}.tag; }}\n}}\n(globalThis as any).__defined?.push('{tag}');\n"
    )
}

fn write_component(root: &Path, dir: &str, tag: &str, class_name: &str, html: &str, helper: &str) {
    let base = root.join("src").join(dir).join(tag);
    fs::create_dir_all(&base).expect("mkdir");
    fs::write(base.join(format!("{tag}.html")), html).expect("write html");
    fs::write(
        base.join(format!("{tag}.ts")),
        component_ts(tag, class_name, helper),
    )
    .expect("write ts");
}

/// Build a Dragon-inspired multi-route + `<if lazy>` fixture:
/// - Entry: 3 components (app-shell, nav-rail, user-avatar)
/// - `/chats`: 11 exclusive components + 2 shared (search-box, empty-state)
///   + 2 `<if lazy>` regions:
///     - `chats-page::lazy:@0`: emoji-picker, emoji-grid, emoji-tabs + lazy-tooltip
///     - `chats-page::lazy:@1`: attach-modal, file-preview
/// - `/settings`: 7 exclusive components + 1 `<if lazy>` region:
///     - `settings-page::lazy:@0`: export-dialog, export-progress + lazy-tooltip
/// - `/contacts`: 6 exclusive components + 2 shared (search-box, empty-state)
fn create_multi_route_fixture() -> (TempDir, Vec<String>, Vec<String>, Vec<String>, Vec<String>) {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path();
    fs::create_dir_all(root.join("src/shared")).expect("mkdir");
    fs::write(
        root.join("src/shared/runtime.ts"),
        "export const register = (name: string) => name;\n",
    )
    .expect("write runtime");

    fs::write(
        root.join("src/index.html"),
        concat!(
            "<!doctype html><html><body><app-shell></app-shell>",
            r#"<route path="/chats" component="chats-page" exact />"#,
            r#"<route path="/settings" component="settings-page" exact />"#,
            r#"<route path="/contacts" component="contacts-page" exact />"#,
            r#"<script type="module" src="/index.js"></script></body></html>"#,
        ),
    )
    .expect("write index.html");

    // Entry components
    write_component(
        root,
        "shell",
        "app-shell",
        "AppShell",
        "<nav-rail></nav-rail><user-avatar></user-avatar><outlet />",
        "import { register } from '../../shared/runtime.js'; export const k = register('app-shell');",
    );
    write_component(root, "shell", "nav-rail", "NavRail", "<nav></nav>", "");
    write_component(root, "shell", "user-avatar", "UserAvatar", "<img />", "");

    // Shared multi-route components (/chats + /contacts)
    write_component(root, "common", "search-box", "SearchBox", "<input />", "");
    write_component(
        root,
        "common",
        "empty-state",
        "EmptyState",
        "<p>Empty</p>",
        "",
    );

    // /chats exclusive components (11 total)
    let chat_children = [
        ("chat-list", "ChatList"),
        ("chat-row", "ChatRow"),
        ("chat-header", "ChatHeader"),
        ("chat-composer", "ChatComposer"),
        ("chat-thread-bar", "ChatThreadBar"),
        ("chat-status", "ChatStatus"),
        ("chat-typing", "ChatTyping"),
        ("chat-filter", "ChatFilter"),
        ("chat-pinned", "ChatPinned"),
        ("chat-scroll", "ChatScroll"),
    ];
    let mut chat_html = String::from(
        "<user-avatar></user-avatar><search-box></search-box><empty-state></empty-state>",
    );
    for (tag, class_name) in chat_children {
        chat_html.push_str(&format!("<{tag}></{tag}>"));
        write_component(root, "chats", tag, class_name, "<div>chat</div>", "");
    }
    chat_html.push_str(
        r#"<if condition="pickerOpen" lazy><emoji-picker></emoji-picker><emoji-grid></emoji-grid><emoji-tabs></emoji-tabs><lazy-tooltip></lazy-tooltip></if>"#,
    );
    chat_html.push_str(
        r#"<if condition="attachOpen" lazy><attach-modal></attach-modal><file-preview></file-preview></if>"#,
    );
    write_component(root, "chats", "chats-page", "ChatsPage", &chat_html, "");

    // /settings exclusive components (7 total)
    let settings_children = [
        ("settings-nav", "SettingsNav"),
        ("profile-form", "ProfileForm"),
        ("theme-panel", "ThemePanel"),
        ("notif-panel", "NotifPanel"),
        ("privacy-panel", "PrivacyPanel"),
        ("shortcut-panel", "ShortcutPanel"),
    ];
    let mut settings_html = String::from("<user-avatar></user-avatar>");
    for (tag, class_name) in settings_children {
        settings_html.push_str(&format!("<{tag}></{tag}>"));
        write_component(root, "settings", tag, class_name, "<div>settings</div>", "");
    }
    settings_html.push_str(
        r#"<if condition="exportOpen" lazy><export-dialog></export-dialog><export-progress></export-progress><lazy-tooltip></lazy-tooltip></if>"#,
    );
    write_component(
        root,
        "settings",
        "settings-page",
        "SettingsPage",
        &settings_html,
        "",
    );

    // /contacts exclusive components (6 total)
    let contact_children = [
        ("contact-list", "ContactList"),
        ("contact-card", "ContactCard"),
        ("contact-detail", "ContactDetail"),
        ("contact-filter", "ContactFilter"),
        ("contact-actions", "ContactActions"),
    ];
    let mut contacts_html = String::from("<search-box></search-box><empty-state></empty-state>");
    for (tag, class_name) in contact_children {
        contacts_html.push_str(&format!("<{tag}></{tag}>"));
        write_component(root, "contacts", tag, class_name, "<div>contact</div>", "");
    }
    write_component(
        root,
        "contacts",
        "contacts-page",
        "ContactsPage",
        &contacts_html,
        "",
    );

    // Lazy-only components (8 total across 3 lazy regions + 1 lazy-shared).
    // `emoji-picker` also imports the startup-shared `shared/runtime.ts` helper to
    // verify `includeDependenciesRecursively: false` never pulls a startup helper
    // into a named lazy chunk.
    for (tag, class_name) in [
        ("emoji-picker", "EmojiPicker"),
        ("emoji-grid", "EmojiGrid"),
        ("emoji-tabs", "EmojiTabs"),
        ("attach-modal", "AttachModal"),
        ("file-preview", "FilePreview"),
        ("export-dialog", "ExportDialog"),
        ("export-progress", "ExportProgress"),
        ("lazy-tooltip", "LazyTooltip"),
    ] {
        let helper = if tag == "emoji-picker" {
            "import { register } from '../../shared/runtime.js'; export const k = register('emoji-picker');"
        } else {
            ""
        };
        write_component(root, "lazy", tag, class_name, "<div>lazy</div>", helper);
    }

    // Minimal local stub for `@microsoft/webui-framework/lazy.js` used by generated `lazy.webui.js`
    fs::write(
        root.join("src/lazy-runtime-stub.ts"),
        "export const registered: any[] = [];\nexport function registerGeneratedLazyScripts(regions: any, loaders: any) { registered.push([regions, loaders]); }\n",
    )
    .expect("write stub");

    // Entry script: imports entry shell eagerly, imports lazy.webui.js, and
    // registers per-component dynamic route loaders (exact WebUI router pattern).
    let mut chats_tags: Vec<String> = vec![
        "chats-page".into(),
        "search-box".into(),
        "empty-state".into(),
    ];
    chats_tags.extend(chat_children.iter().map(|(t, _)| (*t).to_owned()));
    let mut settings_tags: Vec<String> = vec!["settings-page".into()];
    settings_tags.extend(settings_children.iter().map(|(t, _)| (*t).to_owned()));
    let mut contacts_tags: Vec<String> = vec![
        "contacts-page".into(),
        "search-box".into(),
        "empty-state".into(),
    ];
    contacts_tags.extend(contact_children.iter().map(|(t, _)| (*t).to_owned()));
    let lazy_tags: Vec<String> = [
        "emoji-picker",
        "emoji-grid",
        "emoji-tabs",
        "attach-modal",
        "file-preview",
        "export-dialog",
        "export-progress",
        "lazy-tooltip",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();

    let mut loader_lines = String::new();
    for (folder, tag) in [
        ("common", "search-box"),
        ("common", "empty-state"),
        ("chats", "chats-page"),
        ("settings", "settings-page"),
        ("contacts", "contacts-page"),
    ]
    .into_iter()
    .chain(chat_children.iter().map(|(t, _)| ("chats", *t)))
    .chain(settings_children.iter().map(|(t, _)| ("settings", *t)))
    .chain(contact_children.iter().map(|(t, _)| ("contacts", *t)))
    {
        loader_lines.push_str(&format!(
            "  '{tag}': () => import('./{folder}/{tag}/{tag}.ts'),\n"
        ));
    }

    fs::write(
        root.join("src/index.ts"),
        format!(
            concat!(
                "import '../.webui/lazy.webui.js';\n",
                "import './shell/app-shell/app-shell.ts';\n",
                "import './shell/nav-rail/nav-rail.ts';\n",
                "import './shell/user-avatar/user-avatar.ts';\n",
                "export const routeLoaders = {{\n",
                "{loaders}",
                "}};\n",
            ),
            loaders = loader_lines
        ),
    )
    .expect("write index.ts");

    (temp, chats_tags, settings_tags, contacts_tags, lazy_tags)
}

fn rolldown_groups_from_manifest(groups: &[ChunkGroup]) -> ManualCodeSplittingOptions {
    let mut match_groups = Vec::new();
    for group in groups {
        if group.kind == ChunkGroupKind::Entry {
            continue;
        }
        let paths: Arc<HashSet<String>> = Arc::new(
            group
                .components
                .iter()
                .filter_map(|c| c.file.as_deref().map(normalize_id))
                .collect(),
        );
        if paths.is_empty() {
            continue;
        }
        let priority = match group.kind {
            ChunkGroupKind::Lazy | ChunkGroupKind::LazyShared => 20,
            ChunkGroupKind::Route | ChunkGroupKind::Shared => 10,
            ChunkGroupKind::Entry => 5,
        };
        let matcher = Arc::clone(&paths);
        let test = MatchGroupTest::Function(Arc::new(move |ids: Vec<String>| {
            let matcher = Arc::clone(&matcher);
            Box::pin(async move {
                Ok(ids
                    .into_iter()
                    .map(|id| matcher.contains(&normalize_id(&id)))
                    .collect())
            })
        }));
        match_groups.push(MatchGroup {
            name: MatchGroupName::Static(format!("webui-{}", group.name)),
            test: Some(test),
            priority: Some(priority),
            include_dependencies_recursively: Some(false),
            ..Default::default()
        });
    }
    ManualCodeSplittingOptions {
        groups: Some(match_groups),
        ..Default::default()
    }
}

fn strip_verbatim(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(stripped) = raw.strip_prefix(r"\\?\") {
        PathBuf::from(stripped)
    } else {
        path.to_path_buf()
    }
}

async fn run_rolldown(
    root: &Path,
    out_dir: &Path,
    code_splitting: CodeSplittingMode,
) -> Vec<OutputChunk> {
    let canonical_root = strip_verbatim(&fs::canonicalize(root).expect("canonical root"));
    let stub = canonical_root.join("src/lazy-runtime-stub.ts");
    let options = BundlerOptions {
        cwd: Some(canonical_root.clone()),
        input: Some(vec![InputItem {
            name: Some("index".to_string()),
            import: canonical_root
                .join("src/index.ts")
                .to_string_lossy()
                .into_owned(),
        }]),
        dir: Some(out_dir.to_string_lossy().into_owned()),
        platform: Some(Platform::Browser),
        format: Some(OutputFormat::Esm),
        code_splitting: Some(code_splitting),
        resolve: Some(rolldown::ResolveOptions {
            alias: Some(vec![(
                "@microsoft/webui-framework/lazy.js".to_string(),
                vec![Some(stub.to_string_lossy().into_owned())],
            )]),
            ..Default::default()
        }),
        ..Default::default()
    };
    let mut bundler = Bundler::new(options).expect("rolldown bundler");
    let output = bundler.generate().await.expect("rolldown generate");
    output
        .assets
        .into_iter()
        .filter_map(|asset| match asset {
            Output::Chunk(chunk) => Some((*chunk).clone()),
            Output::Asset(_) => None,
        })
        .collect()
}

/// Find the set of chunks (plus their transitive static imports) needed to load
/// all given component tags.
fn chunks_for_tags(
    chunks: &[OutputChunk],
    tags: &[String],
    file_by_tag: &BTreeMap<String, String>,
) -> BTreeSet<String> {
    let by_name: BTreeMap<&str, &OutputChunk> =
        chunks.iter().map(|c| (c.filename.as_str(), c)).collect();
    let mut result = BTreeSet::new();
    let mut pending = Vec::new();
    for tag in tags {
        let target_file = &file_by_tag[tag];
        for chunk in chunks {
            if chunk
                .modules
                .keys
                .iter()
                .any(|id| normalize_id(id.as_str()) == *target_file)
                && result.insert(chunk.filename.to_string())
            {
                pending.push(chunk.filename.as_str());
            }
        }
    }
    while let Some(name) = pending.pop() {
        if let Some(chunk) = by_name.get(name) {
            for static_import in &chunk.imports {
                if result.insert(static_import.to_string()) {
                    pending.push(static_import.as_str());
                }
            }
        }
    }
    result
}

#[tokio::test]
async fn rolldown_chunk_grouping_cuts_route_chunks_and_isolates_lazy_regions() {
    let (temp, chats_tags, settings_tags, contacts_tags, lazy_tags) = create_multi_route_fixture();
    let root = temp.path();

    let prepared = prepare_build(BuildOptions {
        app_dir: root.join("src"),
        plugin: Some(Plugin::WebUI),
        modules_out: Some(root.join(".webui")),
        ..BuildOptions::default()
    })
    .expect("prepare_build");
    prepared.write_modules().expect("write_modules");

    let groups = prepared.chunk_groups().to_vec();
    let file_by_tag: BTreeMap<String, String> = groups
        .iter()
        .flat_map(|g| g.components.iter())
        .filter_map(|c| c.file.as_deref().map(|f| (c.tag.clone(), normalize_id(f))))
        .collect();

    let before_chunks = run_rolldown(
        root,
        &PathBuf::from("dist-before"),
        CodeSplittingMode::Bool(true),
    )
    .await;
    let after_chunks = run_rolldown(
        root,
        &PathBuf::from("dist-after"),
        CodeSplittingMode::Advanced(rolldown_groups_from_manifest(&groups)),
    )
    .await;

    let startup_chunks = |chunks: &[OutputChunk]| -> BTreeSet<String> {
        let by_name: BTreeMap<&str, &OutputChunk> =
            chunks.iter().map(|c| (c.filename.as_str(), c)).collect();
        let mut loaded = BTreeSet::new();
        let mut pending = Vec::new();
        for chunk in chunks {
            if chunk.is_entry && loaded.insert(chunk.filename.to_string()) {
                pending.push(chunk.filename.as_str());
            }
        }
        while let Some(name) = pending.pop() {
            if let Some(chunk) = by_name.get(name) {
                for dep in &chunk.imports {
                    if loaded.insert(dep.to_string()) {
                        pending.push(dep.as_str());
                    }
                }
            }
        }
        loaded
    };
    let before_startup = startup_chunks(&before_chunks);
    let after_startup = startup_chunks(&after_chunks);
    let new_chunks = |needed: &BTreeSet<String>, startup: &BTreeSet<String>| -> BTreeSet<String> {
        needed.difference(startup).cloned().collect()
    };

    let before_total = before_chunks.len();
    let after_total = after_chunks.len();
    let before_chats = new_chunks(
        &chunks_for_tags(&before_chunks, &chats_tags, &file_by_tag),
        &before_startup,
    );
    let after_chats = new_chunks(
        &chunks_for_tags(&after_chunks, &chats_tags, &file_by_tag),
        &after_startup,
    );
    let before_settings = new_chunks(
        &chunks_for_tags(&before_chunks, &settings_tags, &file_by_tag),
        &before_startup,
    );
    let after_settings = new_chunks(
        &chunks_for_tags(&after_chunks, &settings_tags, &file_by_tag),
        &after_startup,
    );
    let before_contacts = new_chunks(
        &chunks_for_tags(&before_chunks, &contacts_tags, &file_by_tag),
        &before_startup,
    );
    let after_contacts = new_chunks(
        &chunks_for_tags(&after_chunks, &contacts_tags, &file_by_tag),
        &after_startup,
    );
    let emoji_region_tags: Vec<String> = ["emoji-picker", "emoji-grid", "emoji-tabs"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let before_emoji = new_chunks(
        &chunks_for_tags(&before_chunks, &emoji_region_tags, &file_by_tag),
        &before_startup,
    );
    let after_emoji = new_chunks(
        &chunks_for_tags(&after_chunks, &emoji_region_tags, &file_by_tag),
        &after_startup,
    );

    let before_emoji_after_chats: BTreeSet<String> =
        before_emoji.difference(&before_chats).cloned().collect();
    let after_emoji_after_chats: BTreeSet<String> =
        after_emoji.difference(&after_chats).cloned().collect();
    let after_contacts_after_chats: BTreeSet<String> =
        after_contacts.difference(&after_chats).cloned().collect();

    eprintln!(
        "ROLLDOWN METRICS: total {before_total} -> {after_total} | startup {} -> {} | /chats cold {} -> {} | /settings cold {} -> {} | /contacts cold {} -> {} (after /chats: {}) | emoji-pack after /chats {} -> {}",
        before_startup.len(),
        after_startup.len(),
        before_chats.len(),
        after_chats.len(),
        before_settings.len(),
        after_settings.len(),
        before_contacts.len(),
        after_contacts.len(),
        after_contacts_after_chats.len(),
        before_emoji_after_chats.len(),
        after_emoji_after_chats.len(),
    );

    // 1. Massive reduction in cold JS chunk counts on every route and total build.
    //    With `shared/runtime.ts` shared between startup (`app-shell`) and lazy
    //    `emoji-picker`, default splitting emits 36 chunks (2 at startup), while
    //    WebUI chunk grouping emits 10 chunks (1 at startup) with zero lazy leak.
    assert_eq!(before_total, 36, "expected 36 ungrouped chunks");
    assert_eq!(after_total, 10, "expected 10 grouped chunks");
    assert_eq!(before_startup.len(), 2);
    assert_eq!(
        after_startup.len(),
        1,
        "entry components and shared startup helper must stay in index.js"
    );

    // Cold /chats: 13 individual component chunks -> route-chats + shared-0 (+ 1 shared rolldown-runtime).
    assert_eq!(before_chats.len(), 13);
    assert_eq!(
        after_chats.len(),
        3,
        "expected /chats cold fetch to be route-chats + shared-0 + rolldown-runtime: {after_chats:?}"
    );
    assert!(after_chats
        .iter()
        .any(|c| c.starts_with("webui-route-chats-")));
    assert!(after_chats.iter().any(|c| c.starts_with("webui-shared-0-")));

    // Cold /settings: 7 -> route-settings (+ 1 shared rolldown-runtime).
    assert_eq!(before_settings.len(), 7);
    assert_eq!(
        after_settings.len(),
        2,
        "expected /settings cold fetch to be route-settings + rolldown-runtime: {after_settings:?}"
    );
    assert!(after_settings
        .iter()
        .any(|c| c.starts_with("webui-route-settings-")));

    // Cold /contacts: 8 -> route-contacts + shared-0 (+ rolldown-runtime);
    // navigating from /chats -> /contacts fetches only 1 new chunk (route-contacts)!
    assert_eq!(before_contacts.len(), 8);
    assert_eq!(after_contacts.len(), 3, "{after_contacts:?}");
    assert_eq!(
        after_contacts_after_chats.len(),
        1,
        "expected /chats -> /contacts to reuse shared-0 and fetch only route-contacts: {after_contacts_after_chats:?}"
    );

    // Opening the emoji <if lazy> pack from /chats: 3 separate lazy chunks -> 1 coalesced lazy chunk.
    assert_eq!(before_emoji_after_chats.len(), 3);
    assert_eq!(
        after_emoji_after_chats.len(),
        1,
        "expected 1 coalesced emoji lazy chunk: {after_emoji_after_chats:?}"
    );
    assert!(after_emoji_after_chats
        .iter()
        .all(|c| c.starts_with("webui-lazy-chats-page-0-")));

    // 2. Strict <if lazy> isolation proof:
    //    - No lazy-only module appears in entry or any route/shared chunk.
    //    - No eager/route/shared chunk statically imports any lazy chunk.
    let lazy_file_set: HashSet<&str> = lazy_tags
        .iter()
        .map(|tag| file_by_tag[tag].as_str())
        .collect();
    let eager_chunks: Vec<&OutputChunk> = after_chunks
        .iter()
        .filter(|c| !c.filename.starts_with("webui-lazy-"))
        .collect();
    for chunk in &eager_chunks {
        for module_id in &chunk.modules.keys {
            let norm = normalize_id(module_id.as_str());
            assert!(
                !lazy_file_set.contains(norm.as_str()),
                "LAZY LEAK: eager/route chunk '{}' contains lazy-only module '{}'",
                chunk.filename,
                norm
            );
        }
        for static_dep in &chunk.imports {
            assert!(
                !static_dep.starts_with("webui-lazy-"),
                "LAZY LEAK: eager/route chunk '{}' statically imports lazy chunk '{}'",
                chunk.filename,
                static_dep
            );
        }
    }

    // 3. Shared startup helper (`src/shared/runtime.ts`) imported by both `app-shell`
    //    and lazy `emoji-picker` must stay out of `webui-lazy-*` so startup never
    //    depends on any lazy chunk.
    let runtime_norm = normalize_id(
        &fs::canonicalize(root.join("src/shared/runtime.ts"))
            .expect("canonical runtime")
            .to_string_lossy(),
    );
    for chunk in after_chunks
        .iter()
        .filter(|c| c.filename.starts_with("webui-lazy-"))
    {
        assert!(
            !chunk
                .modules
                .keys
                .iter()
                .any(|id| normalize_id(id.as_str()) == runtime_norm),
            "LAZY MERGE LEAK: startup helper '{}' was pulled into lazy chunk '{}'",
            runtime_norm,
            chunk.filename
        );
    }

    // 4. Lazy-shared (`lazy-tooltip`) sits in its own isolated `webui-lazy-shared-0` chunk.
    let lazy_chunk_names: Vec<&str> = after_chunks
        .iter()
        .filter(|c| c.filename.starts_with("webui-lazy-"))
        .map(|c| c.filename.as_str())
        .collect();
    assert_eq!(
        lazy_chunk_names.len(),
        4,
        "expected 4 isolated lazy chunks (chats-0, chats-1, settings-0, lazy-shared-0): {lazy_chunk_names:?}"
    );

    let result = prepared.finish(Vec::new()).expect("finish");
    assert!(
        result
            .warnings
            .iter()
            .all(|w| w.error_code() != Some(webui::LAZY_STATIC_IMPORT_DEFEAT)),
        "clean fixture must emit zero lazy-static-import-defeat warnings: {:?}",
        result.warnings
    );
}
