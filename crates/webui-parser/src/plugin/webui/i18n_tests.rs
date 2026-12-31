// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use super::{
    compile_to_metadata, generate_compiled_template, generate_compiled_template_with_root_source,
    hydration_reads, TemplatePayloadOptions,
};

#[test]
fn out_of_range_attribute_like_an_internal_marker_remains_ordinary_html() -> crate::Result<()> {
    let name = format!("data-w-il-{}-2", usize::MAX);
    let json = generate_compiled_template("x-host", &format!("<p {name}>Text</p>"))?;
    assert!(json.contains(&name), "{json}");
    Ok(())
}

#[test]
fn static_localized_text_emits_il_without_reactive_metadata() -> crate::Result<()> {
    let json = generate_compiled_template("i18n-btn", "<button>{{@actions.save}}</button>")?;
    assert!(
        json.contains(r#""h":"<button>&#x200b;</button>""#),
        "{json}"
    );
    assert!(
        json.contains(r#""il":[[1,0,[{"m":{"key":"actions.save","args":[],"slot":0}}]]]"#),
        "{json}"
    );
    assert!(!json.contains(r#""tx":"#), "{json}");
    assert!(!json.contains(r#""a":"#), "{json}");
    assert!(!json.contains(r#""dp":"#), "{json}");
    assert!(!json.contains(r#""p":"#), "{json}");
    assert!(!json.contains(r#""tr":"#), "{json}");
    assert!(json.contains(r#""l":[3,1]"#), "{json}");
    Ok(())
}

#[test]
fn mixed_static_localized_text_and_quoted_braces_emit_single_il() -> crate::Result<()> {
    let json = generate_compiled_template(
        "i18n-mixed",
        r#"<p>Prefix &amp; {{@title "a }} b"}} ({{@files 2}})</p>"#,
    )?;
    assert!(json.contains(r#""h":"<p>&#x200b;</p>""#), "{json}");
    assert!(
        json.contains(
            r#""il":[[1,0,["Prefix & ",{"m":{"key":"title","args":[{"name":"","value":{"Text":"a }} b"}}],"slot":0}}," (",{"m":{"key":"files","args":[{"name":"","value":{"Number":"2"}}],"slot":0}},")"]]]"#
        ),
        "{json}"
    );
    assert!(!json.contains(r#""tx":"#), "{json}");
    assert!(!json.contains(r#""dp":"#), "{json}");
    assert!(!json.contains(r#""p":"#), "{json}");
    Ok(())
}

#[test]
fn root_level_static_localized_text_targets_parent_zero() -> crate::Result<()> {
    let json = generate_compiled_template("i18n-root", "{{@hello}}<span>ok</span>")?;
    assert!(json.contains(r#""h":"&#x200b;<span>ok</span>""#), "{json}");
    assert!(
        json.contains(r#""il":[[0,0,[{"m":{"key":"hello","args":[],"slot":0}}]]]"#),
        "{json}"
    );
    assert!(!json.contains(r#""tx":"#), "{json}");
    Ok(())
}

#[test]
fn fully_localized_zero_binding_attrs_omitted_from_html_and_reactive_tables() -> crate::Result<()> {
    let json = generate_compiled_template(
        "i18n-attrs",
        r#"<input placeholder="{{@search.placeholder}}" aria-label="Find &amp; {{@search.label}}" title="{{@search.title}}" aria-description="{{@search.desc}}" alt="{{@search.alt}}" label="{{@search.lbl}}" />"#,
    )?;
    assert!(json.contains(r#""h":"<input />""#), "{json}");
    assert!(
        json.contains(
            r#"[1,"placeholder",[{"m":{"key":"search.placeholder","args":[],"slot":0}}]]"#
        ),
        "{json}"
    );
    assert!(
        json.contains(
            r#"[1,"aria-label",["Find & ",{"m":{"key":"search.label","args":[],"slot":0}}]]"#
        ),
        "{json}"
    );
    assert!(json.contains(r#"[1,"title","#), "{json}");
    assert!(json.contains(r#"[1,"aria-description","#), "{json}");
    assert!(json.contains(r#"[1,"alt","#), "{json}");
    assert!(json.contains(r#"[1,"label","#), "{json}");
    assert!(!json.contains(r#""a":"#), "{json}");
    assert!(!json.contains(r#""ag":"#), "{json}");
    assert!(!json.contains(r#""dp":"#), "{json}");
    assert!(!json.contains(r#""p":"#), "{json}");
    assert!(!json.contains(r#""tr":"#), "{json}");
    Ok(())
}

#[test]
fn reactive_localized_text_and_attrs_intern_paths_and_track_deps() -> crate::Result<()> {
    let json = generate_compiled_template(
        "i18n-reactive",
        r#"<button title="{{@downloads.remove item.name}}">{{@results count=n query=term}}</button>"#,
    )?;
    assert!(json.contains(r#""h":"<button></button>""#), "{json}");
    assert!(!json.contains(r#""il":"#), "{json}");
    assert!(
        json.contains(
            r#""tx":[[[1,0],[{"m":{"key":"results","args":[{"name":"count","value":{"Path":"n"}},{"name":"query","value":{"Path":"term"}}],"slot":0}}]]]"#
        ),
        "{json}"
    );
    assert!(
        json.contains(
            r#""a":[["title",3,[{"m":{"key":"downloads.remove","args":[{"name":"","value":{"Path":"item.name"}}],"slot":0}}]]]"#
        ),
        "{json}"
    );
    assert!(json.contains(r#""ag":[[1,0,1]]"#), "{json}");
    assert!(
        json.contains(r#""p":["n","term",["item","name"]]"#),
        "{json}"
    );
    assert!(
        json.contains(r#""dp":{"n":[0],"term":[0],"item":[1]}"#),
        "{json}"
    );
    assert!(json.contains(r#""tr":["n","term","item"]"#), "{json}");
    Ok(())
}

#[test]
fn mixed_static_message_and_reactive_binding_in_same_text_run() -> crate::Result<()> {
    let json = generate_compiled_template("i18n-mix-dyn", "<p>{{@label}}: {{count}}</p>")?;
    assert!(!json.contains(r#""il":"#), "{json}");
    assert!(
        json.contains(r#""tx":[[[1,0],[{"m":{"key":"label","args":[],"slot":0}},": ",0]]]"#),
        "{json}"
    );
    assert!(json.contains(r#""p":["count"]"#), "{json}");
    assert!(json.contains(r#""tr":["count"]"#), "{json}");
    Ok(())
}

#[test]
fn repeat_row_with_static_localized_labels_preserves_blueprint_eligibility() -> crate::Result<()> {
    let html = r#"<table><tbody><for each="row in rows" key="{{row.id}}">
  <tr class="bench-row" data-row-id="{{row.id}}">
    <td>{{row.label}}</td>
    <td><button type="button" title="{{@actions.remove}}">{{@actions.remove}}</button></td>
  </tr>
</for></tbody></table>"#;
    let json = generate_compiled_template("i18n-loop", html)?;
    assert!(json.contains(r#""fs":3"#), "{json}");
    assert!(
        json.contains(r#""bp":"#),
        "expected fast-row blueprint: {json}"
    );
    assert!(
        json.contains(
            r#""il":[[4,"title",[{"m":{"key":"actions.remove","args":[],"slot":0}}]],[4,0,[{"m":{"key":"actions.remove","args":[],"slot":0}}]]]"#
        ),
        "{json}"
    );
    assert!(json.contains(r#""tr":["rows"]"#), "{json}");
    Ok(())
}

#[test]
fn repeat_row_with_reactive_message_keeps_item_scoped_and_omits_blueprint() -> crate::Result<()> {
    let html = r#"<ul><for each="item in items" key="{{item.id}}"><li>{{@downloads.remove item.name}}</li></for></ul>"#;
    let json = generate_compiled_template("i18n-loop-dyn", html)?;
    assert!(json.contains(r#""tr":["items"]"#), "{json}");
    assert!(json.contains(r#""fs":3"#), "{json}");
    assert!(!json.contains(r#""bp":"#), "{json}");
    assert!(json.contains(r#"["item","name"]"#), "{json}");
    Ok(())
}

#[test]
fn adjacent_if_directive_preserves_structural_order_without_merging() -> crate::Result<()> {
    let html =
        r#"<div>{{@before}}<if condition="show"><span>{{@inside}}</span></if>{{@after}}</div>"#;
    let json = generate_compiled_template("i18n-if-adj", html)?;
    assert!(
        json.contains(r#""h":"<div>&#x200b;<!----></div>""#),
        "{json}"
    );
    assert!(
        json.contains(
            r#""il":[[1,0,[{"m":{"key":"before","args":[],"slot":0}}]],[1,1,[{"m":{"key":"after","args":[],"slot":0}}]]]"#
        ),
        "{json}"
    );
    assert!(!json.contains(r#""tx":"#), "{json}");
    assert!(json.contains(r#""c":[[[[0],[0]],0,[1,1]]]"#), "{json}");
    assert!(json.contains(r#""dp":{"show":[0]}"#), "{json}");
    assert!(
        json.contains(r#""b":[{"h":"<span>&#x200b;</span>","l":[3,1],"il":[[1,0,[{"m":{"key":"inside","args":[],"slot":0}}]]]}]"#),
        "{json}"
    );
    assert!(json.contains(r#""p":["show"]"#), "{json}");
    assert!(json.contains(r#""tr":["show"]"#), "{json}");
    Ok(())
}

#[test]
fn repeated_adjacent_if_keeps_both_static_labels_in_il_with_zero_tx() -> crate::Result<()> {
    let html = r#"<ul><for each="row in rows"><li>{{@before}}<if condition="row.active"><span>!</span></if>{{@after}}</li></for></ul>"#;
    let json = generate_compiled_template("i18n-rep-adj", html)?;
    assert!(json.contains(r#""h":"<li>&#x200b;<!----></li>""#), "{json}");
    assert!(
        json.contains(
            r#""il":[[1,0,[{"m":{"key":"before","args":[],"slot":0}}]],[1,1,[{"m":{"key":"after","args":[],"slot":0}}]]]"#
        ),
        "{json}"
    );
    assert!(!json.contains(r#""tx":"#), "{json}");
    assert!(json.contains(r#""c":[[[[0],[1]],1,[1,1]]]"#), "{json}");
    Ok(())
}

#[test]
fn static_localized_adjacent_to_raw_stays_in_tx() -> crate::Result<()> {
    let html = r#"<div>{{{raw}}}{{@after}}</div>"#;
    let json = generate_compiled_template("i18n-raw-adj", html)?;
    assert!(!json.contains(r#""il":"#), "{json}");
    assert!(
        json.contains(r#"[{"m":{"key":"after","args":[],"slot":0}}]"#),
        "{json}"
    );
    assert!(json.contains(r#""tx":"#), "{json}");
    Ok(())
}

#[test]
fn static_message_after_if_without_preceding_text_stays_in_il() -> crate::Result<()> {
    let html = r#"<div><if condition="show"><span>x</span></if>{{@after}}</div>"#;
    let json = generate_compiled_template("i18n-if-after", html)?;
    assert!(json.contains(r#""h":"<div>&#x200b;</div>""#), "{json}");
    assert!(
        json.contains(r#""il":[[1,0,[{"m":{"key":"after","args":[],"slot":0}}]]]"#),
        "{json}"
    );
    assert!(!json.contains(r#""tx":"#), "{json}");
    assert!(json.contains(r#""c":[[[[0],[0]],0,[1,0]]]"#), "{json}");
    assert!(json.contains(r#""dp":{"show":[0]}"#), "{json}");
    Ok(())
}

#[test]
fn lazy_block_keeps_its_own_il_and_reactive_message_metadata() -> crate::Result<()> {
    let html = r#"<section><if condition="open" lazy><div><h2>{{@dialog.title}}</h2><p>{{@dialog.body count=n}}</p></div></if></section>"#;
    let payload = generate_compiled_template_with_root_source(
        html,
        html,
        TemplatePayloadOptions {
            owner: "i18n-lazy",
            shadow_dom: false,
            emit_static_host: false,
            compile_hydration_reads: true,
        },
    )?;
    assert!(
        !payload.template_json.contains(r#""il":"#),
        "{}",
        payload.template_json
    );
    assert_eq!(payload.lazy_templates.len(), 1);
    let lazy = &payload.lazy_templates[0];
    assert!(
        lazy.template_json
            .contains(r#""il":[[2,0,[{"m":{"key":"dialog.title","args":[],"slot":0}}]]]"#),
        "{}",
        lazy.template_json
    );
    assert!(
        lazy.template_json.contains(
            r#""tx":[[[3,0],[{"m":{"key":"dialog.body","args":[{"name":"count","value":{"Path":"n"}}],"slot":0}}]]]"#
        ),
        "{}",
        lazy.template_json
    );
    assert!(
        lazy.template_json.contains(r#""p":["n"]"#),
        "{}",
        lazy.template_json
    );
    assert_eq!(lazy.data.state_keys, vec!["n".to_string()]);
    Ok(())
}

#[test]
fn events_and_localized_markers_coexist_on_same_element() -> crate::Result<()> {
    let html = r#"<button @click="{onRemove(item.id)}" aria-label="{{@actions.remove item.name}}">{{@actions.short}}</button>"#;
    let json = generate_compiled_template("i18n-ev", html)?;
    assert!(
        json.contains(r#""h":"<button>&#x200b;</button>""#),
        "{json}"
    );
    assert!(
        json.contains(r#""il":[[1,0,[{"m":{"key":"actions.short","args":[],"slot":0}}]]]"#),
        "{json}"
    );
    assert!(
        json.contains(
            r#""a":[["aria-label",3,[{"m":{"key":"actions.remove","args":[{"name":"","value":{"Path":"item.name"}}],"slot":0}}]]]"#
        ),
        "{json}"
    );
    assert!(json.contains(r#""ag":[[1,0,1]]"#), "{json}");
    assert!(
        json.contains(r#""eg":[["click",[["onRemove",[["p","item.id"]],1]]]]"#),
        "{json}"
    );
    assert!(json.contains(r#""p":[["item","name"]]"#), "{json}");
    Ok(())
}

#[test]
fn forwarded_props_and_hydration_reads_track_static_and_dynamic_messages() -> crate::Result<()> {
    let html =
        r#"<my-card title="{{@card.title}}" aria-label="{{@card.aria user.name}}"></my-card>"#;
    let meta = compile_to_metadata("i18n-host", html.into(), Vec::new())?;
    assert_eq!(meta.root.child_uses.len(), 1);
    let child = &meta.root.child_uses[0];
    assert_eq!(child.tag_name, "my-card");
    assert!(child.bound_props.contains(&"title".to_string()));
    assert!(child.bound_props.contains(&"ariaLabel".to_string()));
    assert_eq!(child.dynamic_props.len(), 1);
    assert_eq!(child.dynamic_props[0].0, "ariaLabel");

    let compiled = hydration_reads::compile("i18n-host", &meta)?;
    let root_keys: Vec<&str> = compiled.plan.roots.iter().map(|r| r.key.as_str()).collect();
    assert_eq!(root_keys, vec!["user"]);
    assert_eq!(compiled.triggers.child_uses.len(), 1);
    assert_eq!(compiled.triggers.child_uses[0].dynamic_props.len(), 1);
    Ok(())
}

#[test]
fn inert_template_does_not_leak_static_i18n_inits() -> crate::Result<()> {
    let html = r#"<div><template><p>{{@inert}}</p></template><span>{{@live}}</span></div>"#;
    let json = generate_compiled_template("i18n-inert", html)?;
    assert!(!json.contains("inert"), "{json}");
    assert!(
        json.contains(r#""il":[[3,0,[{"m":{"key":"live","args":[],"slot":0}}]]]"#),
        "{json}"
    );
    Ok(())
}

#[test]
fn inert_template_excludes_dynamic_text_attr_events_and_paths_from_sibling() -> crate::Result<()> {
    let html = r#"<div><template><i title="{{@greeting user}}" data-x="{{secret}}" @click="{nope(arg)}">{{@greeting user}}</i><b>Static</b></template><p>Keep</p></div>"#;
    let json = generate_compiled_template("i18n-inert-dyn", html)?;
    assert!(
        json.contains(r#""h":"<div><template><i></i><b>Static</b></template><p>Keep</p></div>""#),
        "{json}"
    );
    assert!(!json.contains(r#""tx":"#), "{json}");
    assert!(!json.contains(r#""a":"#), "{json}");
    assert!(!json.contains(r#""ag":"#), "{json}");
    assert!(!json.contains(r#""il":"#), "{json}");
    assert!(!json.contains(r#""eg":"#), "{json}");
    assert!(!json.contains(r#""dp":"#), "{json}");
    assert!(!json.contains(r#""p":"#), "{json}");
    assert!(!json.contains(r#""tr":"#), "{json}");
    assert!(!json.contains("greeting"), "{json}");
    assert!(!json.contains("secret"), "{json}");
    Ok(())
}

#[test]
fn dynamic_localized_attr_decodes_html_entities_in_static_segments() -> crate::Result<()> {
    let html = r#"<button aria-label="Find &amp; {{@result name}} &gt; ok">Go</button>"#;
    let json = generate_compiled_template("i18n-dyn-attr-ent", html)?;
    assert!(
        json.contains(
            r#""a":[["aria-label",3,["Find & ",{"m":{"key":"result","args":[{"name":"","value":{"Path":"name"}}],"slot":0}}," > ok"]]]"#
        ),
        "{json}"
    );
    assert!(!json.contains("&amp;"), "{json}");
    assert!(!json.contains("&gt;"), "{json}");
    Ok(())
}

#[test]
fn host_only_reactive_message_inside_static_repeat_projects_row_frames() -> crate::Result<()> {
    use super::finalize_hydration_reads;
    use crate::plugin::{ComponentTemplateArtifact, StateSurface};
    use webui_protocol::{ComponentData, InitialStateStrategy, StateProjectionMode, WebUIProtocol};

    let html =
        r#"<ul><for each="row in rows"><li>{{row.name}}<b>{{@limit limit}}</b></li></for></ul>"#;
    let payload = generate_compiled_template_with_root_source(
        html,
        html,
        TemplatePayloadOptions {
            owner: "i18n-host-repeat",
            shadow_dom: false,
            emit_static_host: false,
            compile_hydration_reads: true,
        },
    )?;
    let mut protocol = WebUIProtocol {
        initial_state_strategy: InitialStateStrategy::Components as i32,
        ..WebUIProtocol::default()
    };
    protocol.components.insert(
        "i18n-host-repeat".to_string(),
        ComponentData {
            hydration_mode: StateProjectionMode::Keys as i32,
            hydration_keys: vec!["limit".to_string()],
            ..ComponentData::default()
        },
    );
    let mut artifact = ComponentTemplateArtifact::webui(
        "i18n-host-repeat".to_string(),
        payload.template_json,
        false,
    )
    .with_hydration(StateSurface::keys(vec!["limit".to_string()]))
    .with_template_roots(payload.navigation_roots)
    .scripted(true);
    artifact.hydration_reads = payload.hydration_reads;
    artifact.reactive_read_triggers = payload.reactive_read_triggers;
    let mut artifacts = vec![artifact];

    finalize_hydration_reads(&mut protocol, &mut artifacts);

    let Some(plan) = protocol.hydration_reads.get("i18n-host-repeat") else {
        panic!("repeat row frames must be projected for host-only reactive message");
    };
    let root_keys: Vec<&str> = plan.roots.iter().map(|r| r.key.as_str()).collect();
    assert!(
        root_keys.contains(&"rows"),
        "expected `rows` repeat collection projected in hydration_reads: {plan:?}"
    );
    let Some(rows_root) = plan.roots.iter().find(|r| r.key == "rows") else {
        panic!("expected `rows` root in plan: {plan:?}");
    };
    let rows_node = &plan.nodes[rows_root.node as usize];
    assert!(
        !rows_node.repeats.is_empty(),
        "expected repeat edge on `rows` node so SSR row frames hydrate: {rows_node:?}"
    );
    Ok(())
}

#[test]
fn non_localized_repeat_does_not_gain_extra_row_projection() -> crate::Result<()> {
    use super::finalize_hydration_reads;
    use crate::plugin::{ComponentTemplateArtifact, StateSurface};
    use webui_protocol::{ComponentData, InitialStateStrategy, StateProjectionMode, WebUIProtocol};

    let html = r#"<ul><for each="row in rows"><li>{{row.name}}<b>{{limit}}</b></li></for></ul>"#;
    let payload = generate_compiled_template_with_root_source(
        html,
        html,
        TemplatePayloadOptions {
            owner: "plain-host-repeat",
            shadow_dom: false,
            emit_static_host: false,
            compile_hydration_reads: true,
        },
    )?;
    let mut protocol = WebUIProtocol {
        initial_state_strategy: InitialStateStrategy::Components as i32,
        ..WebUIProtocol::default()
    };
    protocol.components.insert(
        "plain-host-repeat".to_string(),
        ComponentData {
            hydration_mode: StateProjectionMode::Keys as i32,
            hydration_keys: vec!["limit".to_string()],
            ..ComponentData::default()
        },
    );
    let mut artifact = ComponentTemplateArtifact::webui(
        "plain-host-repeat".to_string(),
        payload.template_json,
        false,
    )
    .with_hydration(StateSurface::keys(vec!["limit".to_string()]))
    .with_template_roots(payload.navigation_roots)
    .scripted(true);
    artifact.hydration_reads = payload.hydration_reads;
    artifact.reactive_read_triggers = payload.reactive_read_triggers;
    let mut artifacts = vec![artifact];

    finalize_hydration_reads(&mut protocol, &mut artifacts);

    let projected_rows = protocol
        .hydration_reads
        .get("plain-host-repeat")
        .is_some_and(|plan| plan.roots.iter().any(|r| r.key == "rows"));
    assert!(
        !projected_rows,
        "non-i18n repeat must not gain extra `rows` projection"
    );
    Ok(())
}

#[test]
fn rejects_disallowed_attributes_raw_braces_and_style_markers() {
    for html in [
        r#"<a href="{{@links.home}}">x</a>"#,
        r#"<div class="{{@cls}}">x</div>"#,
        r#"<p>{{{@raw}}}</p>"#,
        r#"<p title="{{{@raw}}}">x</p>"#,
        r#"<style>.a { content: "{{@bad}}"; }</style>"#,
    ] {
        let Err(crate::ParserError::Template(diag)) = generate_compiled_template("i18n-err", html)
        else {
            panic!("expected a diagnostic for {html}");
        };
        assert_eq!(
            diag.error_code(),
            Some(crate::codes::UNSUPPORTED_MESSAGE_CONTEXT),
            "{html}"
        );
    }
}
