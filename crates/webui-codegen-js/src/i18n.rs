// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Ahead-of-time JavaScript SSR runtime and callsite emitter for `Fragment::Message`.
//!
//! Emits zero-dependency JS helpers only when a protocol
//! contains at least one `Fragment::Message`. Prepared server locale packs are
//! read from the reserved host input `state.$webui.i18n` (stripped from all
//! emitted client state) and validated against `_BUILD_ID`.

use std::fmt::Write as _;

use webui_protocol::i18n::{MessageUse, MessageValue};

use crate::expr::{emit_resolve_expr, KeyPool, LexicalScope};
use crate::js_str::push_js_string;

/// Emit the compiled-message SSR runtime helpers.
///
/// Only called when `analyzed.flags.has_messages` is `true` so non-localized
/// protocols keep byte-identical output.
pub(crate) fn emit_i18n_runtime(out: &mut String, has_paths: bool) {
    out.push_str(
        r#"function _i18nSource(s) {
  return _isObj(s) && _h(s, "$webui") ? s.$webui : null;
}
function _i18nPack(ctx, s) {
  if (ctx.i18n !== null) return ctx.i18n;
  const w = ctx.str ? ctx.i18nSource : _i18nSource(s);
  if (!_isObj(w) || !_h(w, "i18n") || w.i18n === null || w.i18n === undefined) {
    throw new Error("missing i18n pack in state.$webui.i18n");
  }
  if (!_isObj(w.i18n)) {
    throw new Error("invalid i18n pack: state.$webui.i18n must be an object");
  }
  const p = w.i18n;
  if (typeof p.id !== "string") {
    throw new Error("invalid i18n pack: missing string `id`");
  }
  if (p.id !== _BUILD_ID) {
    throw new Error("i18n pack id mismatch: expected " + _BUILD_ID + ", got " + p.id);
  }
  if (typeof p.locale !== "string" || p.locale.length === 0) {
    throw new Error("invalid i18n pack: missing non-empty string `locale`");
  }
  if (!Array.isArray(p.messages)) {
    throw new Error("invalid i18n pack: missing `messages` array");
  }
  ctx.i18n = p;
  return p;
}
function _ims(ctx, s, slot) {
  return _e(_imr(ctx, s, slot));
}
function _imr(ctx, s, slot) {
  const text = _i18nPack(ctx, s).messages[slot];
  if (typeof text === "string") return text;
"#,
    );
    if !has_paths {
        out.push_str("  throw new Error(\"expected a static i18n message at slot \" + slot);\n}\n");
        return;
    }
    out.push_str(
        r#"  return _imd(ctx, s, slot);
}
let _PR_CACHE;
function _i18nPr(locale) {
  const cache = _PR_CACHE ??= new Map();
  let pr = cache.get(locale);
  if (pr === undefined) {
    if (!Intl.PluralRules.supportedLocalesOf(locale).length) {
      throw new Error("No cardinal plural rules for " + locale);
    }
    if (cache.size >= 64) cache.delete(cache.keys().next().value);
    pr = new Intl.PluralRules(locale);
    cache.set(locale, pr);
  }
  return pr;
}
function _i18nVal(v, slot, idx) {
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
function _imd(ctx, s, slot) {
  const p = _i18nPack(ctx, s);
  if (slot < 0 || slot >= p.messages.length) {
    throw new Error("i18n message slot out of range: " + slot);
  }
  let prog = p.messages[slot];
  if (typeof prog === "string") return prog;
  const argc = arguments.length - 3;
  if (_isObj(prog)) {
    if (!_h(prog, "n")) {
      throw new Error("missing i18n plural selector `n` at slot " + slot);
    }
    const nIdx = prog.n;
    if (typeof nIdx !== "number" || !Number.isInteger(nIdx) || nIdx < 0 || nIdx >= argc || nIdx >= 16) {
      throw new Error("invalid i18n plural selector at slot " + slot);
    }
    const raw = arguments[3 + nIdx];
    if (!Number.isSafeInteger(raw) || raw < 0) {
      throw new Error("invalid i18n plural count at slot " + slot + " arg " + nIdx);
    }
    const count = raw;
    const exact = "=" + count;
    let branch;
    if (_h(prog, exact)) {
      branch = prog[exact];
    } else {
      const cat = _i18nPr(p.locale).select(count);
      if (_h(prog, cat)) {
        branch = prog[cat];
      } else if (_h(prog, "other")) {
        branch = prog.other;
      } else {
        throw new Error("invalid i18n plural program missing `other` at slot " + slot);
      }
    }
    if (typeof branch === "string") return branch;
    if (!Array.isArray(branch)) {
      throw new Error("invalid i18n plural branch at slot " + slot);
    }
    prog = branch;
  }
  if (!Array.isArray(prog)) {
    throw new Error("invalid i18n program at slot " + slot);
  }
  const len = prog.length;
  if ((len & 1) === 0) throw new Error("invalid i18n parts program at slot " + slot);
  let out = prog[0];
  if (typeof out !== "string") throw new Error("invalid i18n parts literal at slot " + slot);
  for (let i = 1; i < len; i += 2) {
    const idx = prog[i];
    if (typeof idx !== "number" || !Number.isInteger(idx) || idx < 0 || idx >= argc || idx >= 16) {
      throw new Error("invalid i18n arg index at slot " + slot);
    }
    const lit = prog[i + 1];
    if (typeof lit !== "string") throw new Error("invalid i18n parts literal at slot " + slot);
    out += _i18nVal(arguments[3 + idx], slot, idx) + lit;
  }
  return out;
}
"#,
    );
}

/// Emit a JS expression that formats `msg` using positional arguments (zero
/// per-call array allocations).
///
/// - When `escaped` is `true`, emits HTML-escaped output (`_ims` / `_e(_imd(...))`)
///   for text nodes.
/// - When `escaped` is `false`, emits unescaped plain text (`_imr` / `_imd`)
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
        let helper = if escaped { "_ims" } else { "_imr" };
        return format!("{helper}(ctx,s,{})", msg.slot);
    };

    let mut expr = String::with_capacity(28 + (last_idx + 1) * 16);
    if escaped {
        expr.push_str("_e(");
    }
    let _ = write!(expr, "_imd(ctx,s,{}", msg.slot);
    for arg in &msg.args[..=last_idx] {
        expr.push(',');
        match &arg.value {
            MessageValue::Path(path) => {
                expr.push_str("_unwrapClone(");
                expr.push_str(&emit_resolve_expr(path, scope, keys));
                expr.push(',');
                push_js_string(
                    &mut expr,
                    path.rsplit_once('.').map_or(path.as_str(), |(_, key)| key),
                );
                expr.push(')');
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
            "const mod = await import('data:text/javascript;base64,'+Buffer.from({source}).toString('base64'));\n{test_script}\n"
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

    #[test]
    fn no_i18n_protocol_emits_zero_i18n_helpers() {
        let mut proto = WebUIProtocol::default();
        proto.fragments.insert(
            "index.html".to_owned(),
            FragmentList {
                fragments: vec![
                    WebUIFragment::raw("<p>"),
                    WebUIFragment::signal("title", false),
                    WebUIFragment::raw("</p>"),
                ],
                contains_boundary: false,
            },
        );
        let js = emit(&proto, &JsSsrOptions::default()).expect("emit");
        assert!(!js.contains("_i18nPack"));
        assert!(!js.contains("_PR_CACHE"));
        assert!(!js.contains("i18n: null"));
        assert!(!js.contains("_ims("));
        assert!(!js.contains("_imd("));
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
console.log(JSON.stringify(mod.render({$webui:{i18n:{id:"literal",locale:"en",messages:["A & B"]}}})));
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
        assert!(js.contains("_ims(ctx,s,0)"));
        assert!(js.contains("_e(_imd(ctx,s,1,void 0,"));
        // Trailing constant `c` is omitted rather than passing an extra `void 0`.
        assert!(!js.contains("void 0,void 0)"));
        // No 16-arg pass-through wrappers emitted.
        assert!(!js.contains("a15"));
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
        // Inline `<if>` branch (used to verify lazy pack check when branch is false)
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
  $webui: { i18n: packEn },
};
const html = mod.render(state);
const bytesHtml = new TextDecoder().decode(mod.renderToBytes(state));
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
});
if (custom !== html || conversions === 0) throw new Error("buffered message normalization differs from JSON");
const partial = JSON.parse(mod.renderPartial({ showBanner: false, user: "X", rows: [] }));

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
  $webui: { i18n: packPl },
});

// Strict Rust-parity error cases
function captureErr(fn) {
  try { fn(); return null; } catch (e) { return e.message; }
}
const errors = {
  missingPack: captureErr(() => mod.render({ showBanner: true, user: "A", rows: [] })),
  nullPack: captureErr(() => mod.render({ showBanner: true, user: "A", rows: [], $webui: { i18n: null } })),
  nonObjPack: captureErr(() => mod.render({ showBanner: true, user: "A", rows: [], $webui: { i18n: "bad" } })),
  mismatch: captureErr(() => mod.render({ showBanner: true, user: "A", rows: [], $webui: { i18n: { id: "wrong", locale: "en", messages: [] } } })),
  emptyLocale: captureErr(() => mod.render({ showBanner: true, user: "A", rows: [], $webui: { i18n: { id: "build-i18n-1", locale: "", messages: ["ok"] } } })),
  badIntl: captureErr(() => mod.render({
    showBanner: false, user: "A", globalTag: "", rows: [{ name: "x", count: 2 }],
    $webui: { i18n: { id: "build-i18n-1", locale: "not_a_valid_locale!!!", messages: ["", ["", 1, ""], ["", 0, ""], { n: 0, other: "x" }] } },
  })),
  noOther: captureErr(() => mod.render({
    showBanner: false, user: "A", globalTag: "", rows: [{ name: "x", count: 2 }],
    $webui: { i18n: { id: "build-i18n-1", locale: "en", messages: ["", ["", 1, ""], ["", 0, ""], { n: 0, one: "x" }] } },
  })),
  evenParts: captureErr(() => mod.render({ showBanner: true, user: "A", rows: [], $webui: { i18n: { id: "build-i18n-1", locale: "en", messages: [["only", 0]] } } })),
  oobIdx: captureErr(() => mod.render({ showBanner: true, user: "A", rows: [], $webui: { i18n: { id: "build-i18n-1", locale: "en", messages: [["", 0, ""]] } } })),
  pluralMissing: captureErr(() => mod.render({ showBanner: false, user: "A", globalTag: "", rows: [{ name: "x" }], $webui: { i18n: packEn } })),
  pluralNull: captureErr(() => mod.render({ showBanner: false, user: "A", globalTag: "", rows: [{ name: "x", count: null }], $webui: { i18n: packEn } })),
  pluralStr: captureErr(() => mod.render({ showBanner: false, user: "A", globalTag: "", rows: [{ name: "x", count: "1" }], $webui: { i18n: packEn } })),
  pluralNeg: captureErr(() => mod.render({ showBanner: false, user: "A", globalTag: "", rows: [{ name: "x", count: -1 }], $webui: { i18n: packEn } })),
  pluralFloat: captureErr(() => mod.render({ showBanner: false, user: "A", globalTag: "", rows: [{ name: "x", count: 1.5 }], $webui: { i18n: packEn } })),
  pluralUnsafe: captureErr(() => mod.render({ showBanner: false, user: "A", globalTag: "", rows: [{ name: "x", count: 9007199254740992 }], $webui: { i18n: packEn } })),
  nonScalarObj: captureErr(() => mod.render({ showBanner: false, user: { nested: 1 }, globalTag: "", rows: [], $webui: { i18n: packEn } })),
  nonScalarArr: captureErr(() => mod.render({ showBanner: false, user: [1, 2], globalTag: "", rows: [], $webui: { i18n: packEn } })),
  nonFiniteNum: captureErr(() => mod.render({ showBanner: false, user: Number.NaN, globalTag: "", rows: [], $webui: { i18n: packEn } })),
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
            .contains("missing i18n pack"));
        assert!(errs["nullPack"]
            .as_str()
            .expect("nullPack")
            .contains("missing i18n pack"));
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
                            deferrable: false,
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
  $webui: { i18n: pack },
};

const chunks = [];
mod.renderStreaming(state, (c) => chunks.push(new TextDecoder().decode(c)));
const streamed = chunks.join("");

const session = mod.streamResponse();
const s1 = session.start({ ...state, feedCount: new Number(1) });
const s2 = session.resume(s1.boundary.instanceId, {
  feedCount: 4,
  $webui: { i18n: { ...pack, messages: ["Wrong language", "Wrong language"] } },
}, "final");
const s3 = session.advance();
const interactive =
  new TextDecoder().decode(s1.bytes) +
  new TextDecoder().decode(s2.bytes) +
  new TextDecoder().decode(s3.bytes);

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
        // Server i18n pack must NEVER leak into streamed client bootstrap/checkpoints!
        assert!(!streamed.contains("$webui"));
        assert!(!streamed.contains("Empty feed"));
        assert!(!interactive.contains("$webui"));
        assert!(!interactive.contains("Empty feed"));
    }
}
