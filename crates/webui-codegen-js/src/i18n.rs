// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Ahead-of-time JavaScript SSR runtime and callsite emitter for `Fragment::Message`.
//!
//! A localized renderer binds the module's prepared programs once per response.
//! Only the positional operands come from the current request and lexical scope.

mod input;
mod prepare;

pub(crate) use input::emit_input_expr;

use std::fmt::Write as _;

use webui_protocol::i18n::{MessageUse, MessageValue};

use crate::analyze::AnalyzedProtocol;
use crate::expr::{KeyPool, LexicalScope};

/// Emit the compiled-message SSR runtime helpers.
///
/// Only called when `analyzed.flags.has_messages` is `true`.
pub(crate) fn emit_i18n_runtime(out: &mut String, analyzed: &AnalyzedProtocol<'_>) {
    prepare::emit(out, analyzed);
    if !analyzed.flags.has_message_paths {
        return;
    }
    input::emit_helpers(out);
    if analyzed.hydration {
        input::emit_projection(out);
    }
    out.push_str(
        r#"function _i18nVal(v, slot, idx) {
  if (typeof v === "string") return v;
  if (v === undefined || v === null) return "";
  const t = typeof v;
  if (t === "number") {
    if (Number.isFinite(v)) return "" + v;
    throw new Error("invalid non-finite i18n argument at slot " + slot + " arg " + idx);
  }
  if (t === "boolean" || t === "bigint") return "" + v;
  throw new Error("non-scalar i18n argument at slot " + slot + " arg " + idx);
}
function _imd(ctx, slot) {
  let prog = ctx.i18n[slot];
  if (typeof prog === "string") return prog;
  if (!Array.isArray(prog)) {
    const count = arguments[2 + prog.n];
    if (!Number.isSafeInteger(count) || count < 0) {
      throw new Error("invalid i18n plural count at slot " + slot + " arg " + prog.n + ": expected a nonnegative safe integer");
    }
    prog = prog.exact?.get(count) ?? prog.categories?.[prog.rules.select(count)] ?? prog.other;
    if (typeof prog === "string") return prog;
  }
  let out = prog[0];
  for (let i = 1; i < prog.length; i += 2) {
    const idx = prog[i];
    out += _i18nVal(arguments[2 + idx], slot, idx) + prog[i + 1];
  }
  return out;
}
"#,
    );
}

/// Emit a JS expression that formats `msg` using positional arguments (zero
/// per-call array allocations).
///
/// - When `escaped` is `true`, emits HTML-escaped output for text nodes.
/// - When `escaped` is `false`, emits unescaped plain text
///   for attribute templates (which escape once when writing the attribute and
///   forward unescaped strings to component props).
/// - Constant `Text`/`Number` arguments are already folded into the prepared
///   locale pack by the release compiler, so `void 0` is emitted for interior
///   constant positions and trailing constant positions are omitted.
#[must_use]
pub(crate) fn emit_message_expr(
    msg: &MessageUse,
    scope: &LexicalScope<'_>,
    keys: &mut KeyPool,
    escaped: bool,
) -> String {
    let last_path = msg
        .args
        .iter()
        .rposition(|arg| matches!(arg.value, MessageValue::Path(_)));

    let Some(last_idx) = last_path else {
        return if escaped {
            format!("_e(ctx.i18n[{}])", msg.slot)
        } else {
            format!("ctx.i18n[{}]", msg.slot)
        };
    };

    let mut expr = String::with_capacity(28 + (last_idx + 1) * 16);
    if escaped {
        expr.push_str("_e(");
    }
    let _ = write!(expr, "_imd(ctx,{}", msg.slot);
    for arg in &msg.args[..=last_idx] {
        expr.push(',');
        match &arg.value {
            MessageValue::Path(path) => {
                expr.push_str(&emit_input_expr(path, scope, keys));
            }
            MessageValue::Text(_) | MessageValue::Number(_) => {
                expr.push_str("void 0");
            }
        }
    }
    expr.push(')');
    if escaped {
        expr.push(')');
    }
    expr
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use std::io::Write as _;
    use std::process::{Command, Stdio};

    use webui_protocol::i18n::{MessageArg, MessageUse, MessageValue, MAX_MESSAGE_ARGS};
    use webui_protocol::web_ui_fragment::Fragment;
    use webui_protocol::{
        ComponentData, ConditionExpr, FragmentList, InitialStateStrategy, StateProjectionMode,
        WebUIFragment, WebUIFragmentAttribute, WebUIFragmentBoundary, WebUIFragmentFor,
        WebUIProtocol, WebUiFragmentRoute,
    };

    use crate::{emit, CodegenError, JsSsrOptions, JsSsrPlugin};

    fn msg_frag(slot: u32, key: &str, args: Vec<MessageArg>) -> WebUIFragment {
        WebUIFragment {
            fragment: Some(Fragment::Message(Box::new(MessageUse {
                key: key.to_owned(),
                args,
                slot,
            }))),
        }
    }

    fn path_arg(name: &str, path: &str) -> MessageArg {
        MessageArg {
            name: name.to_owned(),
            value: MessageValue::Path(path.to_owned()),
        }
    }

    fn text_arg(name: &str, text: &str) -> MessageArg {
        MessageArg {
            name: name.to_owned(),
            value: MessageValue::Text(text.to_owned()),
        }
    }

    fn num_arg(name: &str, num: &str) -> MessageArg {
        MessageArg {
            name: name.to_owned(),
            value: MessageValue::Number(num.to_owned()),
        }
    }

    fn run_node_with_module(esm_source: &str, test_script: &str) -> serde_json::Value {
        let source = serde_json::to_string(esm_source).expect("encode module source");
        let driver = format!(
            "import assert from 'node:assert/strict';\nconst url = 'data:text/javascript;base64,'+Buffer.from({source}).toString('base64');\nconst mod = await import(url);\n{test_script}\n"
        );
        let mut child = Command::new("node")
            .arg("--input-type=module")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("node must be available to execute AOT JS SSR parity tests");
        child
            .stdin
            .as_mut()
            .expect("stdin")
            .write_all(driver.as_bytes())
            .expect("write driver");
        let output = child.wait_with_output().expect("wait node");
        assert!(
            output.status.success(),
            "node failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).expect("valid JSON stdout from node")
    }

    fn page(body: Vec<WebUIFragment>, boundary: bool) -> WebUIProtocol {
        let mut proto = WebUIProtocol {
            build_id: "page".into(),
            ..Default::default()
        };
        let mut fragments = vec![
            WebUIFragment::raw("<html><head>"),
            WebUIFragment::signal("}}}webui:head_start", true),
            WebUIFragment::raw("</head><body>"),
        ];
        if boundary {
            fragments.push(WebUIFragment {
                fragment: Some(Fragment::Boundary(Box::new(WebUIFragmentBoundary {
                    declaration_id: 0,
                    owner_fragment_id: "index.html".into(),
                    name: "main".into(),
                    ..Default::default()
                }))),
            });
        }
        fragments.extend(body);
        if boundary {
            fragments.push(WebUIFragment {
                fragment: Some(Fragment::BoundaryEnd(0)),
            });
        }
        fragments.push(WebUIFragment::signal("}}}webui:body_end", true));
        fragments.push(WebUIFragment::raw("</body></html>"));
        proto.fragments.insert(
            "index.html".into(),
            FragmentList {
                fragments,
                contains_boundary: boundary,
            },
        );
        proto
    }

    #[test]
    fn no_i18n_protocol_emits_zero_i18n_helpers() {
        for boundary in [false, true] {
            let proto = page(vec![WebUIFragment::signal("title", false)], boundary);
            let module =
                crate::JsSsrModule::from_protocol(&proto, &JsSsrOptions::default()).expect("emit");
            let js = &module.code;
            assert!(!module.declaration.contains("Locale"));
            for helper in [
                "export function prepareLocalePack",
                "_localePacks",
                "_requireLocalePack",
                "_preparePhrase",
                "_preparePlural",
                "_IM_SLOTS",
                "_IM_ARGS",
                "_inputValue",
                "_inputPath",
                "_inputScoped",
                "Intl.PluralRules",
                "_PR_CACHE",
                "_i18nVal",
                "_ims(",
                "_imd(",
            ] {
                assert!(!js.contains(helper), "unexpected {helper}");
            }
            let result = run_node_with_module(
                js,
                r#"
const error = /\$webui\.i18n/;
const legacy = {title:"changed", $webui:{i18n:null}};
const encoded = JSON.stringify(legacy);
const invalid = [legacy, encoded, new TextEncoder().encode(encoded),
  {$webui:{toJSON(key) { assert.equal(key, "$webui"); return {i18n:null}; }}},
  {$webui:{i18n:{messages:["stale"]}}},
  {$webui:{get i18n() { throw new Error("must not read removed member"); }}}];
const session = mod.streamResponse();
for (const input of invalid) {
  assert.throws(() => mod.render(input), error);
  assert.throws(() => mod.renderToBytes(input), error);
  assert.throws(() => mod.renderPartial(input), error);
  assert.throws(() => mod.renderStreaming(input, assert.fail), error);
  assert.throws(() => session.start(input), error);
}
let calls = 0;
const state = {title:"original", nested:legacy, $webui:{toJSON(key) {
  assert.equal(key, "$webui");
  calls++;
  return {bodyEnd:"<!--ok-->"};
}}};
assert.ok(mod.render(state).includes("<!--ok-->"));
assert.equal(calls, 1);
const start = session.start(state);
const decode = bytes => new TextDecoder().decode(bytes);
let html = decode(start.bytes);
if (start.boundary) {
  const id = start.boundary.instanceId;
  for (const input of invalid) assert.throws(() => session.resume(id, input), error);
  html += decode(session.resumeCurrent(id, "updatable").bytes);
  for (const input of invalid) assert.throws(() => session.update(id, input), error);
  const update = decode(session.update(id, {title:"fresh"}));
  assert.ok(update.includes("[1,2,"), update);
  html += decode(session.advance().bytes);
}
assert.ok(html.includes("original") && html.includes("<!--ok-->"), html);
assert.equal(calls, 2);
console.log(JSON.stringify("prepareLocalePack" in mod));
"#,
            );
            assert_eq!(result, false);
        }
    }

    #[test]
    fn converted_operands_do_not_force_a_snapshot_of_unprojected_state() {
        let mut proto = page(
            vec![msg_frag(0, "files", vec![path_arg("", "count")])],
            false,
        );
        proto.initial_state_strategy = InitialStateStrategy::Components as i32;
        let js = emit(&proto, &JsSsrOptions::default()).expect("emit");
        let result = run_node_with_module(
            &js,
            r#"
const localePack = mod.prepareLocalePack({id:"page", locale:"en", messages:[["", 0, " files"]]});
const unused = {toJSON() { throw new Error("unprojected state must stay borrowed"); }};
const html = mod.render({count:new Number(7), unused, $webui:{unused}}, {localePack});
console.log(JSON.stringify(html));
"#,
        );
        assert!(result.as_str().expect("html").contains("7 files"));
    }

    #[test]
    fn buffered_message_inputs_use_the_same_json_values_as_bootstrap_and_boundary_streams() {
        let proto = page(
            vec![
                WebUIFragment::raw("<main>"),
                msg_frag(0, "files", vec![path_arg("", "customer.count")]),
                WebUIFragment::raw("|"),
                msg_frag(1, "text", vec![path_arg("", "customer.profile.name")]),
                WebUIFragment::raw("|"),
                msg_frag(
                    1,
                    "text",
                    vec![path_arg("", "customer.profile.name.length")],
                ),
                WebUIFragment::raw("|"),
                msg_frag(1, "text", vec![path_arg("", "nickname.length")]),
                WebUIFragment::raw("</main>"),
            ],
            true,
        );
        let js = emit(&proto, &JsSsrOptions::default()).expect("emit");
        let result = run_node_with_module(
            &js,
            r#"
const localePack = mod.prepareLocalePack({id:"page", locale:"en",
  messages:[{n:0, "=0":"zero", one:"one", other:"many"}, ["", 0, ""]]});
const opts = {localePack};
const direct = mod.render({customer:{count:0, toJSON(){ return {count:1}; }}}, opts);
assert.ok(direct.includes("<main>one|") && direct.includes('"customer":{"count":1}'), direct);
const expected = {customer:{count:1, profile:{name:"Bé"}}, nickname:"Ω"};
const plain = mod.render(expected, opts);
assert.ok(plain.includes("<main>one|Bé|3|2</main>"), plain);
assert.ok(plain.includes('"customer":{"count":1'), plain);
for (const render of [
  input => mod.render(input, opts),
  input => new TextDecoder().decode(mod.renderToBytes(input, opts)),
  input => {
    let html = "";
    mod.renderStreaming(input, c => html += new TextDecoder().decode(c), opts);
    return html;
  },
]) {
  let root = 0, custom = 0, profile = 0, leaf = 0;
  const name = {toJSON(key) { assert.equal(key, "name"); leaf++; return new String("Bé"); }};
  const customer = Object.freeze({count:0, profile:{name:"raw"}, toJSON(key) {
    assert.equal(key, "customer");
    custom++;
    return {count:new Number(1), profile:{name, toJSON(key) {
      assert.equal(key, "profile"); profile++; return this;
    }}};
  }});
  const input = {customer, nickname:new String("Ω"), toJSON(k) {
    assert.equal(k, ""); root++; return this;
  }};
  const html = render(input);
  assert.equal(html, render(expected));
  assert.deepEqual([root, custom, profile, leaf], [1, 1, 1, 1]);
  assert.equal(customer.count, 0);
}
console.log(JSON.stringify(true));
"#,
        );
        assert_eq!(result, true);
    }

    #[test]
    fn message_inputs_normalize_collection_row_and_forwarded_property_at_the_source_key() {
        let mut proto = page(
            vec![WebUIFragment {
                fragment: Some(Fragment::ForLoop(Box::new(WebUIFragmentFor {
                    collection: "group.rows".into(),
                    item: "row".into(),
                    fragment_id: "body".into(),
                    ..Default::default()
                }))),
            }],
            false,
        );
        proto.fragments.insert(
            "body".into(),
            FragmentList {
                fragments: vec![
                    msg_frag(0, "files", vec![path_arg("", "row.source.count")]),
                    WebUIFragment::raw("<my-card"),
                    WebUIFragment {
                        fragment: Some(Fragment::Attribute(Box::new(WebUIFragmentAttribute {
                            name: "person".into(),
                            value: "row.source".into(),
                            attr_start: true,
                            complex: true,
                            ..Default::default()
                        }))),
                    },
                    WebUIFragment::raw(">"),
                    WebUIFragment::component("my-card"),
                    WebUIFragment::raw("</my-card>"),
                ],
                ..Default::default()
            },
        );
        proto
            .components
            .insert("my-card".into(), ComponentData::default());
        proto.fragments.insert(
            "my-card".into(),
            FragmentList {
                fragments: vec![msg_frag(0, "files", vec![path_arg("", "person.count")])],
                ..Default::default()
            },
        );
        let js = emit(&proto, &JsSsrOptions::default()).expect("emit");
        let result = run_node_with_module(
            &js,
            r#"
const opts = {localePack:mod.prepareLocalePack({id:"page", locale:"en",
  messages:[{n:0, one:"one", other:"many"}]})};
const expected = {group:{rows:[{source:{count:1}}, {source:{count:2}}]}};
const calls = [];
const row = {source:{count:0}, toJSON(index) {
  calls.push(index);
  return {source:{count:0, toJSON(key) { calls.push(key); return {count:Number(index)+1}; }}};
}};
const input = {group:{rows:{toJSON(key) { calls.push(key); return [row,row]; }}}};
const rendered = mod.render(input, opts);
assert.equal(rendered, mod.render(expected, opts));
assert.deepEqual(calls, ["rows", "0", "source", "1", "source"]);
console.log(JSON.stringify(rendered));
"#,
        );
        assert!(result.as_str().expect("html").contains("one<my-card>one"));
    }

    #[test]
    fn all_literal_operands_need_neither_formatters_nor_plural_rules() {
        let mut protocol = WebUIProtocol {
            build_id: "literal".into(),
            ..Default::default()
        };
        protocol.fragments.insert(
            "index.html".into(),
            FragmentList {
                fragments: vec![msg_frag(0, "files", vec![num_arg("", "2")])],
                ..Default::default()
            },
        );
        let js = emit(&protocol, &JsSsrOptions::default()).expect("emit");
        assert!(!js.contains("_imd("));
        assert!(!js.contains("Intl.PluralRules"));
        let rendered = run_node_with_module(
            &js,
            r#"
const server = {id:"literal",locale:"en",messages:["A & B"]};
const localePack = mod.prepareLocalePack(server);
assert.ok(Object.isFrozen(localePack));
assert.throws(() => mod.prepareLocalePack({...server, messages:[["",0,""]]}), /static/);
assert.throws(() => mod.render({}, {localePack:server}), /prepareLocalePack/);
assert.throws(() => mod.render({}, {localePack:{...localePack}}), /prepareLocalePack/);
const other = await import(url + '#other');
assert.throws(() => other.render({}, {localePack}), /prepareLocalePack/);
server.messages[0] = "Mutated";
console.log(JSON.stringify(mod.render({}, {localePack})));
"#,
        );
        assert_eq!(rendered, "A &amp; B");
    }

    #[test]
    fn rejects_message_with_too_many_arguments() {
        let mut proto = WebUIProtocol::default();
        let args = (0..=MAX_MESSAGE_ARGS)
            .map(|i| path_arg(&format!("a{i}"), "x"))
            .collect();
        proto.fragments.insert(
            "index.html".to_owned(),
            FragmentList {
                fragments: vec![msg_frag(0, "too.many", args)],
                contains_boundary: false,
            },
        );
        let err = emit(&proto, &JsSsrOptions::default()).unwrap_err();
        assert!(matches!(err, CodegenError::InvalidProtocol(_)));
        assert!(err.to_string().contains("exceeding the maximum"));
    }

    #[test]
    fn rejects_sparse_or_inconsistent_message_slot_contracts() {
        for fragments in [
            vec![msg_frag(u32::MAX, "sparse", vec![])],
            vec![
                msg_frag(0, "name", vec![path_arg("", "user")]),
                msg_frag(0, "name", vec![text_arg("", "constant")]),
            ],
        ] {
            let mut proto = WebUIProtocol {
                build_id: "invalid".into(),
                ..Default::default()
            };
            proto.fragments.insert(
                "index.html".into(),
                FragmentList {
                    fragments,
                    ..Default::default()
                },
            );
            let err = emit(&proto, &JsSsrOptions::default()).unwrap_err();
            assert!(matches!(err, CodegenError::InvalidProtocol(_)));
            assert!(err.to_string().contains("message slot"));
        }
    }

    #[test]
    fn shared_slot_keeps_the_last_live_operand_at_each_lexical_site() {
        let mut proto = WebUIProtocol {
            build_id: "shared".into(),
            ..Default::default()
        };
        let site = |path| {
            let mut args: Vec<_> = (0..MAX_MESSAGE_ARGS - 1)
                .map(|i| text_arg(&format!("a{i:02}"), "folded"))
                .collect();
            args.push(path_arg("z", path));
            msg_frag(0, "shared", args)
        };
        proto.fragments.insert(
            "index.html".into(),
            FragmentList {
                fragments: vec![site("first"), site("second")],
                ..Default::default()
            },
        );
        let bytes = proto.to_bytes().expect("encode");
        let module =
            crate::JsSsrModule::from_bytes(&bytes, &JsSsrOptions::default()).expect("emit");
        let dts = &module.declaration;
        assert!(dts.contains("readonly [preparedLocalePackBrand]: never;"));
        assert!(dts.contains("export function prepareLocalePack("));
        assert!(dts.contains("localePack: PreparedLocalePack;"));
        assert!(dts.contains("RenderOptions extends LocaleOptions"));
        assert!(dts.contains("StreamOptions extends LocaleOptions"));
        assert!(dts.contains("options: LocaleOptions,"));
        assert!(!dts.contains("options?:"));
        let html = run_node_with_module(
            &module.code,
            r#"
const server = {id:"shared", locale:"en", messages:[["", 15, "!"]]};
const localePack = mod.prepareLocalePack(server);
server.messages[0][1] = 0;
console.log(JSON.stringify(mod.render({first:"A", second:"B"}, {localePack})));
"#,
        );
        assert_eq!(html, "A!B!");
    }

    #[test]
    fn emits_positional_calls_with_void_zero_for_interior_constants_and_no_arrays() {
        let mut proto = WebUIProtocol {
            build_id: "b1".to_owned(),
            ..Default::default()
        };
        proto.fragments.insert(
            "index.html".to_owned(),
            FragmentList {
                fragments: vec![
                    msg_frag(0, "static.label", vec![text_arg("", "hi")]),
                    msg_frag(
                        1,
                        "mixed.args",
                        vec![
                            text_arg("a", "const"),
                            path_arg("b", "user.name"),
                            num_arg("c", "42"),
                        ],
                    ),
                ],
                contains_boundary: false,
            },
        );
        let js = emit(&proto, &JsSsrOptions::default()).expect("emit");
        assert!(js.contains("_e(ctx.i18n[0])"));
        assert!(js.contains("_e(_imd(ctx,1,void 0,"));
        // Trailing constant `c` is omitted rather than passing an extra `void 0`.
        assert!(!js.contains("void 0,void 0)"));
        // No 16-arg pass-through wrappers emitted.
        assert!(!js.contains("a15"));

        let html = run_node_with_module(
            &js,
            r#"
const pack = (message, locale = "zh-Hant-TW") => ({id:"b1", locale, messages:["", message]});
const prepare = (message, locale) => mod.prepareLocalePack(pack(message, locale));
assert.throws(() => mod.prepareLocalePack("{"), /JSON/);
assert.throws(() => mod.prepareLocalePack({server: pack("ok")}), /id/);
assert.throws(() => mod.prepareLocalePack({...pack("ok"), messages:[""]}), /slot/);
assert.throws(() => mod.prepareLocalePack({...pack("ok"), messages:["", "", ""]}), /slot/);
for (const locale of ["en_US", "en-", "zh-Hant-TW-u", "en-1234", "en-4a"]) {
  assert.throws(() => prepare("", locale), /locale/);
}
for (const arg of [0, 2, 3, 16, 33, -1, 1.5, "1", null]) {
  assert.throws(() => prepare(["", arg, ""]), /arg index/);
  assert.throws(() => prepare({n:arg, other:""}), /selector/);
  assert.throws(() => prepare({n:1, other:"", one:["", arg, ""]}), /arg index/);
}
for (const key of ["any", "=", "=01", "=-0", "=+1", "=1.5", "=9007199254740992", "__proto__"]) {
  assert.throws(() => prepare({n:1, other:"", [key]:"ignored"}), /branch/);
}
for (const invalid of [null, false, 2, [], [false], ["", 1, []], {n:1, other:"nested"}]) {
  assert.throws(() => prepare({n:1, other:"", "=0":invalid}), /slot 1/);
}
assert.throws(() => prepare({other:""}), /selector/);
assert.throws(() => prepare({n:1, other:""}, "zz"), /plural rules/);
const plural = {n:1, other:["other ",1,""], "=0":"", "=1":"exact", one:"category", "=9007199254740991":"max"};
const localePack = prepare(plural, "en-US");
plural.n = 0;
plural.other[0] = "mutated";
plural["=1"] = "mutated";
const format = name => mod.render({user:{name}}, {localePack});
assert.equal(format(-0), "");
assert.equal(format(1.0), "exact");
assert.equal(format(Number.MAX_SAFE_INTEGER), "max");
console.log(JSON.stringify(format(2)));
"#,
        );
        assert_eq!(html, "other 2");
    }

    #[test]
    fn ssr_message_formatting_escaping_plurals_loops_and_component_props() {
        let mut proto = WebUIProtocol {
            build_id: "build-i18n-1".to_owned(),
            ..Default::default()
        };
        proto.components.insert(
            "info-card".to_owned(),
            ComponentData {
                ..Default::default()
            },
        );
        // Template attribute fragment for `<info-card title="Pre: {{@greet name=user}}">`
        proto.fragments.insert(
            "attr_title".to_owned(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("Pre: "),
                    msg_frag(
                        1,
                        "greet",
                        vec![
                            text_arg("const_prefix", "ignored"),
                            path_arg("name", "user"),
                        ],
                    ),
                ],
                contains_boundary: false,
            },
        );
        // `<info-card>` reads its `title` prop twice (exercises hoisted local root)
        // and formats a message using both the prop and a fallback global state key.
        proto.fragments.insert(
            "info-card".to_owned(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<section><h2>"),
                    WebUIFragment::signal("title", false),
                    WebUIFragment::raw("</h2><p>"),
                    msg_frag(
                        2,
                        "card.summary",
                        vec![path_arg("a", "title"), path_arg("b", "globalTag")],
                    ),
                    WebUIFragment::raw("</p></section>"),
                ],
                contains_boundary: false,
            },
        );
        // Inline `<for>` loop body
        proto.fragments.insert(
            "loop_row".to_owned(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<li>"),
                    msg_frag(
                        3,
                        "files.count",
                        vec![
                            path_arg("count", "item.count"),
                            path_arg("owner", "item.name"),
                        ],
                    ),
                    WebUIFragment::raw("</li>"),
                ],
                contains_boundary: false,
            },
        );
        // Inline `<if>` branch, selected independently for each request.
        proto.fragments.insert(
            "if_branch".to_owned(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<em>"),
                    msg_frag(0, "static.banner", vec![]),
                    WebUIFragment::raw("</em>"),
                ],
                contains_boundary: false,
            },
        );
        proto.fragments.insert(
            "index.html".to_owned(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<div>"),
                    WebUIFragment::if_cond(ConditionExpr::identifier("showBanner"), "if_branch"),
                    WebUIFragment::raw("<info-card"),
                    WebUIFragment {
                        fragment: Some(Fragment::Attribute(Box::new(WebUIFragmentAttribute {
                            name: "title".to_owned(),
                            template: "attr_title".to_owned(),
                            attr_start: true,
                            ..Default::default()
                        }))),
                    },
                    WebUIFragment::raw(">"),
                    WebUIFragment::component("info-card"),
                    WebUIFragment::raw("</info-card><ul>"),
                    WebUIFragment {
                        fragment: Some(Fragment::ForLoop(Box::new(WebUIFragmentFor {
                            collection: "rows".to_owned(),
                            item: "item".to_owned(),
                            fragment_id: "loop_row".to_owned(),
                            ..Default::default()
                        }))),
                    },
                    WebUIFragment::raw("</ul></div>"),
                ],
                contains_boundary: false,
            },
        );

        let js = emit(
            &proto,
            &JsSsrOptions {
                default_entry: "index.html".to_owned(),
                plugin: JsSsrPlugin::None,
            },
        )
        .expect("emit");

        let result = run_node_with_module(
            &js,
            r#"
const packEn = {
  id: "build-i18n-1",
  locale: "en",
  messages: [
    "Alert <1> & \"ok\"",
    ["Hi ", 1, " & ", 1, "!"],
    ["[", 0, " | ", 1, "]"],
    {
      n: 0,
      "=0": ["No files for ", 1, ""],
      one: ["", 0, " file for ", 1, ""],
      other: ["", 0, " files for ", 1, ""],
    },
  ],
};
const state = {
  showBanner: true,
  user: "<Ada & \"Bob\">",
  globalTag: "v1/2",
  rows: [
    { name: "Alice", count: 0 },
    { name: "Bob", count: 1 },
    { name: "Cara", count: 5 },
    { name: null, count: 2 },
  ],
  $webui: { bodyEnd: "<!-- end -->" },
};
const options = {localePack: mod.prepareLocalePack(packEn)};
const html = mod.render(state, options);
const bytesHtml = new TextDecoder().decode(mod.renderToBytes(JSON.stringify(state), options));
const { runInNewContext } = await import("node:vm");
let conversions = 0;
const custom = mod.render({
  ...state,
  user: { toJSON(k) { if (k !== "user") throw new Error(k); conversions++; return state.user; } },
  rows: [
    { name: new String("Alice"), count: { toJSON(k) { if (k !== "count") throw new Error(k); return 0; } } },
    { name: "Bob", count: runInNewContext("new Number(1)") },
    { name: "Cara", count: new Number(5) },
    { name: null, count: 2 },
  ],
}, options);
if (custom !== html || conversions !== 1) throw new Error("buffered message normalization differs from JSON");
const partial = JSON.parse(mod.renderPartial(state, "index.html", "/", "", options));
assert.ok(!JSON.stringify(partial).includes("No files for"));

// Polish plural rules (`few` for 2..4, `many` for 5)
const packPl = {
  id: "build-i18n-1",
  locale: "pl",
  messages: [
    "Baner",
    ["Cześć ", 1, ""],
    ["", 0, ""],
    {
      n: 0,
      "=0": "Brak plików",
      one: ["", 0, " plik"],
      few: ["", 0, " pliki"],
      many: ["", 0, " plików"],
      other: ["", 0, " pliku"],
    },
  ],
};
const plHtml = mod.render({
  showBanner: false,
  user: "Jan",
  globalTag: "",
  rows: [{ name: "a", count: 1 }, { name: "b", count: 3 }, { name: "c", count: 5 }],
}, {localePack: mod.prepareLocalePack(JSON.stringify(packPl))});
assert.equal(mod.render(state, options), html);

// Strict Rust-parity error cases
function captureErr(fn) {
  try { fn(); return null; } catch (e) { return e.message; }
}
const prepare = patch => mod.prepareLocalePack({...packEn, ...patch});
const plural = program => prepare({messages: [...packEn.messages.slice(0,3), program]});
const parts = program => prepare({messages: ["", program, "", ""]});
const row = data => mod.render({...state, rows: [data]}, options);
const user = user => mod.render({...state, user}, options);
assert.equal(user(undefined), user(null));
for (const [value, text] of [[false,"false"], [-0,"0"], [1e-7,"1e-7"], [1e-6,"0.000001"], [1e20,"100000000000000000000"], [1e21,"1e+21"]]) {
  assert.ok(user(value).includes("Hi " + text + " &amp; " + text + "!"));
}
const errors = {
  missingPack: captureErr(() => mod.render({ showBanner: true, user: "A", rows: [] })),
  nullPack: captureErr(() => mod.prepareLocalePack(null)),
  nonObjPack: captureErr(() => mod.prepareLocalePack('"bad"')),
  mismatch: captureErr(() => prepare({id:"wrong"})),
  emptyLocale: captureErr(() => prepare({locale:""})),
  badIntl: captureErr(() => prepare({locale:"not_a_valid_locale!!!"})),
  noOther: captureErr(() => plural({n:0, one:"x"})),
  evenParts: captureErr(() => parts(["only", 0])),
  oobIdx: captureErr(() => parts(["", 2, ""])),
  pluralMissing: captureErr(() => row({})),
  pluralNull: captureErr(() => row({count: null})),
  pluralStr: captureErr(() => row({count: "1"})),
  pluralNeg: captureErr(() => row({count: -1})),
  pluralFloat: captureErr(() => row({count: 1.5})),
  pluralUnsafe: captureErr(() => row({count: 9007199254740992})),
  nonScalarObj: captureErr(() => user({nested: 1})),
  nonScalarArr: captureErr(() => user([1, 2])),
  nonFiniteNum: captureErr(() => user(Number.NaN)),
};

console.log(JSON.stringify({ html, bytesEqual: html === bytesHtml, partialHasWebui: "$webui" in partial.state, plHtml, errors }));
"#,
        );

        let html = result["html"].as_str().expect("html");
        assert!(result["bytesEqual"].as_bool().expect("bytesEqual"));
        assert!(!result["partialHasWebui"]
            .as_bool()
            .expect("partialHasWebui"));

        // Static message escaped once in text
        assert!(html.contains("<em>Alert &lt;1&gt; &amp; &quot;ok&quot;</em>"));
        // Mixed attribute template escaped once on host element AND passed unescaped to prop
        // so component renders it escaped once (never `&amp;lt;`)
        assert!(html.contains(
            "title=\"Pre: Hi &lt;Ada &amp; &quot;Bob&quot;&gt; &amp; &lt;Ada &amp; &quot;Bob&quot;&gt;!\""
        ));
        assert!(html.contains(
            "<h2>Pre: Hi &lt;Ada &amp; &quot;Bob&quot;&gt; &amp; &lt;Ada &amp; &quot;Bob&quot;&gt;!</h2>"
        ));
        assert!(html.contains(
            "<p>[Pre: Hi &lt;Ada &amp; &quot;Bob&quot;&gt; &amp; &lt;Ada &amp; &quot;Bob&quot;&gt;! | v1&#x2F;2]</p>"
        ));
        assert!(!html.contains("&amp;lt;"));
        // Plurals: =0, one, other, and null interpolated text arg -> empty string
        assert!(html.contains("<li>No files for Alice</li>"));
        assert!(html.contains("<li>1 file for Bob</li>"));
        assert!(html.contains("<li>5 files for Cara</li>"));
        assert!(html.contains("<li>2 files for </li>"));

        // Polish CLDR plural categories
        let pl_html = result["plHtml"].as_str().expect("plHtml");
        assert!(pl_html.contains("<li>1 plik</li>"));
        assert!(pl_html.contains("<li>3 pliki</li>"));
        assert!(pl_html.contains("<li>5 plików</li>"));

        // Strict Rust-parity validation errors
        let errs = &result["errors"];
        assert!(errs["missingPack"]
            .as_str()
            .expect("missingPack")
            .contains("prepareLocalePack"));
        assert!(errs["nullPack"]
            .as_str()
            .expect("nullPack")
            .contains("must be an object"));
        assert!(errs["nonObjPack"]
            .as_str()
            .expect("nonObjPack")
            .contains("must be an object"));
        assert!(errs["mismatch"]
            .as_str()
            .expect("mismatch")
            .contains("id mismatch"));
        assert!(errs["emptyLocale"]
            .as_str()
            .expect("emptyLocale")
            .contains("locale"));
        assert!(
            errs["badIntl"].as_str().is_some(),
            "invalid Intl locale must throw"
        );
        assert!(errs["noOther"]
            .as_str()
            .expect("noOther")
            .contains("missing `other`"));
        assert!(errs["evenParts"]
            .as_str()
            .expect("evenParts")
            .contains("invalid i18n parts"));
        assert!(errs["oobIdx"]
            .as_str()
            .expect("oobIdx")
            .contains("invalid i18n arg index"));
        for k in [
            "pluralMissing",
            "pluralNull",
            "pluralStr",
            "pluralNeg",
            "pluralFloat",
            "pluralUnsafe",
        ] {
            assert!(
                errs[k]
                    .as_str()
                    .expect(k)
                    .contains("invalid i18n plural count"),
                "expected plural count error for {k}, got {:?}",
                errs[k]
            );
        }
        assert!(errs["nonScalarObj"]
            .as_str()
            .expect("nonScalarObj")
            .contains("non-scalar"));
        assert!(errs["nonScalarArr"]
            .as_str()
            .expect("nonScalarArr")
            .contains("non-scalar"));
        assert!(errs["nonFiniteNum"]
            .as_str()
            .expect("nonFiniteNum")
            .contains("non-finite"));
    }

    #[test]
    fn zero_boundary_stream_pins_handle_before_start_and_rejects_state_packs() {
        let mut proto = WebUIProtocol {
            build_id: "pinned".into(),
            ..Default::default()
        };
        proto.fragments.insert(
            "index.html".into(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<html><head>"),
                    WebUIFragment::signal("}}}webui:head_start", true),
                    WebUIFragment::raw("</head><body>"),
                    WebUIFragment::if_cond(ConditionExpr::identifier("show"), "if_branch"),
                    WebUIFragment::signal("}}}webui:body_end", true),
                    WebUIFragment::raw("</body></html>"),
                ],
                ..Default::default()
            },
        );
        proto.fragments.insert(
            "if_branch".into(),
            FragmentList {
                fragments: vec![msg_frag(0, "files", vec![path_arg("", "count")])],
                ..Default::default()
            },
        );
        let js = emit(&proto, &JsSsrOptions::default()).expect("emit");
        let result = run_node_with_module(
            &js,
            r#"
const server = {id:"pinned", locale:"es-419", messages:[{n:0, other:"First & only"}]};
const options = {localePack: mod.prepareLocalePack(server)};
const session = mod.streamResponse(options);
assert.ok(!mod.render({show:false, count:"ignored"}, options).includes("First"));
options.localePack = mod.prepareLocalePack({...server, messages:["Second"]});
const state = {show:true, count:2};
const error = /\$webui\.i18n.*prepareLocalePack/;
assert.throws(() => session.start({$webui:{i18n:null}}), error);
const first = session.start(state);
assert.ok(first.done);
let output;
mod.renderStreaming(state, c => output = new TextDecoder().decode(c), options);
assert.ok(output.includes("Second"));
assert.throws(() => mod.render({show:false}), /prepareLocalePack/);
assert.throws(() => mod.renderPartial(state), /prepareLocalePack/);
assert.throws(() => mod.streamResponse({localePack:server}), /prepareLocalePack/);
const invalid = {$webui:{i18n:server}};
assert.throws(() => mod.render(invalid), error);
const serialized = {$webui:{toJSON() { return {i18n:null}; }}};
for (const input of [invalid, serialized, {$webui:{i18n:null}}, JSON.stringify(invalid), new TextEncoder().encode(JSON.stringify(invalid))]) {
  assert.throws(() => mod.render(input, options), error);
  assert.throws(() => mod.renderToBytes(input, options), error);
  assert.throws(() => mod.renderPartial(input, undefined, undefined, undefined, options), error);
  assert.throws(() => mod.renderStreaming(input, assert.fail, options), error);
  assert.throws(() => mod.streamResponse(options).start(input), error);
}
console.log(JSON.stringify(new TextDecoder().decode(first.bytes)));
"#,
        );
        assert!(result.as_str().expect("html").contains("First &amp; only"));
    }

    #[test]
    fn streaming_and_projected_state_support_messages_and_strip_pack() {
        let mut proto = WebUIProtocol {
            build_id: "build-stream-i18n".to_owned(),
            initial_state_strategy: InitialStateStrategy::Components as i32,
            ..Default::default()
        };
        proto.components.insert(
            "home-view".to_owned(),
            ComponentData {
                hydration_mode: StateProjectionMode::Keys as i32,
                hydration_keys: vec!["kept".to_owned()],
                ..Default::default()
            },
        );
        proto.fragments.insert(
            "home-view".to_owned(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<main>"),
                    msg_frag(0, "home.msg", vec![path_arg("v", "msgOnlyRoot.label")]),
                    WebUIFragment::raw("</main>"),
                ],
                contains_boundary: false,
            },
        );
        proto.fragments.insert(
            "index.html".to_owned(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<!doctype html><html><head>"),
                    WebUIFragment::signal("}}}webui:head_start", true),
                    WebUIFragment::raw("</head><body>"),
                    WebUIFragment {
                        fragment: Some(Fragment::Boundary(Box::new(WebUIFragmentBoundary {
                            declaration_id: 0,
                            owner_fragment_id: "index.html".to_owned(),
                            name: "feed".to_owned(),
                            deferrable: true,
                            ..Default::default()
                        }))),
                    },
                    WebUIFragment {
                        fragment: Some(Fragment::Route(Box::new(WebUiFragmentRoute {
                            path: "/".to_owned(),
                            fragment_id: "home-view".to_owned(),
                            ..Default::default()
                        }))),
                    },
                    msg_frag(1, "feed.status", vec![path_arg("n", "feedCount")]),
                    WebUIFragment {
                        fragment: Some(Fragment::BoundaryEnd(0)),
                    },
                    WebUIFragment::signal("}}}webui:body_end", true),
                    WebUIFragment::raw("</body></html>"),
                ],
                contains_boundary: true,
            },
        );

        let js = emit(&proto, &JsSsrOptions::default()).expect("emit");
        // Verify message path root is recorded in fragment read roots for projected streaming.
        assert!(js.contains("\"msgOnlyRoot\""));
        assert!(js.contains("\"feedCount\""));

        let result = run_node_with_module(
            &js,
            r#"
const pack = {
  id: "build-stream-i18n",
  locale: "en",
  messages: [
    ["Home: ", 0, ""],
    { n: 0, "=0": "Empty feed", one: ["", 0, " item"], other: ["", 0, " items"] },
  ],
};
const state = {
  kept: "ok",
  msgOnlyRoot: { label: "Projected & Safe" },
  feedCount: 1,
  $webui: { bodyEnd: "<!-- initial -->" },
};

const localePack = mod.prepareLocalePack(pack);
const options = {localePack};
const error = /\$webui\.i18n.*prepareLocalePack/;
const invalid = {$webui:{get i18n() { throw new Error("should never read old pack"); }}};
assert.throws(() => mod.renderStreaming(invalid, assert.fail, options), error);
assert.throws(() => mod.renderStreaming(state, assert.fail), /prepareLocalePack/);
const chunks = [];
mod.renderStreaming(state, (c) => chunks.push(new TextDecoder().decode(c)), options);
const streamed = chunks.join("");

const session = mod.streamResponse(options);
options.localePack = mod.prepareLocalePack({...pack, messages:["Wrong language", "Wrong language"]});
assert.throws(() => session.start(invalid), error);
const s1 = session.start({ ...state, feedCount: new Number(1) });
const id = s1.boundary.instanceId;
assert.throws(() => session.resume(id, invalid), error);
assert.throws(() => session.resume(id, {$webui:{i18n:null}}), error);
assert.throws(() => session.resume(id, JSON.stringify({$webui:{i18n:pack}})), error);
const s2 = session.resume(s1.boundary.instanceId, {
  feedCount: 4,
  $webui: { bodyEnd: "<!-- updated -->" },
}, "updatable");
assert.throws(() => session.update(id, invalid), error);
assert.throws(() => session.update(id, {$webui:{toJSON() { return {i18n:null}; }}}), error);
assert.throws(() => session.update(id, JSON.stringify({$webui:{i18n:null}})), error);
assert.ok(session.update(id, {kept:"new value"}).length);
const s3 = session.advance();
const interactive =
  new TextDecoder().decode(s1.bytes) +
  new TextDecoder().decode(s2.bytes) +
  new TextDecoder().decode(s3.bytes);

const deferred = mod.streamResponse({localePack});
const waiting = deferred.start({...state, feedCount:null});
deferred.advance();
assert.equal(deferred.deferredCount(), 1);
assert.throws(() => deferred.resume(waiting.boundary.instanceId, invalid), error);
const patch = deferred.resume(waiting.boundary.instanceId, {feedCount:3});
assert.ok(new TextDecoder().decode(patch.bytes).includes("3 items"));
assert.ok(deferred.advance().done);

const failing = mod.streamResponse({localePack});
const pending = failing.start({...state, feedCount:"not a number"});
assert.throws(() => failing.resumeCurrent(pending.boundary.instanceId), /plural count/);
assert.throws(() => failing.advance(), /poisoned/);
console.log(JSON.stringify({ streamed, interactive, done: s3.done }));
"#,
        );

        let streamed = result["streamed"].as_str().expect("streamed");
        let interactive = result["interactive"].as_str().expect("interactive");
        assert!(result["done"].as_bool().expect("done"));
        assert!(streamed.contains("<main>Home: Projected &amp; Safe</main>"));
        assert!(streamed.contains("1 item"));
        assert!(interactive.contains("<main>Home: Projected &amp; Safe</main>"));
        assert!(interactive.contains("4 items"));
        assert!(interactive.contains("<!-- updated -->"));
        // Server i18n pack must NEVER leak into streamed client bootstrap/checkpoints!
        assert!(!streamed.contains("$webui"));
        assert!(!streamed.contains("Empty feed"));
        assert!(!interactive.contains("$webui"));
        assert!(!interactive.contains("Empty feed"));
    }
}
