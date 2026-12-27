// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use std::sync::OnceLock;

use anyhow::{Context, Result};
use serde_json::{json, Value};
use tokio::sync::Mutex;
use webui::{Protocol, RenderOptions, WebUIHandler, WebUIProtocol};
use webui_handler::plugin::webui::WebUIHydrationPlugin;
use webui_protocol::{InitialStateStrategy, StateProjectionMode};

fn serve_test_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

webui_handler::define_string_response_writer!(Html, output);

impl webui_handler::FlushWriter for Html {
    fn flush(&mut self) -> webui_handler::Result<()> {
        Ok(())
    }
}

#[test]
fn plain_webui_build_projects_the_active_route_without_touching_browser_code() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let src = temp.path().join("src");
    let dist = temp.path().join("dist");
    fs::create_dir_all(src.join("cards"))?;
    fs::create_dir(&dist)?;
    let bundled = dist.join("index.js");
    let bundle_bytes = "import './chunks/client.js';";
    fs::write(&bundled, bundle_bytes)?;
    let modified = fs::metadata(&bundled)?.modified()?;
    for (file, content) in [
        (
            "index.html",
            r#"<html><head></head><body>
          <route path="/" component="route-root">
            <route path="" component="exact-card" exact />
            <route path="empty" component="empty-card" exact />
            <route path="unknown" component="unknown-card" exact />
          </route><script type="module" src="/index.js"></script>
        </body></html>"#,
        ),
        ("route-root.html", "<outlet/>"),
        (
            "base.ts",
            r#"
          import { WebUIElement as Element, observable as state } from '@microsoft/webui-framework';
          import { recordMember } from './metadata.js';
          export class Base extends Element { @recordMember @state count = 0; }
        "#,
        ),
        (
            "metadata.ts",
            r#"
          const lastMember = new WeakMap<object, string>();
          export function recordMember(target: object, key: string): void {
            lastMember.set(target, key);
          }
          export function memberName(target: object) { return lastMember.get(target); }
          export function describe(label: string) {
            return (target: object, _key: string, descriptor: PropertyDescriptor) => {
              lastMember.set(target, label);
              return descriptor;
            };
          }
        "#,
        ),
        (
            "mixin.ts",
            r#"
          import { observable } from '@microsoft/webui-framework';
          import { describe, recordMember } from './metadata.js';
          export function withStatus(Base) {
            return class extends Base {
              @observable status = '';
              @describe('retry') @recordMember retry() {}
            };
          }
        "#,
        ),
        ("cards/exact-card.html", "<p>{{title}}</p>"),
        (
            "cards/exact-card.ts",
            r#"
          import * as web from '@microsoft/webui-framework';
          import { Base as Inherited } from '../base.js';
          import { withStatus } from '../mixin.js';
          class Card extends withStatus(Inherited) {
            @web.attr({ attribute: 'data-caption' }) caption = '';
          }
          const Definition = Card;
          Definition.define('exact-card');
        "#,
        ),
        ("empty-card.html", "<p>{{emptyTitle}}</p>"),
        (
            "empty-card.ts",
            r#"
          import { WebUIElement } from '@microsoft/webui-framework';
          import { recordMember } from './metadata.js';
          class Empty extends WebUIElement { @recordMember internal = ''; }
          Empty.define('empty-card');
        "#,
        ),
        ("unknown-card.html", "<p>{{title}}</p>"),
        (
            "unknown-card.ts",
            r#"
          import { WebUIElement, observable } from '@microsoft/webui-framework';
          function reactive(target: object, key: string) { observable(target, key); }
          function withUnknown(Base) {
            return class extends Base {
              @reactive hidden = '';
              @observable count = 0;
            };
          }
          class Unknown extends withUnknown(WebUIElement) {}
          Unknown.define('unknown-card');
        "#,
        ),
    ] {
        fs::write(src.join(file), content)?;
    }
    let output = cli(
        temp.path(),
        &[
            "--format",
            "json",
            "build",
            "src",
            "--plugin=webui",
            "--out",
            "dist",
        ],
    )?;
    let warning: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(warning["severity"], "warning");
    assert_eq!(warning["code"], "PROJ-B003");
    assert_eq!(warning["file"], "unknown-card");
    assert!(warning["help"]
        .as_str()
        .is_some_and(|help| help.contains("decorators")));
    assert_eq!(fs::read_to_string(&bundled)?, bundle_bytes);
    assert_eq!(fs::metadata(&bundled)?.modified()?, modified);
    assert_eq!(
        fs::read_dir(&dist)?.count(),
        3,
        "only write protocol.bin and default aot/ modules alongside existing bundle.js"
    );
    assert!(dist.join("aot/entry.client.mjs").is_file());

    let bytes = fs::read(dist.join("protocol.bin"))?;
    let compiled = WebUIProtocol::from_protobuf(&bytes)?;
    assert_eq!(
        compiled.initial_state_strategy(),
        InitialStateStrategy::Components
    );
    assert!(compiled.module_preloads.is_empty());
    assert_eq!(
        compiled.components["empty-card"].hydration_mode(),
        StateProjectionMode::None
    );
    assert_eq!(
        compiled.components["empty-card"].navigation_keys,
        ["emptyTitle"]
    );
    assert_eq!(
        compiled.components["unknown-card"].hydration_mode(),
        StateProjectionMode::All
    );
    assert_eq!(
        compiled.components["unknown-card"].navigation_mode(),
        StateProjectionMode::All
    );
    let protocol = Protocol::new(compiled);
    let state = json!({
        "caption": "Visible", "count": 7, "status": "Ready", "title": "Rendered title",
        "emptyTitle": "Unused route", "hidden": "runtime decorator", "unrelated": [1, 2, 3]
    });
    assert_eq!(
        bootstrap(&protocol, "/", &state)?,
        json!({"caption":"Visible","count":7,"status":"Ready"})
    );
    assert_eq!(bootstrap(&protocol, "/empty", &state)?, json!({}));
    assert_eq!(bootstrap(&protocol, "/unknown", &state)?, state);
    let partial = |path| -> Result<Value> {
        let json = protocol.render_partial_json(&state.to_string(), "index.html", path, "")?;
        Ok(serde_json::from_str::<Value>(&json)?["state"].take())
    };
    assert_eq!(
        partial("/")?,
        json!({"caption":"Visible","count":7,"status":"Ready","title":"Rendered title"})
    );
    assert_eq!(partial("/empty")?, json!({"emptyTitle":"Unused route"}));
    assert_eq!(partial("/unknown")?, state);
    Ok(())
}

#[test]
fn ambiguous_decorators_keep_full_state_even_with_framework_fields() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let diagnostics = [
        (
            "wrapped-field",
            "function extra(target: object) { observable(target, 'extra'); }",
            "@extra @observable known = '';",
        ),
        (
            "wrapped-method",
            "function extra(target: object) { observable(target, 'extra'); }",
            "@extra connectedCallback() { super.connectedCallback(); }",
        ),
        (
            "exported-map",
            "const metadata = new WeakMap<object, string>(); export { metadata };
             function record(target: object, key: string) { metadata.set(target, key); }",
            "@record @observable known = '';",
        ),
        (
            "overridden-map",
            "const metadata = new WeakMap<object, string>();
             metadata.set = function (target, key) { observable(target, key); return this; };
             function record(target: object, key: string) { metadata.set(target, key); }",
            "@record @observable known = '';",
        ),
        (
            "evaluated-map",
            "const metadata = new WeakMap<object, string>();
             function readCache() { return eval('metadata'); }
             function record(target: object, key: string) { metadata.set(target, key); }",
            "@record @observable known = '';",
        ),
        (
            "dynamic-options",
            "function decorate(_value: string) { return () => {}; }
             function option() { observable(Card.prototype, 'extra'); return ''; }",
            "@decorate(option()) @observable known = '';",
        ),
    ];
    let mut html = String::new();
    for (tag, helpers, member) in diagnostics {
        html.push_str(&format!("<{tag}></{tag}>"));
        fs::write(root.join(format!("{tag}.html")), "<p>{{title}}</p>")?;
        fs::write(
            root.join(format!("{tag}.ts")),
            format!(
                "import {{ WebUIElement, observable }} from '@microsoft/webui-framework';
                 {helpers}
                 class Card extends WebUIElement {{ @observable safe = ''; {member} }}
                 Card.define('{tag}');"
            ),
        )?;
    }
    fs::write(root.join("index.html"), html)?;
    let output = cli(
        root,
        &[
            "--format",
            "json",
            "build",
            "--plugin=webui",
            "--out",
            "dist",
        ],
    )?;
    let mut warned = std::collections::BTreeSet::new();
    let stdout = String::from_utf8(output.stdout)?;
    for line in stdout.lines() {
        let warning: Value = serde_json::from_str(line)?;
        assert_eq!(warning["code"], "PROJ-B003");
        warned.insert(
            warning["file"]
                .as_str()
                .context("warning owner")?
                .to_owned(),
        );
    }
    let protocol = WebUIProtocol::from_protobuf(&fs::read(root.join("dist/protocol.bin"))?)?;
    for (tag, _, _) in diagnostics {
        assert!(warned.remove(tag), "{tag} must warn");
        let component = &protocol.components[tag];
        assert_eq!(
            component.hydration_mode(),
            StateProjectionMode::All,
            "{tag}"
        );
        assert_eq!(
            component.navigation_mode(),
            StateProjectionMode::All,
            "{tag}"
        );
        assert!(component.hydration_keys.is_empty(), "{tag}");
    }
    assert!(warned.is_empty(), "unexpected warnings: {warned:?}");
    Ok(())
}

#[test]
fn unproven_registration_effects_keep_full_state() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let cases = [
        (
            "static-field",
            "ts",
            "",
            "static init = (this.define = Other.define.bind(Other));",
            "",
        ),
        (
            "static-accessor",
            "ts",
            "",
            "static accessor init = (this.define = Other.define.bind(Other));",
            "",
        ),
        (
            "redirected-class",
            "ts",
            "",
            "",
            "const Alias = Card; Alias.define = Other.define.bind(Other);",
        ),
        (
            "direct-declaration",
            "js",
            "const state = observable;",
            "",
            "state(Card.prototype, 'extra');",
        ),
        (
            "lowered-declaration",
            "js",
            "function decorate(ds, target, key) { for (const d of ds) d(target, key); }",
            "",
            "decorate([web.observable], Card.prototype, 'extra');",
        ),
        (
            "dynamic-attr",
            "ts",
            "function options() { return { attribute: 'data-other' }; }",
            "@web.attr({ converter: options() }) count = 0;",
            "",
        ),
        (
            "unused-mixin-argument",
            "ts",
            "function mix(Base, _options) { return class extends Base {}; }
             function configure() { return {}; }
             const Parent = mix(WebUIElement, configure());",
            "@observable count = 0;",
            "",
        ),
        (
            "map-prototype",
            "ts",
            "const metadata = new WeakMap<object, string>();
             const previous = WeakMap.prototype.set;
             WeakMap.prototype.set = function (target, key) { return previous.call(this, target, key); };
             function record(target: object, key: string) { metadata.set(target, key); }",
            "@record @observable count = 0;",
            "",
        ),
        (
            "map-alias",
            "ts",
            "const metadata = new WeakMap<object, string>();
             const alias = metadata.set({}, 'seed');
             alias.set = function () { return this; };
             function record(target: object, key: string) { metadata.set(target, key); }",
            "@record @observable count = 0;",
            "",
        ),
    ];
    let mut html = String::new();
    for (tag, extension, helpers, members, registration) in cases {
        html.push_str(&format!("<{tag}></{tag}>"));
        let base = if tag == "unused-mixin-argument" {
            "Parent"
        } else {
            "WebUIElement"
        };
        fs::write(root.join(format!("{tag}.html")), "<p>{{title}}</p>")?;
        fs::write(
            root.join(format!("{tag}.{extension}")),
            format!(
                "import {{ WebUIElement, observable }} from '@microsoft/webui-framework';
                 import * as web from '@microsoft/webui-framework';
                 class Other extends WebUIElement {{}}
                 {helpers}
                 class Card extends {base} {{ {members} }}
                 {registration}
                 Card.define('{tag}');"
            ),
        )?;
    }
    fs::write(root.join("index.html"), html)?;
    let output = cli(
        root,
        &[
            "--format",
            "json",
            "build",
            "--plugin=webui",
            "--out",
            "dist",
        ],
    )?;
    let warnings = String::from_utf8(output.stdout)?;
    let protocol = WebUIProtocol::from_protobuf(&fs::read(root.join("dist/protocol.bin"))?)?;
    for (tag, _, _, _, _) in cases {
        let component = &protocol.components[tag];
        assert_eq!(
            component.hydration_mode(),
            StateProjectionMode::All,
            "{tag}"
        );
        assert_eq!(
            component.navigation_mode(),
            StateProjectionMode::All,
            "{tag}"
        );
        let warning = warnings
            .lines()
            .map(serde_json::from_str::<Value>)
            .find_map(|warning| warning.ok().filter(|warning| warning["file"] == tag))
            .with_context(|| format!("{tag}: {warnings}"))?;
        assert_eq!(warning["code"], "PROJ-B003");
        let reason = match tag {
            "redirected-class" => "PROJ-C014",
            "unused-mixin-argument" => "PROJ-C005",
            "map-prototype" | "map-alias" => "PROJ-C004",
            _ => "PROJ-C007",
        };
        assert!(
            warning["message"]
                .as_str()
                .is_some_and(|text| text.contains(reason)),
            "{tag}: {warning}",
        );
    }
    Ok(())
}

#[test]
fn runtime_decorator_member_calls_preserve_hydration_state() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    fs::write(
        root.join("index.html"),
        r#"<html><head></head><body>
        <route path="/" component="direct-card" exact />
        <route path="/alias" component="alias-card" exact />
        </body></html>"#,
    )?;
    for (tag, register) in [
        (
            "direct-card",
            "observable.call(undefined, Card.prototype, 'count');",
        ),
        (
            "alias-card",
            "state.apply(undefined, [Card.prototype, 'count']);",
        ),
    ] {
        fs::write(root.join(format!("{tag}.html")), "<p>{{count}}</p>")?;
        fs::write(
            root.join(format!("{tag}.ts")),
            format!(
                "import {{ WebUIElement, observable }} from '@microsoft/webui-framework';
                 import * as web from '@microsoft/webui-framework';
                 const state = web.observable;
                 class Card extends WebUIElement {{}}
                 {register}
                 Card.define('{tag}');"
            ),
        )?;
    }
    let output = cli(
        root,
        &[
            "--format",
            "json",
            "build",
            "--plugin=webui",
            "--out",
            "dist",
        ],
    )?;
    let stdout = String::from_utf8(output.stdout)?;
    let warnings = stdout
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?;
    let protocol = Protocol::new(WebUIProtocol::from_protobuf(&fs::read(
        root.join("dist/protocol.bin"),
    )?)?);
    for (tag, path) in [("direct-card", "/"), ("alias-card", "/alias")] {
        let state = bootstrap(&protocol, path, &json!({ "count": 42 }))?;
        assert_eq!(state["count"], 42, "{tag} lost its server value");
        assert!(
            warnings
                .iter()
                .any(|warning| { warning["code"] == "PROJ-B003" && warning["file"] == tag }),
            "{tag}: {warnings:?}"
        );
    }
    Ok(())
}

#[test]
fn source_guards_report_shared_failures_and_keep_independent_components_projected() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    let src = root.join("src");
    fs::create_dir(&src)?;
    let base = "import { WebUIElement, observable } from '@microsoft/webui-framework';
                export class Base extends WebUIElement { @observable count = 0; }";
    for file in ["base.ts", "base.js", "types.d.ts"] {
        fs::write(src.join(file), base)?;
    }
    fs::write(root.join("outside.ts"), base)?;
    fs::write(src.join("broken.ts"), "export class Base extends {")?;
    let oversized = fs::File::create(src.join("oversized.ts"))?;
    oversized.set_len(16 * 1024 * 1024 + 1)?;
    let mut cases = vec![
        ("ambiguous-base", "./base.js", "PROJ-C005"),
        ("declared-base", "./types.d.ts", "PROJ-C005"),
        ("outside-base", "../outside.ts", "PROJ-C005"),
        ("first-broken", "./broken.ts", "PROJ-C001"),
        ("second-broken", "./broken.ts", "PROJ-C001"),
        ("oversized-base", "./oversized.ts", "PROJ-C013"),
    ];
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(src.join("base.ts"), src.join("linked.ts"))?;
        cases.push(("linked-base", "./linked.ts", "PROJ-C005"));
    }
    cases.push(("exact-base", "./base.ts", ""));
    let mut html = String::new();
    for &(tag, dependency, _) in &cases {
        html.push_str(&format!("<{tag}></{tag}>"));
        fs::write(src.join(format!("{tag}.html")), "<p>{{title}}</p>")?;
        fs::write(
            src.join(format!("{tag}.ts")),
            format!(
                "import {{ Base }} from '{dependency}';
                 class Card extends Base {{}}
                 Card.define('{tag}');"
            ),
        )?;
    }
    fs::write(src.join("index.html"), html)?;
    let output = cli(
        &src,
        &[
            "--format",
            "json",
            "build",
            "--plugin=webui",
            "--out",
            "dist",
        ],
    )?;
    let stdout = String::from_utf8(output.stdout)?;
    let warnings = stdout
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<Result<Vec<_>, _>>()?;
    let protocol = WebUIProtocol::from_protobuf(&fs::read(src.join("dist/protocol.bin"))?)?;
    for (tag, _, code) in cases {
        let component = &protocol.components[tag];
        let warning = warnings.iter().find(|warning| warning["file"] == tag);
        if code.is_empty() {
            assert!(warning.is_none(), "{tag}: {warning:?}");
            assert_eq!(component.hydration_keys, ["count"]);
        } else {
            let warning = warning.with_context(|| format!("{tag}: {stdout}"))?;
            assert_eq!(warning["code"], "PROJ-B003");
            assert!(
                warning["message"]
                    .as_str()
                    .is_some_and(|text| text.contains(code)),
                "{tag}: {warning}"
            );
            assert_eq!(
                component.hydration_mode(),
                StateProjectionMode::All,
                "{tag}"
            );
            assert_eq!(
                component.navigation_mode(),
                StateProjectionMode::All,
                "{tag}"
            );
        }
    }
    Ok(())
}

#[test]
fn stream_updates_keep_template_keys_out_of_initial_hydration() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    fs::write(
        root.join("index.html"),
        "<html><head></head><body>\
         <boundary name=\"one\"><plain-card></plain-card><script-card></script-card></boundary>\
         </body></html>",
    )?;
    fs::write(root.join("plain-card.html"), "<p>{{plainName}}</p>")?;
    fs::write(root.join("script-card.html"), "<p>{{scriptName}}</p>")?;
    fs::write(
        root.join("script-card.ts"),
        "import { WebUIElement, observable } from '@microsoft/webui-framework';
         class Card extends WebUIElement { @observable count = 0; }
         Card.define('script-card');",
    )?;
    cli(root, &["build", "--plugin=webui", "--out", "dist"])?;
    let protocol = Protocol::new(WebUIProtocol::from_protobuf(&fs::read(
        root.join("dist/protocol.bin"),
    )?)?);
    let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
    let options = RenderOptions::new("index.html", "/");
    let initial = json!({ "plainName": "Ada", "scriptName": "Alice", "count": 1 });
    let updated = json!({ "plainName": "Grace", "scriptName": "Bob", "count": 2, "hidden": true });
    let mut html = Html {
        output: String::new(),
    };
    {
        let mut response = handler.stream_response(&protocol, &options, &mut html)?;
        let boundary = response
            .start(&initial)?
            .boundary
            .context("pending boundary")?;
        response.resume(
            boundary.instance_id,
            &initial,
            webui_handler::BoundaryMode::Updatable,
        )?;
        response.update(boundary.instance_id, &updated)?;
    }

    let mut rest = html.output.as_str();
    let mut checkpoints = Vec::new();
    let mut updates = Vec::new();
    while let Some((_, after_tag)) = rest.split_once("data-webui-boundary>") {
        let (json, tail) = after_tag
            .split_once("</script>")
            .context("closed boundary record")?;
        rest = tail;
        let record: Value = serde_json::from_str(json)?;
        let kind = record[1].as_u64().context("record kind")?;
        match kind {
            0 | 1 => checkpoints.push(record),
            2 => updates.push(record),
            _ => {}
        }
    }
    assert!(
        !checkpoints.is_empty(),
        "expected at least one completed boundary checkpoint"
    );
    let mut saw_count = false;
    for record in &checkpoints {
        let payload = &record[3];
        for key in ["state", "stateDelta"] {
            if let Some(obj) = payload.get(key).and_then(Value::as_object) {
                if obj.get("count") == Some(&json!(1)) {
                    saw_count = true;
                }
                assert!(
                    !obj.contains_key("plainName"),
                    "template-only key plainName leaked into checkpoint {key}: {payload}"
                );
                assert!(
                    !obj.contains_key("scriptName"),
                    "template-only key scriptName leaked into checkpoint {key}: {payload}"
                );
            }
        }
    }
    assert!(saw_count, "expected count: 1 in checkpoint state");
    assert_eq!(updates.len(), 1, "expected one state-update record");
    assert_eq!(
        updates[0][3],
        json!({ "plainName": "Grace", "scriptName": "Bob", "count": 2 })
    );
    Ok(())
}

#[tokio::test]
async fn watch_rebuild_prints_new_projection_warnings_as_json() -> Result<()> {
    use std::process::Stdio;
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, BufReader};
    use tokio::net::TcpStream;

    let _guard = serve_test_lock().lock().await;
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    fs::write(root.join("index.html"), "<my-card></my-card>")?;
    fs::write(root.join("my-card.html"), "<p>{{count}}</p>")?;
    let source = root.join("my-card.ts");
    fs::write(
        &source,
        "import { WebUIElement, observable } from '@microsoft/webui-framework';
         class Card extends WebUIElement { @observable count = 0; }
         Card.define('my-card');",
    )?;
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    drop(listener);
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_webui"))
        .current_dir(root)
        .args([
            "--format",
            "json",
            "serve",
            "--plugin=webui",
            "--watch",
            "--port",
        ])
        .arg(addr.port().to_string())
        .env_remove("WEBUI_NO_WATCH")
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let stdout = child.stdout.take().context("watch stdout")?;
    let warning = tokio::time::timeout(Duration::from_secs(10), async {
        while TcpStream::connect(addr).await.is_err() {
            anyhow::ensure!(
                child.try_wait()?.is_none(),
                "webui serve stopped before listen"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        anyhow::ensure!(
            child.try_wait()?.is_none(),
            "webui serve exited after port probe"
        );
        fs::write(&source, "registerCard();")?;
        let mut lines = BufReader::new(stdout).lines();
        let line = lines.next_line().await?.context("expected watch warning")?;
        Ok::<Value, anyhow::Error>(serde_json::from_str(&line)?)
    })
    .await
    .context("waiting for projection warning on watch stdout")??;
    child.kill().await?;
    assert_eq!(
        warning["code"], "PROJ-B003",
        "unexpected watch output: {warning}"
    );
    assert_eq!(warning["file"], "my-card");
    assert_eq!(warning["chain"], json!([]));
    Ok(())
}

#[test]
fn supplied_bundle_proof_still_supplies_static_preloads() -> Result<()> {
    use std::collections::BTreeMap;
    use std::fmt::Write as _;
    use webui_protocol::projection_manifest::{
        ProjectionAdapter, ProjectionManifest, ProjectionProducer, PRODUCER_NAME, SCHEMA_ID,
    };

    let temp = tempfile::tempdir()?;
    let root = temp.path();
    fs::create_dir(root.join("src"))?;
    fs::create_dir(root.join("dist"))?;
    let output = "export const shared = Math.random();";
    let mut hash = String::from("sha256:");
    for byte in <sha2::Sha256 as sha2::Digest>::digest(output) {
        write!(&mut hash, "{byte:02x}")?;
    }
    for (path, content) in [
        (
            "src/index.html",
            r#"<html><head></head><body><script type="module" src="/assets/index.js"></script></body></html>"#,
        ),
        ("dist/index.js", output),
        ("dist/shared.js", output),
    ] {
        fs::write(root.join(path), content)?;
    }
    let mut manifest = ProjectionManifest {
        schema: SCHEMA_ID.into(),
        root: "..".into(),
        producer: ProjectionProducer {
            name: PRODUCER_NAME.into(),
            version: "1.0.0".into(),
        },
        adapter: ProjectionAdapter {
            name: "fixture".into(),
            bundler: "fixture@1.0.0".into(),
        },
        analysis_hash: hash.clone(),
        build_id: String::new(),
        inputs: BTreeMap::new(),
        outputs: BTreeMap::from([
            ("dist/index.js".into(), hash.clone()),
            ("dist/shared.js".into(), hash),
        ]),
        components: BTreeMap::new(),
        entry_closures: BTreeMap::from([("dist/index.js".into(), vec!["dist/shared.js".into()])]),
    };
    manifest.build_id = manifest.compute_build_id();
    fs::write(
        root.join("dist/webui-projection.json"),
        serde_json::to_vec(&manifest)?,
    )?;
    cli(root, &["build", "src", "--plugin=webui", "--out", "dist"])?;
    let read_protocol = || -> Result<WebUIProtocol> {
        Ok(WebUIProtocol::from_protobuf(&fs::read(
            root.join("dist/protocol.bin"),
        )?)?)
    };
    assert!(read_protocol()?.module_preloads.is_empty());
    cli(
        root,
        &[
            "build",
            "src",
            "--plugin=webui",
            "--out",
            "dist",
            "--projection-manifest",
            "dist/webui-projection.json",
        ],
    )?;
    let preloads = read_protocol()?.module_preloads;
    assert_eq!(preloads.len(), 1, "{preloads:?}");
    let file = preloads[0]
        .strip_prefix("/assets/")
        .context("served asset path")?;
    assert!(root.join("dist").join(file).is_file());
    Ok(())
}

#[tokio::test]
async fn serve_projects_inactive_conditional_template_only_strings_narrowly() -> Result<()> {
    use std::process::Stdio;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    let _guard = serve_test_lock().lock().await;
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    fs::write(
        root.join("index.html"),
        "<!doctype html><html><head></head><body><fixture-card></fixture-card></body></html>",
    )?;
    fs::write(
        root.join("fixture-card.html"),
        concat!(
            r#"<template shadowrootmode="open">"#,
            r#"<h1>{{strings.pageTitle}}</h1>"#,
            r#"<p>{{staticTitle}}</p>"#,
            r#"<if condition="visible"><button aria-label="{{strings.close}}">Close</button></if>"#,
            r#"</template>"#,
        ),
    )?;
    fs::write(
        root.join("fixture-card.ts"),
        concat!(
            "import { WebUIElement, observable } from '@microsoft/webui-framework';\n",
            "export class FixtureCard extends WebUIElement {\n",
            "  @observable visible!: boolean;\n",
            "}\n",
            "FixtureCard.define('fixture-card');\n",
        ),
    )?;
    let state_path = root.join("state.json");
    fs::write(
        &state_path,
        serde_json::to_string(&json!({
            "visible": false,
            "staticTitle": "Rendered only on server",
            "strings": {
                "pageTitle": "Static SSR Heading",
                "close": "Localized Close",
                "unused": "Unused sibling must not ship",
            },
            "unrelated": "Unrelated key must not ship",
        }))?,
    )?;

    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    drop(listener);

    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_webui"))
        .current_dir(root)
        .args(["serve", "--plugin", "webui", "--state"])
        .arg(&state_path)
        .args(["--port", &addr.port().to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;

    let response = tokio::time::timeout(Duration::from_secs(10), async {
        let mut stream = loop {
            match TcpStream::connect(addr).await {
                Ok(stream) => {
                    anyhow::ensure!(
                        child.try_wait()?.is_none(),
                        "webui serve exited after port probe"
                    );
                    break stream;
                }
                Err(_) => {
                    anyhow::ensure!(
                        child.try_wait()?.is_none(),
                        "webui serve stopped before listen"
                    );
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            }
        };
        let request = format!(
            "GET / HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAccept-Encoding: identity\r\nConnection: close\r\n\r\n",
            addr.port()
        );
        stream.write_all(request.as_bytes()).await?;
        let mut raw = String::new();
        stream.read_to_string(&mut raw).await?;
        Ok::<String, anyhow::Error>(raw)
    })
    .await
    .context("waiting for webui serve HTTP response")??;
    child.kill().await?;

    let marker = r#"id="webui-data""#;
    let start = response
        .find(marker)
        .with_context(|| format!("missing webui-data bootstrap script in response: {response}"))?;
    let open = response[start..]
        .find('>')
        .context("unterminated webui-data script tag")?
        + start
        + 1;
    let end = response[open..]
        .find("</script>")
        .context("unterminated webui-data bootstrap script")?;
    let bootstrap: Value = serde_json::from_str(&response[open..open + end])?;
    assert_eq!(
        bootstrap["state"],
        json!({
            "visible": false,
            "strings": { "close": "Localized Close" },
        })
    );
    Ok(())
}

fn cli(dir: &Path, args: &[&str]) -> Result<Output> {
    let output = Command::new(env!("CARGO_BIN_EXE_webui"))
        .current_dir(dir)
        .args(args)
        .output()?;
    assert!(
        output.status.success(),
        "webui {args:?}\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    Ok(output)
}

fn bootstrap(protocol: &Protocol, path: &str, state: &Value) -> Result<Value> {
    let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
    let mut html = Html::with_capacity(1024);
    handler.render(
        protocol,
        state,
        &RenderOptions::new("index.html", path),
        &mut html,
    )?;
    let (_, data) = html
        .output
        .split_once("id=\"webui-data\"")
        .context("bootstrap script")?;
    let (_, json) = data.split_once('>').context("bootstrap payload")?;
    let (json, _) = json.split_once("</script>").context("bootstrap end")?;
    Ok(serde_json::from_str::<Value>(json)?["state"].take())
}
