// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use super::{
    compile_to_metadata, generate_compiled_template_with_root_source, Result,
    TemplatePayloadOptions,
};

const IF_CONTROL: &str =
    "<article><if condition=\"enabled\"><button>{{label}}</button></if></article>";

fn test_payload_options() -> TemplatePayloadOptions<'static> {
    TemplatePayloadOptions {
        owner: "test-whitespace",
        shadow_dom: false,
        emit_static_host: false,
        compile_hydration_reads: false,
    }
}

fn assert_same_metadata(source: &str, control: &str) -> Result<()> {
    let compile =
        |html| generate_compiled_template_with_root_source(html, html, test_payload_options());
    let actual = compile(source)?;
    let expected = compile(control)?;
    assert_eq!(
        actual.template_json, expected.template_json,
        "source bytes: {source:?}",
    );
    Ok(())
}

#[test]
fn lf_opening_control() -> Result<()> {
    assert_same_metadata(
        "<article><if\n condition=\"enabled\"\n><button>{{label}}</button></if></article>",
        IF_CONTROL,
    )
}

#[test]
fn crlf_opening_directive() -> Result<()> {
    assert_same_metadata(
        "<article><if\r\n condition=\"enabled\"\r\n><button>{{label}}</button></if></article>",
        IF_CONTROL,
    )
}

#[test]
fn lf_closing_directive() -> Result<()> {
    assert_same_metadata(
        "<article><if condition=\"enabled\"><button>{{label}}</button></if\n></article>",
        IF_CONTROL,
    )
}

#[test]
fn space_closing_directive() -> Result<()> {
    assert_same_metadata(
        "<article><if condition=\"enabled\"><button>{{label}}</button></if ></article>",
        IF_CONTROL,
    )
}

#[test]
fn nested_closing_directive_preserves_footer_owner() -> Result<()> {
    assert_same_metadata(
        "<article><if condition=\"enabled\"><footer><if condition=\"ready\"><button>{{label}}</button></if\n></footer></if></article>",
        "<article><if condition=\"enabled\"><footer><if condition=\"ready\"><button>{{label}}</button></if></footer></if></article>",
    )
}

#[test]
fn crlf_between_complete_tags_control() -> Result<()> {
    let source =
        "<article>\r\n<if condition=\"enabled\"><button>{{label}}</button></if>\r\n</article>";
    let meta = compile_to_metadata("test-whitespace", source.into(), Vec::new())?;
    assert_eq!(meta.root.html, "<article></article>");
    assert_eq!(meta.root.conditionals.len(), 1);
    assert_eq!(meta.blocks.len(), 1);
    assert_eq!(meta.blocks[0].html, "<button></button>");
    Ok(())
}

#[test]
fn inner_formatting_whitespace_matches_ssr_and_preserves_pre() -> Result<()> {
    let row = "<for each=\"row in rows\">\n  <tr>\n    <td>{{row.id}}</td>\n    <td>{{row.label}}</td>\n  </tr>\n</for>";
    let meta = compile_to_metadata("test-whitespace", row.into(), Vec::new())?;
    assert_eq!(meta.blocks[0].html, "<tr><td></td><td></td></tr>");

    let pre = "<pre>\n  <span>a</span>\n  <span>b</span>\n</pre>";
    let pre_meta = compile_to_metadata("test-whitespace", pre.into(), Vec::new())?;
    assert_eq!(pre_meta.root.html, pre);
    Ok(())
}

#[test]
fn all_html_whitespace_in_opening_and_closing_directives() -> Result<()> {
    for (name, attribute) in [
        ("if", "condition=\"enabled\""),
        ("for", "each=\"item in items\""),
    ] {
        let control = format!(
            "<article><{name} {attribute}><button>{{{{label}}}}</button></{name}></article>"
        );
        for whitespace in [" ", "\t", "\n", "\r", "\r\n", "\x0c"] {
            let opening = format!(
                "<article><{name}{whitespace}{attribute}{whitespace}><button>{{{{label}}}}</button></{name}></article>"
            );
            assert_same_metadata(&opening, &control)?;
            let closing = format!(
                "<article><{name} {attribute}><button>{{{{label}}}}</button></{name}{whitespace}></article>"
            );
            assert_same_metadata(&closing, &control)?;
        }
    }
    Ok(())
}

#[test]
fn nested_adjacent_keyed_scopes_preserve_all_metadata() -> Result<()> {
    let control = concat!(
        "<article><if condition=\"enabled\"><footer>",
        "<if condition=\"ready\"><button title=\"{{label}}\" @click=\"{select(label)}\">{{label}}</button></if>",
        "<if condition=\"other\"><input :value=\"{{label}}\"></if>",
        "<for each=\"group in groups\"><section key=\"{{group.id}}\" data-id=\"{{group.id}}\">",
        "<for each=\"item in group.items\"><if condition=\"item.ready\">",
        "<button key=\"{{item.id}}\" ?disabled=\"{{item.disabled}}\" @click=\"{select(item.id)}\">{{item.label}}</button>",
        "</if></for></section></for>",
        "<for each=\"item in items\"><span key=\"{{item.id}}\">{{item.label}}</span></for>",
        "</footer></if><p title=\"{{label}}\">{{label}}</p></article>",
    );
    for whitespace in [" ", "\t", "\n", "\r", "\r\n", "\x0c"] {
        let opening = control
            .replace("<if ", &format!("<if{whitespace}"))
            .replace("<for ", &format!("<for{whitespace}"));
        assert_same_metadata(&opening, control)?;
        let closing = control
            .replace("</if>", &format!("</if{whitespace}>"))
            .replace("</for>", &format!("</for{whitespace}>"));
        assert_same_metadata(&closing, control)?;
        let both = opening
            .replace("</if>", &format!("</if{whitespace}>"))
            .replace("</for>", &format!("</for{whitespace}>"));
        assert_same_metadata(&both, control)?;
    }
    Ok(())
}

#[test]
fn directive_attributes_use_html_scanner() -> Result<()> {
    assert_same_metadata(
        "<article><if\tcondition \r\n= 'enabled'><button>{{label}}</button></if \n></article>",
        IF_CONTROL,
    )?;
    assert_same_metadata(
        "<article><if condition=enabled><button>{{label}}</button></if\t></article>",
        IF_CONTROL,
    )?;
    assert_same_metadata(
        "<for\teach \n= 'item in items'><span>{{item.label}}</span></for\r\n>",
        "<for each=\"item in items\"><span>{{item.label}}</span></for>",
    )?;
    assert_same_metadata(
        "<div data-condition=\"ignored\"><if condition = 'count > 0'><p>yes</p></if\n></div>",
        "<div data-condition=\"ignored\"><if condition=\"count > 0\"><p>yes</p></if></div>",
    )
}

#[test]
fn matching_ignores_directive_text_in_attributes_and_comments() -> Result<()> {
    let control = concat!(
        "<article data-end=\"</if>\"><if condition=\"enabled\">",
        "<!-- <if condition='fake'> </if> <for each='x in xs'> -->",
        "<p title=\"<if fake> </if> <for fake> </for>\">&lt;if&gt; native text</p>",
        "<iframe title=\"native\"></iframe><if-example>literal</if-example>",
        "<for each=\"item in items\" data-open=\"<for fake>\">",
        "<span title=\"</for>\">{{item.label}}</span></for>",
        "</if></article>",
    );
    let source = control
        .replacen("<if condition", "<if\r\ncondition", 1)
        .replace("</if></article>", "</if \n></article>")
        .replace("</span></for>", "</span></for\t>");
    assert_same_metadata(&source, control)?;
    let meta = compile_to_metadata("test-whitespace", source.as_str().into(), Vec::new())?;
    assert_eq!(meta.root.conditionals.len(), 1);
    assert_eq!(meta.blocks.len(), 2);
    assert!(meta.blocks[0].html.contains("&lt;if&gt; native text"));
    assert!(meta.blocks[0]
        .html
        .contains("<iframe title=\"native\"></iframe>"));
    assert!(meta.blocks[0]
        .html
        .contains("<if-example>literal</if-example>"));
    assert!(meta.blocks[0]
        .html
        .contains("<if fake> </if> <for fake> </for>"));
    Ok(())
}

#[test]
fn closing_names_follow_html_matching() -> Result<()> {
    assert_same_metadata(
        "<article><if condition=\"enabled\"><button>{{label}}</button></IF \n></article>",
        IF_CONTROL,
    )
}

#[test]
fn boundary_formatting_follows_ssr_whitespace_rules() -> Result<()> {
    for (name, attribute) in [
        ("if", "condition=\"enabled\""),
        ("for", "each=\"item in items\""),
    ] {
        let control = format!(
            "<article><{name} {attribute}><button>{{{{label}}}}</button></{name}></article>"
        );
        // SSR drops whitespace-only text with a line break, so `h` does too.
        for formatting in ["\n", "\r\n", "\n  ", " \n\t"] {
            let formatted = format!(
                "<article><{name} {attribute}>{formatting}<button>{{{{label}}}}</button>{formatting}</{name}></article>"
            );
            assert_same_metadata(&formatted, &control)?;
        }
        // SSR keeps inline spaces and tabs, so recreated blocks keep them too.
        for inline in [" ", "\t"] {
            let source =
                format!("<{name} {attribute}>{inline}<b>{{{{label}}}}</b>{inline}</{name}>");
            let meta = compile_to_metadata("test-whitespace", source.as_str().into(), Vec::new())?;
            assert_eq!(
                meta.blocks[0].html,
                format!("{inline}<b></b>{inline}"),
                "{source:?}"
            );
        }
    }
    assert_same_metadata("<p>{{label}}</p>\n", "<p>{{label}}</p>")?;
    let component = " <p>{{label}}</p>\t";
    let compiled =
        generate_compiled_template_with_root_source(component, component, test_payload_options())?;
    assert!(
        compiled.template_json.contains(r#""h":" <p></p>\t""#),
        "{}",
        compiled.template_json
    );
    // Text after the last closing tag is content, not formatting.
    let meta = compile_to_metadata(
        "test-whitespace",
        "<for each=\"item in items\"><b>{{item}}</b> tail\n</for>".into(),
        Vec::new(),
    )?;
    assert_eq!(meta.blocks[0].html, "<b></b> tail\n");
    Ok(())
}

fn ssr_raw_text(html: &str) -> Result<String> {
    use webui_protocol::web_ui_fragment::Fragment;
    let mut parser = crate::HtmlParser::new();
    parser.parse("entry", html)?;
    let records = parser.into_fragment_records();
    let mut out = String::new();
    for frag in &records["entry"].fragments {
        if let Some(Fragment::Raw(raw)) = frag.fragment.as_ref() {
            out.push_str(&raw.value);
        }
    }
    Ok(out)
}

#[test]
fn ssr_and_client_preserve_whitespace_across_all_exempted_tags_and_descendants() -> Result<()> {
    // Table-driven parity across every whitespace-preserving element:
    // newline-only formatting runs stay intact in both SSR and compiled `h`.
    for tag in [
        "pre",
        "textarea",
        "listing",
        "script",
        "style",
        "template",
        "xmp",
        "plaintext",
    ] {
        let source = format!("<{tag}>\n  <span>a</span>\n  <span>b</span>\n</{tag}>");
        let meta = compile_to_metadata("test-whitespace", source.as_str().into(), Vec::new())?;
        assert_eq!(meta.root.html, source, "client `h` for <{tag}>");
        if tag != "style" {
            let ssr = ssr_raw_text(&source)?;
            assert_eq!(ssr, source, "SSR raw output for <{tag}>");
        }
    }

    // Nested descendants inherit preservation from enclosing `<pre>`.
    let nested = "<pre><code>\n  <span>a</span>\n  <span>b</span>\n</code></pre>";
    let nested_meta = compile_to_metadata("test-whitespace", nested.into(), Vec::new())?;
    assert_eq!(nested_meta.root.html, nested);
    assert_eq!(ssr_raw_text(nested)?, nested);

    // Surrounding binding whitespace stays identical in both SSR and compiled client text runs.
    let bound_pre = "<pre>\n  {{first}}\n  {{second}}\n</pre>";
    let bound_meta = compile_to_metadata("test-whitespace", bound_pre.into(), Vec::new())?;
    assert_eq!(bound_meta.root.html, "<pre></pre>");
    assert_eq!(bound_meta.root.text_runs.len(), 1);
    let mut parser = crate::HtmlParser::new();
    parser.parse("entry", bound_pre)?;
    let entry_frags = &parser.into_fragment_records()["entry"].fragments;
    let ssr_pieces: Vec<String> = entry_frags
        .iter()
        .filter_map(|f| match f.fragment.as_ref() {
            Some(webui_protocol::web_ui_fragment::Fragment::Raw(r)) => Some(r.value.clone()),
            Some(webui_protocol::web_ui_fragment::Fragment::Signal(s)) => {
                Some(format!("{{{{{}}}}}", s.value))
            }
            _ => None,
        })
        .collect();
    assert_eq!(ssr_pieces.concat(), bound_pre);

    // Declarative shadow-root `<template shadowrootmode="open">` (including mixed-case
    // `SHADOWROOTMODE` / `shadowRootMode`) must NOT preserve formatting whitespace in
    // SSR or client `h`, and closing a nested shadow template inside an enclosing inert
    // `<template>` must NOT clear the enclosing inert preservation frame.
    for attr_name in ["shadowrootmode", "SHADOWROOTMODE", "shadowRootMode"] {
        let shadow = format!(
            "<template {attr_name}=\"open\">\n  <div>\n    <span>a</span>\n  </div>\n</template>"
        );
        let expected =
            format!("<template {attr_name}=\"open\"><div><span>a</span></div></template>");
        assert_eq!(ssr_raw_text(&shadow)?, expected, "SSR for {attr_name}");

        let nested_shadow = format!("<div>{shadow}</div>");
        let nested_meta =
            compile_to_metadata("test-whitespace", nested_shadow.as_str().into(), Vec::new())?;
        assert_eq!(
            nested_meta.root.html,
            format!("<div>{expected}</div>"),
            "client `h` for nested {attr_name}"
        );
        assert_eq!(
            ssr_raw_text(&nested_shadow)?,
            format!("<div>{expected}</div>"),
            "SSR for nested {attr_name}"
        );
    }

    // Non-ASCII Unicode spaces like U+00A0 (NBSP) followed by `\n` are visible content
    // in HTML5 (only the 5 ASCII whitespace bytes are formatting) and must be retained
    // in both SSR and compiled client `h`.
    let nbsp = "<div><span>a</span>\u{00A0}\n<span>b</span></div>";
    let nbsp_meta = compile_to_metadata("test-whitespace", nbsp.into(), Vec::new())?;
    assert_eq!(nbsp_meta.root.html, nbsp);
    assert_eq!(ssr_raw_text(nbsp)?, nbsp);

    // SVG `<textarea>` does NOT ignore its initial LF in browser DOM parsing, so
    // the conditional after `\n` must mount at `before_index == 1` (after `\n`).
    let svg_ta = "<svg><textarea>\n<if condition=\"show\"><g /></if><circle /></textarea></svg>";
    let svg_meta = compile_to_metadata("test-whitespace", svg_ta.into(), Vec::new())?;
    assert_eq!(
        svg_meta.root.html,
        "<svg><textarea>\n<circle /></textarea></svg>"
    );
    assert_eq!(
        svg_meta.root.condition_slots[0].before_index, 1,
        "SVG <textarea> must keep initial LF as a real text node before the conditional"
    );

    // Three `<if>` directives separated by preserved newlines inside `<pre>`:
    // the second newline must not merge with the first in `meta.h`, so all three
    // conditionals stay separated by their own `\n` text nodes on client remount.
    let triple_if = "<pre><if condition=\"a\"><span>A</span></if>\n<if condition=\"b\"><span>B</span></if>\n<if condition=\"c\"><span>C</span></if><b>D</b></pre>";
    let triple_meta = compile_to_metadata("test-whitespace", triple_if.into(), Vec::new())?;
    assert_eq!(triple_meta.root.html, "<pre>\n\n<b>D</b></pre>");
    assert_eq!(triple_meta.root.text_runs.len(), 1);
    assert_eq!(triple_meta.root.condition_slots[0].before_index, 0);
    assert_eq!(triple_meta.root.condition_slots[1].before_index, 1);
    assert_eq!(triple_meta.root.condition_slots[1].order, 0);
    assert_eq!(triple_meta.root.text_runs[0].0.before_index, 1);
    assert_eq!(triple_meta.root.text_runs[0].0.order, 1);
    assert_eq!(triple_meta.root.condition_slots[2].before_index, 1);
    assert_eq!(triple_meta.root.condition_slots[2].order, 2);

    // Closing a nested `<template shadowrootmode="open">` inside an enclosing inert
    // `<template>` must keep preservation active for following static markup.
    let inert_with_nested_shadow = concat!(
        "<template>\n  <div><template shadowrootmode=\"open\">\n  <b>x</b>\n</template></div>\n",
        "  <span>A</span>\n  <span>B</span>\n</template>",
    );
    let inert_meta = compile_to_metadata(
        "test-whitespace",
        inert_with_nested_shadow.into(),
        Vec::new(),
    )?;
    assert_eq!(inert_meta.root.html, inert_with_nested_shadow);
    assert_eq!(
        ssr_raw_text(inert_with_nested_shadow)?,
        inert_with_nested_shadow
    );
    Ok(())
}

#[test]
fn extracted_directives_and_shared_named_repeats_preserve_enclosing_pre_whitespace() -> Result<()> {
    use webui_protocol::web_ui_fragment::Fragment;

    // Extracted `<if>` and nested `<for>` inside `<pre>` and `<listing>`.
    for tag in ["pre", "listing"] {
        let source = format!(
            "<{tag}><if condition=\"show\">\n<span>A</span>\n<for each=\"x in xs\">\n<em>{{{{x}}}}</em>\n</for>\n<span>B</span>\n</if></{tag}>"
        );
        let meta = compile_to_metadata("test-whitespace", source.as_str().into(), Vec::new())?;
        assert_eq!(meta.blocks.len(), 2, "expected if + for blocks for <{tag}>");
        assert_eq!(
            meta.blocks[0].html, "\n<span>A</span>\n<span>B</span>\n",
            "client <if> block inside <{tag}> keeps the second newline split out of h"
        );
        assert_eq!(
            meta.blocks[0].text_runs.len(),
            1,
            "second newline after <for> must be a separate static text slot"
        );
        assert_eq!(
            meta.blocks[1].html, "\n<em></em>\n",
            "client nested <for> block inside <{tag}>"
        );

        let mut parser = crate::HtmlParser::new();
        parser.parse("entry", &source)?;
        let records = parser.into_fragment_records();
        let if_id = records["entry"]
            .fragments
            .iter()
            .find_map(|f| match f.fragment.as_ref() {
                Some(Fragment::IfCond(c)) => Some(c.fragment_id.as_str()),
                _ => None,
            })
            .expect("if fragment");
        let if_raw: String = records[if_id]
            .fragments
            .iter()
            .filter_map(|f| match f.fragment.as_ref() {
                Some(Fragment::Raw(r)) => Some(r.value.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(if_raw, "\n<span>A</span>\n\n<span>B</span>\n");
        let for_id = records[if_id]
            .fragments
            .iter()
            .find_map(|f| match f.fragment.as_ref() {
                Some(Fragment::ForLoop(r)) => Some(r.fragment_id.as_str()),
                _ => None,
            })
            .expect("nested for fragment");
        let for_raw: String = records[for_id]
            .fragments
            .iter()
            .filter_map(|f| match f.fragment.as_ref() {
                Some(Fragment::Raw(r)) => Some(r.value.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(for_raw, "\n<em></em>\n");
    }

    // Shared named `<for id="row">` defined outside `<pre>` and referenced inside `<pre>`
    // specializes cleanly in BOTH client metadata and SSR fragment records.
    let shared = concat!(
        "<div><for id=\"row\" each=\"x in xs\">\n  <span>{{x}}</span>\n  <b>!</b>\n</for></div>",
        "<pre><for id=\"row\" each=\"x in ys\" /></pre>",
    );
    let shared_meta = compile_to_metadata("test-whitespace", shared.into(), Vec::new())?;
    assert_eq!(shared_meta.root.repeats.len(), 2);
    let div_block = shared_meta.root.repeats[0].block_index;
    let pre_block = shared_meta.root.repeats[1].block_index;
    assert_ne!(div_block, pre_block);
    assert_eq!(shared_meta.blocks[div_block].html, "<span></span><b>!</b>");
    assert_eq!(
        shared_meta.blocks[pre_block].html,
        "\n  <span></span>\n  <b>!</b>\n"
    );

    let mut parser = crate::HtmlParser::new();
    parser.parse("entry", shared)?;
    let records = parser.into_fragment_records();
    let loop_ids: Vec<&str> = records["entry"]
        .fragments
        .iter()
        .filter_map(|f| match f.fragment.as_ref() {
            Some(Fragment::ForLoop(r)) => Some(r.fragment_id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(loop_ids.len(), 2);
    assert_ne!(loop_ids[0], loop_ids[1]);
    let collect_raw = |id: &str| -> String {
        records[id]
            .fragments
            .iter()
            .filter_map(|f| match f.fragment.as_ref() {
                Some(Fragment::Raw(r)) => Some(r.value.as_str()),
                _ => None,
            })
            .collect()
    };
    assert_eq!(collect_raw(loop_ids[0]), "<span></span><b>!</b>");
    assert_eq!(collect_raw(loop_ids[1]), "\n  <span></span>\n  <b>!</b>\n");
    Ok(())
}

#[test]
fn initial_lf_before_directive_inside_pre_and_listing_preserves_client_slot_order() -> Result<()> {
    for (tag, newline) in [("pre", "\n"), ("listing", "\r\n"), ("pre", "&#10;")] {
        let source =
            format!("<{tag}>{newline}<if condition=\"show\"><span>A</span></if><b>B</b></{tag}>");
        let meta = compile_to_metadata("test-whitespace", source.as_str().into(), Vec::new())?;
        assert_eq!(
            meta.root.html,
            format!("<{tag}>{newline}<b>B</b></{tag}>"),
            "serialized HTML for <{tag}> must keep the raw initial LF"
        );
        assert_eq!(meta.root.condition_slots.len(), 1);
        assert_eq!(
            meta.root.condition_slots[0].parent_index, 1,
            "conditional must be a direct child of <{tag}>"
        );
        assert_eq!(
            meta.root.condition_slots[0].before_index, 0,
            "ignored initial LF after <{tag}> must not shift conditional past <b>"
        );
    }

    // Two newlines after `<pre>`: HTML5 strips only the first, leaving one real Text node.
    let double_lf = "<pre>\n\n<if condition=\"show\"><span>A</span></if><b>B</b></pre>";
    let double_meta = compile_to_metadata("test-whitespace", double_lf.into(), Vec::new())?;
    assert_eq!(double_meta.root.condition_slots[0].before_index, 1);

    // Numeric CR (`&#13;`) decodes after source-newline normalization, so it remains a real
    // Text node in the DOM and the following conditional mounts AFTER it (`before_index == 1`).
    let numeric_cr = "<pre>&#13;<if condition=\"show\"><span>A</span></if><b>B</b></pre>";
    let cr_meta = compile_to_metadata("test-whitespace", numeric_cr.into(), Vec::new())?;
    assert_eq!(cr_meta.root.html, "<pre>&#13;<b>B</b></pre>");
    assert_eq!(
        cr_meta.root.condition_slots[0].before_index, 1,
        "numeric CR stays a real text node before the conditional"
    );

    // A directive at the start of `<pre>` followed by a newline: stripping the directive marker
    // would make `\n` the first byte of compiled HTML and let the browser drop it unless we
    // emit a protective leading `\n` so the real `\n` survives between the two directives.
    let leading_dir =
        "<pre><if condition=\"a\"><span>A</span></if>\n<if condition=\"b\"><span>B</span></if><b>C</b></pre>";
    let leading_meta = compile_to_metadata("test-whitespace", leading_dir.into(), Vec::new())?;
    assert_eq!(
        leading_meta.root.html, "<pre>\n\n<b>C</b></pre>",
        "protective leading LF preserves the real newline after the first directive"
    );
    assert_eq!(leading_meta.root.condition_slots[0].before_index, 0);
    assert_eq!(leading_meta.root.condition_slots[1].before_index, 1);
    Ok(())
}

#[test]
fn named_for_with_lazy_if_keeps_ssr_and_client_lazy_ids_aligned_across_pre() -> Result<()> {
    use webui_protocol::web_ui_fragment::Fragment;

    // Whitespace-insensitive named loop containing `<if lazy>` used normally and under `<pre>`:
    // neither SSR nor client should recompile it or mint a second lazy ID.
    let insensitive = concat!(
        "<div><for id=\"items\" each=\"x in xs\"><if condition=\"x.ok\" lazy><span>{{x.v}}</span></if></for></div>",
        "<pre><for id=\"items\" each=\"x in ys\" /></pre>",
    );
    let client_meta = compile_to_metadata("lazy-host", insensitive.into(), Vec::new())?;
    assert_eq!(client_meta.lazy.len(), 1, "client must emit only ::lazy:@0");
    assert_eq!(
        client_meta.root.repeats[0].block_index, client_meta.root.repeats[1].block_index,
        "client must share block index for whitespace-insensitive named repeat"
    );

    let mut parser = crate::HtmlParser::with_plugin(Box::new(super::WebUIParserPlugin::new()));
    parser
        .component_registry_mut()
        .register_component(crate::ComponentRegistration::new(
            "lazy-host",
            insensitive,
            None,
            true,
        ))?;
    parser.parse("entry", "<lazy-host></lazy-host>")?;
    let records = parser.into_fragment_records();
    let host_loops: Vec<&str> = records["lazy-host"]
        .fragments
        .iter()
        .filter_map(|f| match f.fragment.as_ref() {
            Some(Fragment::ForLoop(r)) => Some(r.fragment_id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(host_loops.len(), 2);
    assert_eq!(
        host_loops[0], host_loops[1],
        "SSR must share the single fragment ID for whitespace-insensitive named repeat"
    );
    let ssr_lazy_ids: Vec<&str> = records
        .keys()
        .filter(|id| id.contains("::lazy:"))
        .map(String::as_str)
        .collect();
    assert_eq!(
        ssr_lazy_ids,
        vec![client_meta.lazy[0].id.as_str()],
        "SSR and client lazy IDs must stay 1:1 aligned"
    );

    // Whitespace-sensitive named loop containing `<if lazy>` used in both modes:
    // both SSR and client mint matching lazy IDs for both variants.
    let sensitive = concat!(
        "<div><for id=\"rows\" each=\"x in xs\">\n  <if condition=\"x.ok\" lazy>\n    <span>{{x.v}}</span>\n  </if>\n</for></div>",
        "<pre><for id=\"rows\" each=\"x in ys\" /></pre>",
    );
    let sens_client = compile_to_metadata("sens-host", sensitive.into(), Vec::new())?;
    assert_eq!(sens_client.lazy.len(), 2);
    let mut sens_parser = crate::HtmlParser::with_plugin(Box::new(super::WebUIParserPlugin::new()));
    sens_parser
        .component_registry_mut()
        .register_component(crate::ComponentRegistration::new(
            "sens-host",
            sensitive,
            None,
            true,
        ))?;
    sens_parser.parse("entry", "<sens-host></sens-host>")?;
    let sens_records = sens_parser.into_fragment_records();
    let mut sens_ssr_lazy: Vec<&str> = sens_records
        .keys()
        .filter(|id| id.contains("::lazy:"))
        .map(String::as_str)
        .collect();
    sens_ssr_lazy.sort_unstable();
    let mut sens_client_lazy: Vec<&str> = sens_client.lazy.iter().map(|d| d.id.as_str()).collect();
    sens_client_lazy.sort_unstable();
    assert_eq!(sens_ssr_lazy, sens_client_lazy);

    // Reversed-callsite ordering: definitions `a` then `b`, preserving callsites `b` then `a`.
    // Each `::lazy:@k` ID must map to the EXACT same body in both SSR and client metadata!
    let reversed = concat!(
        "<div>",
        "<for id=\"a\" each=\"x in xs\">\n  <if condition=\"x.ok\" lazy>\n    <span class=\"body-a\">{{x.v}}</span>\n  </if>\n</for>",
        "<for id=\"b\" each=\"x in xs\">\n  <if condition=\"x.ok\" lazy>\n    <span class=\"body-b\">{{x.v}}</span>\n  </if>\n</for>",
        "</div>",
        "<pre><for id=\"b\" each=\"x in ys\" /><for id=\"a\" each=\"x in ys\" /></pre>",
    );
    let rev_client = compile_to_metadata("rev-host", reversed.into(), Vec::new())?;
    assert_eq!(rev_client.lazy.len(), 4);
    let mut rev_parser = crate::HtmlParser::with_plugin(Box::new(super::WebUIParserPlugin::new()));
    rev_parser
        .component_registry_mut()
        .register_component(crate::ComponentRegistration::new(
            "rev-host", reversed, None, true,
        ))?;
    rev_parser.parse("entry", "<rev-host></rev-host>")?;
    let rev_records = rev_parser.into_fragment_records();
    for def in &rev_client.lazy {
        let client_html = &rev_client.blocks[def.block_index].html;
        let ssr_raw: String = rev_records[&def.id]
            .fragments
            .iter()
            .filter_map(|f| match f.fragment.as_ref() {
                Some(Fragment::Raw(r)) => Some(r.value.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            client_html, &ssr_raw,
            "reversed-callsite lazy ID {} diverged between SSR and client",
            def.id
        );
    }

    // Mixed namespace + whitespace context: newline-containing named loop with `<noscript>`
    // and `<if lazy>` defined in HTML and referenced ONLY under `<pre><svg>`.
    // Exact `(namespace, whitespace)` pair tracking avoids unused Cartesian ghost variants so
    // both SSR and client emit only `::lazy:@0` and `::lazy:@1`!
    let mixed = concat!(
        "<div><for id=\"m\" each=\"x in xs\">\n  <noscript>fb</noscript>\n  <if condition=\"x.ok\" lazy>\n    <span class=\"m\">{{x.v}}</span>\n  </if>\n</for></div>",
        "<pre><svg><for id=\"m\" each=\"x in ys\" /></svg></pre>",
    );
    let mixed_client = compile_to_metadata("mixed-host", mixed.into(), Vec::new())?;
    assert_eq!(
        mixed_client.lazy.len(),
        2,
        "client must materialize only observed (Html,false) and (Svg,true) contexts"
    );
    let mut mixed_parser =
        crate::HtmlParser::with_plugin(Box::new(super::WebUIParserPlugin::new()));
    mixed_parser
        .component_registry_mut()
        .register_component(crate::ComponentRegistration::new(
            "mixed-host",
            mixed,
            None,
            true,
        ))?;
    mixed_parser.parse("entry", "<mixed-host></mixed-host>")?;
    let mixed_records = mixed_parser.into_fragment_records();
    let mut mixed_ssr_lazy: Vec<&str> = mixed_records
        .keys()
        .filter(|id| id.contains("::lazy:"))
        .map(String::as_str)
        .collect();
    mixed_ssr_lazy.sort_unstable();
    let mut mixed_client_lazy: Vec<&str> =
        mixed_client.lazy.iter().map(|d| d.id.as_str()).collect();
    mixed_client_lazy.sort_unstable();
    assert_eq!(
        mixed_ssr_lazy, mixed_client_lazy,
        "SSR and client lazy IDs must match 1:1 for mixed namespace+whitespace contexts"
    );

    // Three-context case: HTML + `<pre>` + `<pre><svg>` with `<noscript>` + `<if lazy>`
    // plus a trailing lazy repeat — SSR and client must both emit 3 lazy IDs for `m`
    // and keep the trailing repeat's lazy ID and every body 1:1 aligned!
    let three_ctx = concat!(
        "<div><for id=\"m\" each=\"x in xs\">\n  <noscript>fb</noscript>\n  <if condition=\"x.ok\" lazy>\n    <span class=\"m\">{{x.v}}</span>\n  </if>\n</for></div>",
        "<pre><for id=\"m\" each=\"x in ys\" /></pre>",
        "<pre><svg><for id=\"m\" each=\"x in zs\" /></svg></pre>",
        "<if condition=\"tail\" lazy><b class=\"tail\">done</b></if>",
    );
    let three_client = compile_to_metadata("three-host", three_ctx.into(), Vec::new())?;
    assert_eq!(three_client.lazy.len(), 4);
    let mut three_parser =
        crate::HtmlParser::with_plugin(Box::new(super::WebUIParserPlugin::new()));
    three_parser
        .component_registry_mut()
        .register_component(crate::ComponentRegistration::new(
            "three-host",
            three_ctx,
            None,
            true,
        ))?;
    three_parser.parse("entry", "<three-host></three-host>")?;
    let three_records = three_parser.into_fragment_records();
    let mut three_ssr_lazy: Vec<&str> = three_records
        .keys()
        .filter(|id| id.contains("::lazy:"))
        .map(String::as_str)
        .collect();
    three_ssr_lazy.sort_unstable();
    let mut three_client_lazy: Vec<&str> =
        three_client.lazy.iter().map(|d| d.id.as_str()).collect();
    three_client_lazy.sort_unstable();
    assert_eq!(three_ssr_lazy, three_client_lazy);
    for def in &three_client.lazy {
        let client_html = &three_client.blocks[def.block_index].html;
        let ssr_raw: String = three_records[&def.id]
            .fragments
            .iter()
            .filter_map(|f| match f.fragment.as_ref() {
                Some(Fragment::Raw(r)) => Some(r.value.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            client_html, &ssr_raw,
            "three-context lazy ID {} body mismatch between SSR and client",
            def.id
        );
    }
    Ok(())
}

#[test]
fn named_for_whitespace_variants_preserve_inlined_light_dom_style_deps() -> Result<()> {
    use webui_protocol::web_ui_fragment::Fragment;

    // 1. Preserve-only named repeat renamed from its `~c<N>` context ID to the base ID
    // must carry its `inlined_style_deps` under the rewritten base ID.
    let mut parser = crate::HtmlParser::with_plugin(Box::new(super::WebUIParserPlugin::new()));
    parser.set_inline_scriptless_light_dom(true);
    parser
        .component_registry_mut()
        .register_component(crate::ComponentRegistration::new(
            "leaf-pill",
            "<template><span class=\"pill\">{{label}}</span></template>",
            Some(".pill { color: red; }"),
            false,
        ))?;
    parser
        .component_registry_mut()
        .register_component(crate::ComponentRegistration::new(
            "pre-owner",
            "<template><pre><for id=\"pills\" each=\"p in items\">\n  <leaf-pill label=\"{{p}}\"></leaf-pill>\n</for></pre></template>",
            None,
            true,
        ))?;
    parser.parse("entry", "<pre-owner></pre-owner>")?;
    let style_deps = parser.inlined_style_deps().clone();
    let records = parser.into_fragment_records();
    let loop_id = records["pre-owner"]
        .fragments
        .iter()
        .find_map(|f| match f.fragment.as_ref() {
            Some(Fragment::ForLoop(r)) => Some(r.fragment_id.as_str()),
            _ => None,
        })
        .expect("preserve-only named loop");
    assert!(
        !loop_id.contains('~'),
        "preserve-only ID must rename to base without any context suffix, got {loop_id:?}"
    );
    assert!(
        style_deps
            .get(loop_id)
            .is_some_and(|deps| deps.iter().any(|(_, tag)| tag == "leaf-pill")),
        "renamed preserve-only loop must retain leaf-pill inlined_style_deps: {style_deps:?}"
    );

    // 2. Cross-mode named repeat defined inside `<if lazy>` and reused eagerly under `<pre>`:
    // the rebuilt `~c<N>` context variant must also publish `inlined_style_deps` for `leaf-pill`.
    let mut parser2 = crate::HtmlParser::with_plugin(Box::new(super::WebUIParserPlugin::new()));
    parser2.set_inline_scriptless_light_dom(true);
    parser2
        .component_registry_mut()
        .register_component(crate::ComponentRegistration::new(
            "leaf-pill",
            "<template><span class=\"pill\">{{label}}</span></template>",
            Some(".pill { color: red; }"),
            false,
        ))?;
    parser2
        .component_registry_mut()
        .register_component(crate::ComponentRegistration::new(
            "cross-owner",
            concat!(
                "<template>",
                "<if condition=\"lazyOpen\" lazy><for id=\"pills\" each=\"p in a\">\n  <leaf-pill label=\"{{p}}\"></leaf-pill>\n</for></if>",
                "<pre><for id=\"pills\" each=\"p in b\" /></pre>",
                "</template>",
            ),
            None,
            true,
        ))?;
    parser2.parse("entry", "<cross-owner></cross-owner>")?;
    let deps2 = parser2.inlined_style_deps().clone();
    let records2 = parser2.into_fragment_records();
    let eager_pre_loop_id = records2["cross-owner"]
        .fragments
        .iter()
        .find_map(|f| match f.fragment.as_ref() {
            Some(Fragment::ForLoop(r)) => Some(r.fragment_id.as_str()),
            _ => None,
        })
        .expect("eager <pre> named loop reference");
    assert!(
        deps2
            .get(eager_pre_loop_id)
            .is_some_and(|deps| deps.iter().any(|(_, tag)| tag == "leaf-pill")),
        "rebuilt whitespace variant {eager_pre_loop_id:?} must preserve leaf-pill inlined_style_deps: {deps2:?}"
    );
    Ok(())
}

#[test]
fn comment_boundaries_preserve_inline_spaces_across_ssr_and_client() -> Result<()> {
    for source in [
        "<div><b>A</b>\n<!--gap--> <b>B</b></div>",
        "<div><b>A</b> <!--gap-->\n<b>B</b></div>",
    ] {
        let ssr = ssr_raw_text(source)?;
        let meta = compile_to_metadata("test-whitespace", source.into(), Vec::new())?;
        assert_eq!(ssr, "<div><b>A</b> <b>B</b></div>", "SSR for {source:?}");
        assert_eq!(
            meta.root.html, ssr,
            "client `h` must match SSR for comment-separated whitespace {source:?}"
        );
    }
    Ok(())
}

#[test]
fn named_for_with_textarea_specializes_bidirectionally_across_html_and_svg() -> Result<()> {
    use super::CompiledAttrPart;

    // 1. Defined in `<svg>`, reused in HTML `<div>` (including via a transitive named wrapper).
    let svg_to_html = concat!(
        "<svg>",
        "<for id=\"leaf\" each=\"item in items\"><textarea>\n{{item.label}}</textarea></for>",
        "<for id=\"wrap\" each=\"g in groups\"><for id=\"leaf\" each=\"item in g.items\" /></for>",
        "</svg>",
        "<div><for id=\"wrap\" each=\"g in htmlGroups\" /></div>",
    );
    let m1 = compile_to_metadata("svg-to-html", svg_to_html.into(), Vec::new())?;
    let svg_wrap = m1.root.repeats[1].block_index;
    let html_wrap = m1.root.repeats[2].block_index;
    assert_ne!(
        svg_wrap, html_wrap,
        "transitive wrapper must specialize across SVG and HTML"
    );
    let svg_leaf = m1.blocks[svg_wrap].repeats[0].block_index;
    let html_leaf = m1.blocks[html_wrap].repeats[0].block_index;
    assert_ne!(svg_leaf, html_leaf);
    // SVG `<textarea>` retains the leading LF; HTML `<textarea>` strips it!
    assert!(
        matches!(
            m1.blocks[svg_leaf].text_runs[0].1.first(),
            Some(CompiledAttrPart::Static(s)) if s == "\n"
        ),
        "SVG <textarea> must keep initial LF"
    );
    assert!(
        matches!(
            m1.blocks[html_leaf].text_runs[0].1.first(),
            Some(CompiledAttrPart::Static(s)) if s.is_empty()
        ),
        "HTML <textarea> must strip initial LF"
    );

    // 2. Defined in HTML `<div>`, reused in `<svg>`.
    let html_to_svg = concat!(
        "<div><for id=\"ta\" each=\"item in items\"><textarea>\n{{item.label}}</textarea></for></div>",
        "<svg><for id=\"ta\" each=\"item in svgItems\" /></svg>",
    );
    let m2 = compile_to_metadata("html-to-svg", html_to_svg.into(), Vec::new())?;
    let html_blk = m2.root.repeats[0].block_index;
    let svg_blk = m2.root.repeats[1].block_index;
    assert_ne!(html_blk, svg_blk);
    assert!(
        matches!(
            m2.blocks[html_blk].text_runs[0].1.first(),
            Some(CompiledAttrPart::Static(s)) if s.is_empty()
        ),
        "HTML <textarea> must strip initial LF"
    );
    assert!(
        matches!(
            m2.blocks[svg_blk].text_runs[0].1.first(),
            Some(CompiledAttrPart::Static(s)) if s == "\n"
        ),
        "SVG <textarea> must keep initial LF"
    );
    Ok(())
}

#[test]
fn named_for_context_variant_id_rejects_collision_with_existing_entry() -> Result<()> {
    let mut parser = crate::HtmlParser::new();
    // Owner index 1: an already-parsed entry whose ID matches the preserving context ID
    // `rows-2~c1` that owner index 2 would generate for `<pre><for id="rows">`.
    parser.parse("rows-2~c1", "<p>original-entry</p>")?;
    let err = parser
        .parse(
            "second.html",
            "<pre><for id=\"rows\" each=\"x in xs\">\n<span>{{x}}</span>\n</for></pre>",
        )
        .expect_err("colliding context variant ID must fail instead of overwriting entry");
    match err {
        crate::ParserError::Template(diag) => {
            assert_eq!(
                diag.error_code(),
                Some(crate::diagnostic::codes::INVALID_FOR_ID)
            );
        }
        other => panic!("expected INVALID_FOR_ID diagnostic, got {other:?}"),
    }
    let records = parser.into_fragment_records();
    assert!(
        records.contains_key("rows-2~c1"),
        "existing entry record must remain intact after rejected collision"
    );

    // Reverse order: parse a whitespace-sensitive named loop in normal + `<pre>` contexts
    // first (`rows-1` and `rows-1~c1`), then attempt to parse an entry named `rows-1~c1`.
    let mut rev_parser = crate::HtmlParser::new();
    rev_parser.parse(
        "first.html",
        concat!(
            "<div><for id=\"rows\" each=\"x in xs\">\n<span>{{x}}</span>\n</for></div>",
            "<pre><for id=\"rows\" each=\"x in ys\" /></pre>",
        ),
    )?;
    let rev_err = rev_parser
        .parse("rows-1~c1", "<p>overwrite</p>")
        .expect_err("later source ID colliding with reserved named <for> variant must fail");
    match rev_err {
        crate::ParserError::Template(diag) => {
            assert_eq!(
                diag.error_code(),
                Some(crate::diagnostic::codes::INVALID_FOR_ID)
            );
        }
        other => panic!("expected INVALID_FOR_ID diagnostic, got {other:?}"),
    }
    let rev_records = rev_parser.into_fragment_records();
    let preserved_raw: String = rev_records["rows-1~c1"]
        .fragments
        .iter()
        .filter_map(|f| match f.fragment.as_ref() {
            Some(webui_protocol::web_ui_fragment::Fragment::Raw(r)) => Some(r.value.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        preserved_raw, "\n<span></span>\n",
        "reserved preserving variant must remain intact after rejected reverse-order parse"
    );
    Ok(())
}

#[test]
fn callee_sensitivity_propagates_linearly_across_deep_caller_before_callee_chain() {
    const N: usize = 1024;
    let mut sensitive = vec![false; N];
    sensitive[N - 1] = true;
    let calls: Vec<Vec<usize>> = (0..N)
        .map(|i| if i + 1 < N { vec![i + 1] } else { vec![0] }) // includes cycle back to 0
        .collect();
    crate::propagate_callee_sensitivity(&mut sensitive, &calls);
    assert!(sensitive.iter().all(|&flag| flag));
}
