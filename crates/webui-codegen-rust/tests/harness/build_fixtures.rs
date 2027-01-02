// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Build script that compiles real WebUI fixture apps into `protocol.bin` files
//! and generates AOT Rust SSR modules into `OUT_DIR` via `webui_codegen_rust`.

use std::env;
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};

use webui::{build, BuildOptions, CssStrategy, DomStrategy, Plugin};
use webui_codegen_rust::{Codegen, CodegenPlugin};

struct FixtureSpec<'a> {
    name: &'a str,
    files: &'a [(&'a str, &'a str)],
    css: CssStrategy,
    dom: DomStrategy,
    css_bundle: bool,
    asset_base: &'a str,
    plugin: CodegenPlugin,
    also_plain: bool,
}

fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo:rerun-if-changed={}", file!());
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").ok_or("OUT_DIR is not set")?);
    let fixtures_root = out_dir.join("fixture_src");

    for spec in fixture_specs() {
        compile_fixture(&out_dir, &fixtures_root, &spec)?;
    }

    Ok(())
}

fn compile_fixture(
    out_dir: &Path,
    fixtures_root: &Path,
    spec: &FixtureSpec<'_>,
) -> Result<(), Box<dyn Error>> {
    let app_dir = fixtures_root.join(spec.name);
    if app_dir.exists() {
        fs::remove_dir_all(&app_dir)?;
    }
    fs::create_dir_all(&app_dir)?;

    for (rel_path, content) in spec.files {
        let full_path = app_dir.join(rel_path);
        if let Some(parent) = full_path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(full_path, content)?;
    }

    let result = build(BuildOptions {
        app_dir,
        entry: "index.html".to_owned(),
        css: spec.css,
        dom: spec.dom,
        css_bundle: spec.css_bundle,
        plugin: (spec.plugin == CodegenPlugin::WebUI).then_some(Plugin::WebUI),
        asset_base: (!spec.asset_base.is_empty()).then(|| spec.asset_base.to_owned()),
        ..BuildOptions::default()
    })?;

    let proto_bytes = if spec.name == "plain_subfrags" {
        let mut proto = result.protocol;
        proto.style_closures.clear();
        proto.to_bytes()?
    } else if spec.name == "route_content_in_loop" {
        // Relocate the component's parsed `<route>` (with `content_fragment_id`) into the
        // enclosing `<for>` body so both enclosing component props and enclosing `<for>` loop
        // bindings are exercised across interpreter and AOT SSR + partial lazy discovery.
        let mut proto = result.protocol;
        let for_key = proto
            .fragments
            .keys()
            .find(|k| k.starts_with("for-"))
            .cloned()
            .ok_or("missing for-* fragment in route_content_in_loop")?;
        let host_frags = proto
            .fragments
            .get_mut("scoped-loop-host")
            .ok_or("missing scoped-loop-host")?;
        let route_pos = host_frags
            .fragments
            .iter()
            .position(|f| format!("{f:?}").contains("Some(Route("))
            .ok_or("missing Route fragment in scoped-loop-host")?;
        let route_frag = host_frags.fragments.remove(route_pos);
        proto
            .fragments
            .get_mut(&for_key)
            .ok_or("missing for-* target")?
            .fragments
            .push(route_frag);
        proto.to_bytes()?
    } else {
        result.protocol_bytes
    };

    let proto_path = out_dir.join(format!("{}.protocol.bin", spec.name));
    fs::write(&proto_path, &proto_bytes)?;

    let mut codegen = Codegen::from_protocol_file(&proto_path)?
        .with_plugin(spec.plugin)
        .emit_rerun_if_changed(false);
    if spec.name == "todo_100" {
        codegen = codegen.with_state_type("crate::TodoPageState");
    } else if spec.name == "shared_repeat_props" {
        codegen = codegen.with_state_type("crate::SharedRepeatPageState");
    } else if spec.name == "control_flow" {
        codegen = codegen.with_state_type("crate::ControlFlowTypedState");
    } else if spec.name == "i18n_messages" {
        codegen = codegen.with_state_type("crate::I18nPageState");
        let manifest = result
            .i18n_manifest
            .as_ref()
            .ok_or("expected i18n_manifest for i18n_messages fixture")?;
        let catalog = serde_json::json!({
            "app.title": "Downloads & <Files>",
            "app.greeting": "Hello {name}!",
            "app.files": {
                "=0": "No files",
                "one": "{count} file",
                "other": "{count} files"
            },
            "actions.remove": "Remove",
            "downloads.remove": "Remove \"{name}\"",
            "results.summary": {
                "=0": "No results for \"{query}\"",
                "one": "{count} result for \"{query}\"",
                "other": "{count} results for \"{query}\""
            },
            "badge.prefix": "Item",
            "card.meta": "By {author} ({label})",
            "lazy.body": "Lazy localized content",
            "stream.footer": "Streamed & localized"
        });
        let compiled = webui::compile_locale(manifest, "en", &catalog)?;
        let server_pack = compiled
            .get("server")
            .ok_or("compiled locale missing server pack")?;
        fs::write(
            out_dir.join("i18n_messages.server_pack.json"),
            serde_json::to_string(server_pack)?,
        )?;
    }
    codegen.generate_to_out_dir(&format!("{}_aot.rs", spec.name))?;

    if spec.also_plain {
        let mut plain_codegen = Codegen::from_protocol_file(&proto_path)?
            .with_plugin(CodegenPlugin::None)
            .emit_rerun_if_changed(false);
        if spec.name == "todo_100" {
            plain_codegen = plain_codegen.with_state_type("crate::TodoPageState");
        }
        plain_codegen.generate_to_out_dir(&format!("{}_plain_aot.rs", spec.name))?;
    }

    Ok(())
}

fn fixture_specs() -> Vec<FixtureSpec<'static>> {
    vec![
        // 1. Escaping & XSS edge cases
        FixtureSpec {
            name: "escaping",
            css: CssStrategy::Style,
            dom: DomStrategy::Light,
            css_bundle: false,
            asset_base: "",
            plugin: CodegenPlugin::WebUI,
            also_plain: true,
            files: &[
                (
                    "index.html",
                    r#"<!DOCTYPE html>
<html>
<head>
  <title>{{title}}</title>
  <style>:root { --accent: {{rawTextColor}}; }</style>
</head>
<body>
  <main data-escaped="{{xss}}" class="box {{kind}} n-{{zero}} b-{{flag}} null-{{nullable}}">
    <p>{{xss}}</p>
    <div class="raw">{{{trustedHtml}}}</div>
    <input type="text" value="{{multilineCr}}" placeholder="{{emptyStr}}" data-zero="{{zero}}" data-false="{{flag}}" data-null="{{nullable}}" data-missing="{{missing}}">
    <x-safe-panel label="{{unicode}}"></x-safe-panel>
  </main>
</body>
</html>"#,
                ),
                (
                    "x-safe-panel/x-safe-panel.html",
                    r#"<template><section class="panel"><h3>{{label}}</h3></section></template>"#,
                ),
                (
                    "x-safe-panel/x-safe-panel.css",
                    r#".panel::after { content: "</style><script>alert(1)</script>"; color: red; }"#,
                ),
            ],
        },
        // 2. Control flow: <if>/<else>, compound expressions, comparisons, nested <for>, shadowing, .length
        FixtureSpec {
            name: "control_flow",
            css: CssStrategy::Link,
            dom: DomStrategy::Light,
            css_bundle: false,
            asset_base: "",
            plugin: CodegenPlugin::WebUI,
            also_plain: true,
            files: &[(
                "index.html",
                r#"<!DOCTYPE html>
<html>
<head><title>Control Flow</title></head>
<body>
  <if condition="isAdmin && isActive">
    <p id="admin">Admin Active</p>
  </if>
  <if condition="isGuest || isViewer">
    <p id="limited">Limited</p>
  </if>
  <if condition="!isLocked">
    <p id="unlocked">Unlocked</p>
  </if>
  <if condition="!missingFlag">
    <p id="missing-negated">Missing Flag Negated</p>
  </if>
  <if condition="missingPred == 1">
    <p id="bad-pred">Should not render</p>
  </if>
  <else>
    <p id="else-branch">Else branch rendered</p>
  </else>
  <if condition="isAdmin">
    <p id="admin-if">Admin branch</p>
  </if>
  <else>
    <p id="admin-else">Non-admin branch</p>
  </else>
  <if condition="missingPred != 1">
    <p id="missing-ne">Missing ne stays false</p>
  </if>
  <if condition="count > 5">
    <p id="gt">GT5</p>
  </if>
  <if condition="count >= 10">
    <p id="ge">GE10</p>
  </if>
  <if condition="status == 'active'">
    <p id="status">ACTIVE</p>
  </if>
  <if condition="score == targetScore">
    <p id="eq-path">EQUAL</p>
  </if>
  <if condition="maxU64 == 18446744073709551615">
    <p id="u64-max">U64_MAX</p>
  </if>
  <if condition="maxU64 == 18446744073709551616.0">
    <p id="u64-pow64-wrong">WRONG_POW64</p>
  </if>
  <if condition="maxU64 != 18446744073709551614">
    <p id="u64-ne">U64_NE</p>
  </if>
  <if condition="aboveI64 == 9223372036854775809">
    <p id="above-i64">ABOVE_I64</p>
  </if>
  <if condition="pow63 == 9223372036854775809">
    <p id="pow63-wrong">WRONG_POW63</p>
  </if>
  <if condition="maxU64 <= 18446744073709551615">
    <p id="u64-le">U64_LE</p>
  </if>
  <if condition="maxU64 < 18446744073709551615">
    <p id="u64-lt-wrong">WRONG_U64_LT</p>
  </if>
  <if condition="groups.length > 0">
    <p id="len">Groups: {{groups.length}} TitleLen: {{title.length}}</p>
  </if>
  <div class="groups">
    <for each="group in groups">
      <section data-group="{{group.name}}">
        <h2>{{group.name}} ({{group.items.length}})</h2>
        <ul>
          <for each="item in group.items">
            <li ?data-hot="item.priority >= 2" data-fallback="{{item.missingOnItem}}">{{group.name}}: {{item.label}}</li>
          </for>
        </ul>
      </section>
    </for>
  </div>
  <div class="missing-list">
    <for each="x in missingCollection"><span>{{x}}</span></for>
  </div>
</body>
</html>"#,
            )],
        },
        // 3. Mixed Light + DSD Shadow DOM, Style strategy, inline CSS dedup, css: null harvesting
        FixtureSpec {
            name: "dom_css_style",
            css: CssStrategy::Style,
            dom: DomStrategy::Shadow,
            css_bundle: false,
            asset_base: "",
            plugin: CodegenPlugin::WebUI,
            also_plain: true,
            files: &[
                (
                    "index.html",
                    r#"<!DOCTYPE html>
<html>
<head><title>Style Strategy</title></head>
<body>
  <x-light-header heading="{{heading}}"></x-light-header>
  <x-light-header heading="{{subHeading}}"></x-light-header>
  <for each="card in cards">
    <x-shadow-card title="{{card.title}}" body="{{card.body}}"></x-shadow-card>
  </for>
</body>
</html>"#,
                ),
                (
                    "x-light-header/x-light-header.html",
                    r#"<template><header class="lh"><h1>{{heading}}</h1></header></template>"#,
                ),
                (
                    "x-light-header/x-light-header.css",
                    r#".lh { padding: 8px; border-bottom: 1px solid #ccc; }"#,
                ),
                (
                    "x-shadow-card/x-shadow-card.html",
                    r#"<article class="card"><h2>{{title}}</h2><p>{{body}}</p><x-light-tag text="{{title}}"></x-light-tag></article>"#,
                ),
                (
                    "x-shadow-card/x-shadow-card.css",
                    r#":host { display: block; } .card { border: 1px solid #ddd; }"#,
                ),
                (
                    "x-light-tag/x-light-tag.html",
                    r#"<template><span class="tag">{{text}}</span></template>"#,
                ),
                (
                    "x-light-tag/x-light-tag.css",
                    r#".tag { font-size: 12px; color: #555; }"#,
                ),
            ],
        },
        // 4. Link CSS strategy with asset_base, Shadow preloads, and bundled CSS chunks
        FixtureSpec {
            name: "dom_css_link",
            css: CssStrategy::Link,
            dom: DomStrategy::Shadow,
            css_bundle: true,
            asset_base: "/static/",
            plugin: CodegenPlugin::WebUI,
            also_plain: false,
            files: &[
                (
                    "index.html",
                    r#"<!DOCTYPE html>
<html>
<head><title>Link Strategy</title></head>
<body>
  <x-light-banner text="{{banner}}"></x-light-banner>
  <x-shadow-box title="{{boxTitle}}"></x-shadow-box>
</body>
</html>"#,
                ),
                (
                    "x-light-banner/x-light-banner.html",
                    r#"<template><div class="banner">{{text}}</div></template>"#,
                ),
                (
                    "x-light-banner/x-light-banner.css",
                    r#".banner { background: #eef; }"#,
                ),
                (
                    "x-shadow-box/x-shadow-box.html",
                    r#"<div class="box"><h3>{{title}}</h3></div>"#,
                ),
                (
                    "x-shadow-box/x-shadow-box.css",
                    r#".box { padding: 12px; }"#,
                ),
            ],
        },
        // 5. Module CSS strategy with deduped importmaps + unrendered reachable component importmaps
        FixtureSpec {
            name: "dom_css_module",
            css: CssStrategy::Module,
            dom: DomStrategy::Shadow,
            css_bundle: false,
            asset_base: "",
            plugin: CodegenPlugin::WebUI,
            also_plain: false,
            files: &[
                (
                    "index.html",
                    r#"<!DOCTYPE html>
<html>
<head><title>Module Strategy</title></head>
<body>
  <x-mod-item label="{{first}}"></x-mod-item>
  <x-mod-item label="{{second}}"></x-mod-item>
  <if condition="showExtra">
    <x-mod-extra note="{{note}}"></x-mod-extra>
  </if>
</body>
</html>"#,
                ),
                (
                    "x-mod-item/x-mod-item.html",
                    r#"<div class="mitem">{{label}}</div>"#,
                ),
                ("x-mod-item/x-mod-item.css", r#".mitem { color: navy; }"#),
                (
                    "x-mod-extra/x-mod-extra.html",
                    r#"<aside class="mextra">{{note}}</aside>"#,
                ),
                (
                    "x-mod-extra/x-mod-extra.css",
                    r#".mextra { color: green; }"#,
                ),
            ],
        },
        // 6. Shadowed-absent host attributes (PR #750), attr_skip, complex :props, irregular camelCase, mixed template props
        FixtureSpec {
            name: "host_attrs",
            css: CssStrategy::Style,
            dom: DomStrategy::Light,
            css_bundle: false,
            asset_base: "",
            plugin: CodegenPlugin::WebUI,
            also_plain: false,
            files: &[
                (
                    "index.html",
                    r#"<!DOCTYPE html>
<html>
<head><title>Host Attrs</title></head>
<body>
  <x-attr-receiver
    class="host-cls"
    style="color:red"
    role="region"
    data-track="1"
    aria-label="panel"
    href="{{missingHref}}"
    :items="{{missingItems}}"
    nullable-prop="{{nullVal}}"
    static-prop="fixed&amp;val"
    mixed-prop="prefix-{{tag}}-suffix"
    readonly="{{isReadOnly}}"
    tabindex="{{tabIdx}}"
    ?disabled="isDisabled"
  ></x-attr-receiver>
  <x-attr-receiver
    href="{{presentHref}}"
    :items="{{presentItems}}"
  ></x-attr-receiver>
</body>
</html>"#,
                ),
                (
                    "x-attr-receiver/x-attr-receiver.html",
                    r#"<template>
<div class="recv">
  <a href="{{href}}">{{href}}</a>
  <span class="null-prop">{{nullableProp}}</span>
  <span class="static-prop">{{staticProp}}</span>
  <span class="mixed-prop">{{mixedProp}}</span>
  <span class="irregular">{{readOnly}}|{{tabIndex}}</span>
  <if condition="disabled"><span class="dis">DISABLED</span></if>
  <if condition="items.length">
    <ul><for each="it in items"><li>{{it}}</li></for></ul>
  </if>
</div>
</template>"#,
                ),
            ],
        },
        // 7. Multi-level routing, <outlet />, specificity, keep-alive, pending/error, cache-tags, partials, MPA
        FixtureSpec {
            name: "routing",
            css: CssStrategy::Link,
            dom: DomStrategy::Light,
            css_bundle: false,
            asset_base: "",
            plugin: CodegenPlugin::WebUI,
            also_plain: false,
            files: &[
                (
                    "index.html",
                    r#"<!DOCTYPE html>
<html>
<head><title>{{appTitle}}</title></head>
<body>
  <nav>App Nav</nav>
  <route path="/" component="r-home" exact></route>
  <route path="/contacts" component="r-contacts" keep-alive cache-tags="contacts">
    <route path="./add" component="r-contact-add" exact></route>
    <route path="./:id" component="r-contact-detail" pending="r-loading" error="r-error" cache-tags="contact:{id}" invalidates="contacts,contact:{id}"></route>
  </route>
</body>
</html>"#,
                ),
                (
                    "r-home/r-home.html",
                    r#"<template><section class="home"><h1>{{welcome}}</h1></section></template>"#,
                ),
                ("r-home/r-home.css", r#".home { margin: 0; }"#),
                (
                    "r-contacts/r-contacts.html",
                    r#"<template><div class="contacts"><h2>Contacts</h2><outlet /></div></template>"#,
                ),
                (
                    "r-contacts/r-contacts.css",
                    r#".contacts { display: flex; }"#,
                ),
                (
                    "r-contact-add/r-contact-add.html",
                    r#"<template><form class="add-form"><label>{{formTitle}}</label></form></template>"#,
                ),
                (
                    "r-contact-add/r-contact-add.css",
                    r#".add-form { gap: 8px; }"#,
                ),
                (
                    "r-contact-detail/r-contact-detail.html",
                    r#"<template><article class="detail"><h3>{{contactName}}</h3></article></template>"#,
                ),
                (
                    "r-contact-detail/r-contact-detail.css",
                    r#".detail { padding: 16px; }"#,
                ),
                (
                    "r-loading/r-loading.html",
                    r#"<template><div class="loading">Loading...</div></template>"#,
                ),
                (
                    "r-error/r-error.html",
                    r#"<template><div class="error">Error</div></template>"#,
                ),
            ],
        },
        // 8. Lazy conditional body (<if lazy>)
        FixtureSpec {
            name: "lazy_if",
            css: CssStrategy::Style,
            dom: DomStrategy::Light,
            css_bundle: false,
            asset_base: "",
            plugin: CodegenPlugin::WebUI,
            also_plain: false,
            files: &[
                (
                    "index.html",
                    r#"<!DOCTYPE html>
<html>
<head><title>Lazy If</title></head>
<body>
  <main>
    <h1>{{title}}</h1>
    <if condition="showDetails" lazy>
      <x-lazy-panel detail="{{detail}}"></x-lazy-panel>
    </if>
  </main>
</body>
</html>"#,
                ),
                (
                    "x-lazy-panel/x-lazy-panel.html",
                    r#"<template><div class="lazy-panel">{{detail}}</div></template>"#,
                ),
                (
                    "x-lazy-panel/x-lazy-panel.css",
                    r#".lazy-panel { background: #fafafa; }"#,
                ),
            ],
        },
        // 9. Streaming <boundary> parity
        FixtureSpec {
            name: "streaming",
            css: CssStrategy::Style,
            dom: DomStrategy::Light,
            css_bundle: false,
            asset_base: "",
            plugin: CodegenPlugin::WebUI,
            also_plain: false,
            files: &[
                (
                    "index.html",
                    r#"<!DOCTYPE html>
<html>
<head><title>{{title}}</title></head>
<body>
  <header>{{header}}</header>
  <boundary name="feed">
    <x-feed-box summary="{{summary}}"></x-feed-box>
  </boundary>
</body>
</html>"#,
                ),
                (
                    "x-feed-box/x-feed-box.html",
                    r#"<template><section class="feed"><p>{{summary}}</p></section></template>"#,
                ),
                ("x-feed-box/x-feed-box.css", r#".feed { padding: 4px; }"#),
            ],
        },
        // 10. Realistic 100-item x 24-field nested component todo SSR workload (parity + ABBA benchmark)
        FixtureSpec {
            name: "todo_100",
            css: CssStrategy::Style,
            dom: DomStrategy::Shadow,
            css_bundle: false,
            asset_base: "",
            plugin: CodegenPlugin::WebUI,
            also_plain: true,
            files: &[
                (
                    "index.html",
                    r#"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <title>{{pageTitle}}</title>
</head>
<body>
  <header class="app-header" data-workspace="{{workspaceSlug}}">
    <h1>{{workspaceName}}</h1>
    <div class="user-info">
      <span class="user-name">{{activeUser.name}}</span>
      <span class="user-role">{{activeUser.role}}</span>
      <span class="user-team">{{activeUser.team}}</span>
    </div>
    <div class="summary-stats">
      <span class="stat-total">{{items.length}}</span>
      <span class="stat-open">{{openCount}}</span>
      <span class="stat-done">{{doneCount}}</span>
      <span class="stat-sprint">{{sprintName}}</span>
    </div>
  </header>
  <main class="todo-board" ?data-compact="compactMode">
    <section class="todo-list">
      <for each="item in items">
        <todo-row
          class="todo-item-host"
          data-id="{{item.id}}"
          item-id="{{item.id}}"
          code="{{item.code}}"
          title="{{item.title}}"
          summary="{{item.summary}}"
          assignee="{{item.assignee}}"
          assignee-email="{{item.assigneeEmail}}"
          assignee-avatar="{{item.assigneeAvatar}}"
          status="{{item.status}}"
          priority="{{item.priority}}"
          category="{{item.category}}"
          project="{{item.project}}"
          milestone="{{item.milestone}}"
          due-date="{{item.dueDate}}"
          created-at="{{item.createdAt}}"
          updated-at="{{item.updatedAt}}"
          estimate-hours="{{item.estimateHours}}"
          logged-hours="{{item.loggedHours}}"
          comments-count="{{item.commentsCount}}"
          attachments-count="{{item.attachmentsCount}}"
          subtasks-done="{{item.subtasksDone}}"
          subtasks-total="{{item.subtasksTotal}}"
          ?completed="item.completed"
          ?starred="item.starred"
          :tags="{{item.tags}}"
          :meta="{{item.meta}}"
        ></todo-row>
      </for>
    </section>
  </main>
</body>
</html>"#,
                ),
                (
                    "todo-row/todo-row.html",
                    r#"<article class="row" ?data-completed="completed" ?data-starred="starred" data-priority="{{priority}}" data-status="{{status}}">
  <div class="row-head">
    <span class="code">{{code}}</span>
    <a class="title" href="/tasks/{{itemId}}">{{title}}</a>
    <todo-badge label="{{status}}" tone="{{priority}}"></todo-badge>
    <if condition="starred"><span class="star" aria-label="starred">★</span></if>
  </div>
  <p class="summary">{{summary}}</p>
  <div class="row-meta">
    <span class="assignee" title="{{assigneeEmail}}">{{assignee}} ({{assigneeAvatar}})</span>
    <span class="project">{{project}} / {{category}} / {{milestone}}</span>
    <span class="dates">Due {{dueDate}} · Created {{createdAt}} · Updated {{updatedAt}}</span>
    <span class="hours">{{loggedHours}}/{{estimateHours}}h</span>
    <span class="counts">Comments: {{commentsCount}} · Files: {{attachmentsCount}} · Subtasks: {{subtasksDone}}/{{subtasksTotal}}</span>
    <span class="env">{{meta.region}} · {{meta.source}}</span>
  </div>
  <if condition="tags.length > 0">
    <ul class="tags">
      <for each="tag in tags">
        <li class="tag-pill">{{tag}}</li>
      </for>
    </ul>
  </if>
</article>"#,
                ),
                (
                    "todo-row/todo-row.css",
                    r#":host { display: block; } .row { padding: 8px 12px; border-bottom: 1px solid #e5e7eb; } .tags { display: flex; gap: 4px; list-style: none; padding: 0; }"#,
                ),
                (
                    "todo-badge/todo-badge.html",
                    r#"<template><span class="badge badge-{{tone}}">{{label}}</span></template>"#,
                ),
                (
                    "todo-badge/todo-badge.css",
                    r#".badge { display: inline-block; padding: 2px 6px; border-radius: 4px; font-size: 12px; }"#,
                ),
            ],
        },
        // 11. Route-free, lazy-free `tri-check` producing `hydration_reads` (:indeterminate)
        FixtureSpec {
            name: "tri_check",
            css: CssStrategy::Style,
            dom: DomStrategy::Light,
            css_bundle: false,
            asset_base: "",
            plugin: CodegenPlugin::WebUI,
            also_plain: false,
            files: &[
                (
                    "index.html",
                    r#"<!DOCTYPE html>
<html>
<head><title>Tri Check</title></head>
<body><tri-check></tri-check></body>
</html>"#,
                ),
                (
                    "tri-check/tri-check.html",
                    r#"<template><input type="checkbox" :checked="{{done}}" :indeterminate="{{mixed}}" /><p>{{serverLabel}}</p></template>"#,
                ),
                (
                    "tri-check/tri-check.ts",
                    r#"import { WebUIElement } from '@microsoft/webui-framework';
class TriCheck extends WebUIElement {}
TriCheck.define('tri-check');"#,
                ),
            ],
        },
        // 12. Routed `tri-check` verifying dynamic bootstrap AND `render_partial` narrow `hydration_reads`
        FixtureSpec {
            name: "tri_check_routed",
            css: CssStrategy::Link,
            dom: DomStrategy::Light,
            css_bundle: false,
            asset_base: "",
            plugin: CodegenPlugin::WebUI,
            also_plain: false,
            files: &[
                (
                    "index.html",
                    r#"<!DOCTYPE html>
<html>
<head><title>Routed Tri Check</title></head>
<body>
  <route path="/check" component="tri-check" exact></route>
</body>
</html>"#,
                ),
                (
                    "tri-check/tri-check.html",
                    r#"<template><input type="checkbox" :checked="{{done}}" :indeterminate="{{mixed}}" /><p>{{serverLabel}}</p></template>"#,
                ),
                (
                    "tri-check/tri-check.ts",
                    r#"import { WebUIElement } from '@microsoft/webui-framework';
class TriCheck extends WebUIElement {}
TriCheck.define('tri-check');"#,
                ),
            ],
        },
        // 13. Matched route direct `<boundary>` (`content_fragment_id`) containing a template-bearing component only reachable there
        FixtureSpec {
            name: "route_boundary_content",
            css: CssStrategy::Style,
            dom: DomStrategy::Light,
            css_bundle: false,
            asset_base: "",
            plugin: CodegenPlugin::WebUI,
            also_plain: false,
            files: &[
                (
                    "index.html",
                    r#"<!DOCTYPE html>
<html>
<head><title>Route Boundary</title></head>
<body>
  <route path="/feed" component="rb-shell" exact>
    <boundary name="inline-feed">
      <rb-only-in-boundary msg="{{msg}}"></rb-only-in-boundary>
    </boundary>
  </route>
</body>
</html>"#,
                ),
                (
                    "rb-shell/rb-shell.html",
                    r#"<template><section class="shell"><h1>{{heading}}</h1></section></template>"#,
                ),
                (
                    "rb-only-in-boundary/rb-only-in-boundary.html",
                    r#"<template><aside class="boundary-only">{{msg}}</aside></template>"#,
                ),
                (
                    "rb-only-in-boundary/rb-only-in-boundary.css",
                    r#".boundary-only { color: teal; }"#,
                ),
            ],
        },
        // 14. Shared named `<for id="...">` helper with an anonymous inner `<for>` loop (and global fallback)
        FixtureSpec {
            name: "shared_repeat_inner",
            css: CssStrategy::Style,
            dom: DomStrategy::Light,
            css_bundle: false,
            asset_base: "",
            plugin: CodegenPlugin::WebUI,
            also_plain: false,
            files: &[(
                "index.html",
                r#"<!DOCTYPE html>
<html>
<head><title>Shared Repeat Inner</title></head>
<body>
  <section class="primary">
    <for id="group-rows" each="group in primaryGroups">
      <div class="group">
        <h2>{{group.title}}</h2>
        <ul>
          <for each="entry in group.entries">
            <li data-fb="{{entry.missingOnEntry}}">{{group.title}}::{{entry.name}}</li>
          </for>
        </ul>
      </div>
    </for>
  </section>
  <section class="secondary">
    <for id="group-rows" each="group in secondaryGroups" />
  </section>
</body>
</html>"#,
            )],
        },
        // 15. Ancestor hydration_reads referencing a descendant lazy gate whose owner has no read plan of its own
        FixtureSpec {
            name: "nested_lazy_reads",
            css: CssStrategy::Style,
            dom: DomStrategy::Shadow,
            css_bundle: false,
            asset_base: "",
            plugin: CodegenPlugin::WebUI,
            also_plain: false,
            files: &[
                (
                    "index.html",
                    r#"<!DOCTYPE html>
<html>
<head><title>Nested Lazy Reads</title></head>
<body><outer-host></outer-host></body>
</html>"#,
                ),
                (
                    "outer-host/outer-host.html",
                    r#"<template shadowrootmode="open"><if condition="visible"><span>{{shared.eager}}</span><middle-box></middle-box></if></template>"#,
                ),
                (
                    "outer-host/outer-host.ts",
                    r#"import { WebUIElement, observable } from '@microsoft/webui-framework';
export class OuterHost extends WebUIElement {
  @observable visible = false;
}
OuterHost.define('outer-host');"#,
                ),
                (
                    "middle-box/middle-box.html",
                    r#"<template shadowrootmode="open"><if condition="showInner" lazy><inner-lazy></inner-lazy></if></template>"#,
                ),
                (
                    "inner-lazy/inner-lazy.html",
                    r#"<template shadowrootmode="open"><button aria-label="{{shared.lazy}}">{{lazyOnly.text}}</button></template>"#,
                ),
            ],
        },
        // 16. Partial lazy discovery pruning: SSR-only repeats skipped while lazy- and outlet-relevant errors stay intact
        FixtureSpec {
            name: "partial_lazy_pruning",
            css: CssStrategy::Style,
            dom: DomStrategy::Light,
            css_bundle: false,
            asset_base: "",
            plugin: CodegenPlugin::WebUI,
            also_plain: false,
            files: &[
                (
                    "index.html",
                    r#"<!DOCTYPE html>
<html>
<head><title>Partial Lazy Pruning</title></head>
<body>
  <ul class="ssr-only-rows"><for each="row in rows"><li>{{row.name}}</li></for></ul>
  <route path="/panel" component="lazy-route-page" exact></route>
  <route path="/nested" component="nested-shell">
    <route path="./leaf" component="leaf-lazy-page" exact></route>
  </route>
  <route path="/plain" component="plain-shell" exact></route>
</body>
</html>"#,
                ),
                (
                    "lazy-route-page/lazy-route-page.html",
                    r#"<template><section>
  <ul class="page-ssr-only"><for each="p in pageRows"><li>{{p}}</li></for></ul>
  <ul class="ssr-nested-matrix"><for each="so in ssrOuter"><for each="si in ssrInner"><li>{{si.x}}</li></for></for></ul>
  <if condition="openLazy" lazy><lazy-card></lazy-card></if>
  <for each="grp in lazyGroups">
    <if condition="grp.show" lazy><group-lazy></group-lazy></if>
  </for>
  <if condition="runNested">
    <for each="lo in lazyOuter">
      <for each="li in lazyInner">
        <if condition="li.show" lazy><group-lazy></group-lazy></if>
      </for>
    </for>
  </if>
</section></template>"#,
                ),
                (
                    "lazy-card/lazy-card.html",
                    r#"<template><article class="lazy-card"><p>{{cardTitle}}</p></article></template>"#,
                ),
                (
                    "group-lazy/group-lazy.html",
                    r#"<template><div class="group-lazy">{{groupTitle}}</div></template>"#,
                ),
                (
                    "nested-shell/nested-shell.html",
                    r#"<template><div class="shell">
  <ul class="shell-ssr-only"><for each="r in shellRows"><li>{{r}}</li></for></ul>
  <for each="slot in shellSlots"><div class="slot"><outlet /></div></for>
</div></template>"#,
                ),
                (
                    "plain-shell/plain-shell.html",
                    r#"<template><div class="plain-shell">
  <for each="ps in plainSlots"><outlet /></for>
  <nested-shell></nested-shell>
</div></template>"#,
                ),
                (
                    "leaf-lazy-page/leaf-lazy-page.html",
                    r#"<template><main><if condition="leafOpen" lazy><leaf-badge></leaf-badge></if></main></template>"#,
                ),
                (
                    "leaf-badge/leaf-badge.html",
                    r#"<template><span class="leaf-badge">{{leafLabel}}</span></template>"#,
                ),
            ],
        },
        // 17. Reused/recursive named repeat over forwarded `:items` prop with owning component props + shadowed-absent prop + lazy gate
        FixtureSpec {
            name: "shared_repeat_props",
            css: CssStrategy::Style,
            dom: DomStrategy::Light,
            css_bundle: false,
            asset_base: "",
            plugin: CodegenPlugin::WebUI,
            also_plain: false,
            files: &[
                (
                    "index.html",
                    r#"<!DOCTYPE html>
<html>
<head><title>Shared Repeat Props</title></head>
<body>
  <prop-tree :items="{{treeData}}" label="{{hostLabel}}" shadowed="{{missingHost}}"></prop-tree>
  <prop-tree :items="{{treeData}}" label="{{altLabel}}"></prop-tree>
</body>
</html>"#,
                ),
                (
                    "prop-tree/prop-tree.html",
                    r#"<template><div class="tree">
  <for id="prop-nodes" each="node in items">
    <div class="node" data-label="{{label}}" data-shadow="{{shadowed}}">
      <span>{{node.name}}</span>
      <if condition="showExtra" lazy><prop-lazy></prop-lazy></if>
      <if condition="node.children">
        <for id="prop-nodes" each="node in node.children" />
      </if>
    </div>
  </for>
</div></template>"#,
                ),
                (
                    "prop-lazy/prop-lazy.html",
                    r#"<template><em class="prop-lazy">{{lazyNote}}</em></template>"#,
                ),
            ],
        },
        // 18. Route-free template containing `<outlet />` (must compile and render empty)
        FixtureSpec {
            name: "route_free_outlet",
            css: CssStrategy::Style,
            dom: DomStrategy::Light,
            css_bundle: false,
            asset_base: "",
            plugin: CodegenPlugin::WebUI,
            also_plain: false,
            files: &[(
                "index.html",
                r#"<!DOCTYPE html>
<html>
<head><title>Route Free Outlet</title></head>
<body><main><outlet /></main></body>
</html>"#,
            )],
        },
        // 19. Route-free Link + Shadow lazy preloads AND source-ordered `<if>`-wrapped vs direct edges
        FixtureSpec {
            name: "lazy_link_shadow",
            css: CssStrategy::Link,
            dom: DomStrategy::Shadow,
            css_bundle: false,
            asset_base: "/cdn/",
            plugin: CodegenPlugin::WebUI,
            also_plain: false,
            files: &[
                (
                    "index.html",
                    r#"<!DOCTYPE html>
<html>
<head><title>Lazy Link Shadow</title></head>
<body>
  <if condition="showFirst"><ord-a></ord-a></if>
  <ord-b></ord-b>
  <if condition="showLazy" lazy><lazy-shadow></lazy-shadow></if>
</body>
</html>"#,
                ),
                (
                    "ord-a/ord-a.html",
                    r#"<template shadowrootmode="open"><div class="a">A</div></template>"#,
                ),
                ("ord-a/ord-a.css", r#".a { color: red; }"#),
                (
                    "ord-b/ord-b.html",
                    r#"<template shadowrootmode="open"><div class="b">B</div></template>"#,
                ),
                ("ord-b/ord-b.css", r#".b { color: blue; }"#),
                (
                    "lazy-shadow/lazy-shadow.html",
                    r#"<template shadowrootmode="open"><div class="lz">{{lazyText}}</div></template>"#,
                ),
                ("lazy-shadow/lazy-shadow.css", r#".lz { color: green; }"#),
            ],
        },
        // 20. Routed Link + Shadow lazy preloads, nested child-route declaring `<route>`, and client_fragments dependencies
        FixtureSpec {
            name: "routed_lazy_deps",
            css: CssStrategy::Link,
            dom: DomStrategy::Shadow,
            css_bundle: false,
            asset_base: "",
            plugin: CodegenPlugin::WebUI,
            also_plain: false,
            files: &[
                (
                    "index.html",
                    r#"<!DOCTYPE html>
<html>
<head><title>Routed Lazy Deps</title></head>
<body>
  <route path="/a" component="a-shell">
    <route path="./b" component="b-panel"></route>
  </route>
  <route path="/deps" component="deps-host" exact></route>
</body>
</html>"#,
                ),
                (
                    "a-shell/a-shell.html",
                    r#"<template shadowrootmode="open"><div class="a-shell"><outlet /></div></template>"#,
                ),
                ("a-shell/a-shell.css", r#".a-shell { padding: 4px; }"#),
                (
                    "b-panel/b-panel.html",
                    r#"<template shadowrootmode="open"><section class="b-panel"><route path="./c" component="c-leaf" exact></route></section></template>"#,
                ),
                ("b-panel/b-panel.css", r#".b-panel { margin: 4px; }"#),
                (
                    "c-leaf/c-leaf.html",
                    r#"<template shadowrootmode="open"><article class="c-leaf"><if condition="showLeafLazy" lazy><leaf-lazy-s></leaf-lazy-s></if></article></template>"#,
                ),
                (
                    "c-leaf/c-leaf.css",
                    r#".c-leaf { border: 1px solid #ccc; }"#,
                ),
                (
                    "leaf-lazy-s/leaf-lazy-s.html",
                    r#"<template shadowrootmode="open"><span class="lls">{{leafMsg}}</span></template>"#,
                ),
                (
                    "leaf-lazy-s/leaf-lazy-s.css",
                    r#".lls { font-weight: 700; }"#,
                ),
                (
                    "deps-host/deps-host.html",
                    r#"<template shadowrootmode="open">
  <if condition="openOne" lazy>
    <ul class="one"><for id="shared-cf-rows" each="r in rowsOne"><li>{{r.label}}</li></for></ul>
  </if>
  <if condition="openTwo" lazy>
    <ul class="two"><for id="shared-cf-rows" each="r in rowsTwo" /></ul>
  </if>
</template>"#,
                ),
                (
                    "deps-host/deps-host.ts",
                    r#"import { WebUIElement, observable } from '@microsoft/webui-framework';
export class DepsHost extends WebUIElement {
  @observable openOne = false;
  @observable openTwo = false;
}
DepsHost.define('deps-host');"#,
                ),
            ],
        },
        // 21. Routed bundled CSS chunks verifying covered-component closure pruning in dynamic SSR and partials
        FixtureSpec {
            name: "routed_bundled_chunks",
            css: CssStrategy::Link,
            dom: DomStrategy::Light,
            css_bundle: true,
            asset_base: "",
            plugin: CodegenPlugin::WebUI,
            also_plain: false,
            files: &[
                (
                    "index.html",
                    r#"<!DOCTYPE html>
<html>
<head><title>Routed Bundled Chunks</title></head>
<body>
  <chk-a></chk-a>
  <chk-b></chk-b>
  <route path="/view" component="chk-view" exact></route>
</body>
</html>"#,
                ),
                (
                    "chk-a/chk-a.html",
                    r#"<template><div class="ca">A</div></template>"#,
                ),
                ("chk-a/chk-a.css", r#".ca { color: #111; }"#),
                (
                    "chk-b/chk-b.html",
                    r#"<template><div class="cb">B</div></template>"#,
                ),
                ("chk-b/chk-b.css", r#".cb { color: #222; }"#),
                (
                    "chk-view/chk-view.html",
                    r#"<template><section class="cv"><chk-a></chk-a><chk-c></chk-c></section></template>"#,
                ),
                ("chk-view/chk-view.css", r#".cv { color: #333; }"#),
                (
                    "chk-c/chk-c.html",
                    r#"<template><div class="cc">C</div></template>"#,
                ),
                ("chk-c/chk-c.css", r#".cc { color: #444; }"#),
            ],
        },
        // 22. Plain protocol (empty style_closures) for direct subfragment entry rendering (`if`, `for`, attr template)
        FixtureSpec {
            name: "plain_subfrags",
            css: CssStrategy::Style,
            dom: DomStrategy::Light,
            css_bundle: false,
            asset_base: "",
            plugin: CodegenPlugin::None,
            also_plain: false,
            files: &[(
                "index.html",
                r#"<!DOCTYPE html>
<html>
<head><title>Plain Subfrags</title></head>
<body>
  <div class="box-{{kind}}">
    <if condition="show"><p>Shown: {{msg}}</p></if>
    <ul><for each="it in items"><li>{{it.name}}</li></for></ul>
  </div>
</body>
</html>"#,
            )],
        },
        // 23. Headless Link + Shadow + lazy + route (doctype_split preamble branch: active route preloads yes, reachable-Shadow preloads no)
        FixtureSpec {
            name: "headless_link_doctype",
            css: CssStrategy::Link,
            dom: DomStrategy::Shadow,
            css_bundle: false,
            asset_base: "",
            plugin: CodegenPlugin::WebUI,
            also_plain: false,
            files: &[
                (
                    "index.html",
                    r#"<!DOCTYPE html>
<html>
<body>
  <if condition="showLazy" lazy><hl-lazy-shadow></hl-lazy-shadow></if>
  <route path="/r" component="hl-route-shadow" exact></route>
</body>
</html>"#,
                ),
                (
                    "hl-lazy-shadow/hl-lazy-shadow.html",
                    r#"<template shadowrootmode="open"><span class="hll">{{lazyText}}</span></template>"#,
                ),
                (
                    "hl-lazy-shadow/hl-lazy-shadow.css",
                    r#".hll { color: teal; }"#,
                ),
                (
                    "hl-route-shadow/hl-route-shadow.html",
                    r#"<template shadowrootmode="open"><div class="hlr">Routed</div></template>"#,
                ),
                (
                    "hl-route-shadow/hl-route-shadow.css",
                    r#".hlr { color: navy; }"#,
                ),
            ],
        },
        // 24. Bare headless Link + Shadow + lazy + route (no doctype and no `<head>`)
        FixtureSpec {
            name: "headless_link_bare",
            css: CssStrategy::Link,
            dom: DomStrategy::Shadow,
            css_bundle: false,
            asset_base: "",
            plugin: CodegenPlugin::WebUI,
            also_plain: false,
            files: &[
                (
                    "index.html",
                    r#"<div class="bare">
  <if condition="showLazy" lazy><hb-lazy-shadow></hb-lazy-shadow></if>
  <route path="/r" component="hb-route-shadow" exact></route>
</div>"#,
                ),
                (
                    "hb-lazy-shadow/hb-lazy-shadow.html",
                    r#"<template shadowrootmode="open"><span class="hbl">{{lazyText}}</span></template>"#,
                ),
                (
                    "hb-lazy-shadow/hb-lazy-shadow.css",
                    r#".hbl { color: olive; }"#,
                ),
                (
                    "hb-route-shadow/hb-route-shadow.html",
                    r#"<template shadowrootmode="open"><div class="hbr">Bare Routed</div></template>"#,
                ),
                (
                    "hb-route-shadow/hb-route-shadow.css",
                    r#".hbr { color: maroon; }"#,
                ),
            ],
        },
        // 25. Non-entry component `<route><boundary>` content reading enclosing component props (including Absent shadowing) + lazy gate
        FixtureSpec {
            name: "component_route_boundary_scope",
            css: CssStrategy::Style,
            dom: DomStrategy::Light,
            css_bundle: false,
            asset_base: "",
            plugin: CodegenPlugin::WebUI,
            also_plain: false,
            files: &[
                (
                    "index.html",
                    r#"<!DOCTYPE html>
<html>
<head><title>Component Route Boundary Scope</title></head>
<body>
  <scoped-route-host
    label="{{hostLabel}}"
    shadowed="{{missingHostProp}}"
    :gate="{{hostGate}}"
  ></scoped-route-host>
</body>
</html>"#,
                ),
                (
                    "scoped-route-host/scoped-route-host.html",
                    r#"<template><div class="host">
  <route path="/scoped" component="scoped-leaf" exact>
    <boundary name="scoped-b">
      <p class="scoped-p" data-shadow="{{shadowed}}">{{label}}</p>
      <if condition="gate" lazy><scoped-lazy-badge></scoped-lazy-badge></if>
      <for each="slot in slots">
        <span class="slot">{{label}}::{{slot.tag}}</span>
        <if condition="slot.showLazy" lazy><scoped-loop-lazy></scoped-loop-lazy></if>
      </for>
    </boundary>
  </route>
</div></template>"#,
                ),
                (
                    "scoped-leaf/scoped-leaf.html",
                    r#"<template><section class="scoped-leaf">Leaf</section></template>"#,
                ),
                (
                    "scoped-lazy-badge/scoped-lazy-badge.html",
                    r#"<template><span class="slb">{{badgeText}}</span></template>"#,
                ),
                (
                    "scoped-loop-lazy/scoped-loop-lazy.html",
                    r#"<template><em class="sll">{{loopBadgeText}}</em></template>"#,
                ),
            ],
        },
        // 26. Protocol-level `<for>` directly enclosing `<route>` with `content_fragment_id` inside a non-entry component
        FixtureSpec {
            name: "route_content_in_loop",
            css: CssStrategy::Style,
            dom: DomStrategy::Light,
            css_bundle: false,
            asset_base: "",
            plugin: CodegenPlugin::WebUI,
            also_plain: false,
            files: &[
                (
                    "index.html",
                    r#"<!DOCTYPE html>
<html>
<head><title>Route Content In Loop</title></head>
<body>
  <scoped-loop-host
    label="{{hostLabel}}"
    shadowed="{{missingHostProp}}"
    :gate="{{hostGate}}"
  ></scoped-loop-host>
</body>
</html>"#,
                ),
                (
                    "scoped-loop-host/scoped-loop-host.html",
                    r#"<template><div class="loop-host">
  <for each="slot in slots"><i class="s">{{slot.tag}}</i></for>
  <route path="/loop-scoped" component="scoped-leaf" exact>
    <boundary name="loop-b">
      <p class="loop-p" data-shadow="{{shadowed}}">{{label}}::{{slot.tag}}</p>
      <if condition="gate" lazy><scoped-lazy-badge></scoped-lazy-badge></if>
      <if condition="slot.showLazy" lazy><scoped-loop-lazy></scoped-loop-lazy></if>
    </boundary>
  </route>
</div></template>"#,
                ),
                (
                    "scoped-leaf/scoped-leaf.html",
                    r#"<template><section class="scoped-leaf">Leaf</section></template>"#,
                ),
                (
                    "scoped-lazy-badge/scoped-lazy-badge.html",
                    r#"<template><span class="slb">{{badgeText}}</span></template>"#,
                ),
                (
                    "scoped-loop-lazy/scoped-loop-lazy.html",
                    r#"<template><em class="sll">{{loopBadgeText}}</em></template>"#,
                ),
            ],
        },
        // 27. Mixed per-component CSS strategy overrides (`.link.css`, `.style.css`, `.module.css`)
        FixtureSpec {
            name: "mixed_css_strategies",
            css: CssStrategy::Style,
            dom: DomStrategy::Shadow,
            css_bundle: false,
            asset_base: "",
            plugin: CodegenPlugin::WebUI,
            also_plain: false,
            files: &[
                (
                    "index.html",
                    r#"<!DOCTYPE html>
<html>
<head><title>Mixed CSS</title></head>
<body>
  <boundary name="nav"><link-nav></link-nav></boundary>
  <boundary name="deferred" defer><style-card></style-card><mod-chip></mod-chip></boundary>
  <boundary name="route">
    <route path="/" component="home-panel" exact></route>
    <route path="/detail" component="detail-panel" exact></route>
  </boundary>
</body>
</html>"#,
                ),
                (
                    "link-nav/link-nav.html",
                    r#"<template shadowrootmode="open"><nav class="ln">{{navLabel}}</nav></template>"#,
                ),
                ("link-nav/link-nav.link.css", ".ln { color: teal; }"),
                (
                    "style-card/style-card.html",
                    r#"<template shadowrootmode="open"><section class="sc">{{cardTitle}}</section></template>"#,
                ),
                ("style-card/style-card.style.css", ".sc { color: crimson; }"),
                (
                    "mod-chip/mod-chip.html",
                    r#"<template shadowrootmode="open"><span class="mc">{{chipLabel}}</span></template>"#,
                ),
                ("mod-chip/mod-chip.module.css", ".mc { color: purple; }"),
                (
                    "home-panel/home-panel.html",
                    r#"<template><div class="hp">Home Style</div></template>"#,
                ),
                ("home-panel/home-panel.css", ".hp { color: navy; }"),
                (
                    "detail-panel/detail-panel.html",
                    r#"<template><article class="dp">Detail Link</article></template>"#,
                ),
                (
                    "detail-panel/detail-panel.link.css",
                    ".dp { color: forestgreen; }",
                ),
            ],
        },
        // 28. Typed i18n Fragment::Message across static labels, dynamic/plural messages,
        // inert text attributes, component props, typed state, lazy regions, and streaming.
        FixtureSpec {
            name: "i18n_messages",
            css: CssStrategy::Style,
            dom: DomStrategy::Light,
            css_bundle: false,
            asset_base: "",
            plugin: CodegenPlugin::WebUI,
            also_plain: true,
            files: &[
                (
                    "index.html",
                    r#"<!DOCTYPE html>
<html>
<head><title>{{@app.title}}</title></head>
<body>
  <main title="App: {{@app.title}}">
    <h1>{{@app.greeting "World"}}</h1>
    <p class="literal-plural">{{@app.files 2}}</p>
    <p class="summary">{{@results.summary count=items.length query=searchQuery}}</p>
    <input type="search" placeholder="{{@app.title}}">
    <boundary name="main">
      <ul>
        <for each="item in items">
          <li>
            <button title="{{@downloads.remove item.name}}" aria-label="Action: {{@downloads.remove item.name}}">{{@actions.remove}}</button>
            <i18n-card label="{{@badge.prefix}}: {{item.name}}" :author="{{item.author}}"></i18n-card>
          </li>
        </for>
      </ul>
      <if condition="showLazy" lazy><i18n-lazy></i18n-lazy></if>
      <i18n-gate label="Results: {{@app.files total}}"></i18n-gate>
    </boundary>
    <boundary name="footer"><i18n-footer></i18n-footer></boundary>
  </main>
</body>
</html>"#,
                ),
                (
                    "i18n-card/i18n-card.html",
                    r#"<template><span class="meta">{{@card.meta author=author.name label=label}}</span></template>"#,
                ),
                (
                    "i18n-lazy/i18n-lazy.html",
                    r#"<template><div class="lazy-msg">{{@lazy.body}}</div></template>"#,
                ),
                (
                    "i18n-gate/i18n-gate.html",
                    r#"<template><if condition="label" lazy><gated-detail></gated-detail></if></template>"#,
                ),
                (
                    "gated-detail/gated-detail.html",
                    r#"<template shadowrootmode="open"><span>Details</span></template>"#,
                ),
                ("gated-detail/gated-detail.link.css", "span { color: navy; }"),
                (
                    "i18n-footer/i18n-footer.html",
                    r#"<template><footer>{{@stream.footer}}</footer></template>"#,
                ),
            ],
        },
    ]
}
