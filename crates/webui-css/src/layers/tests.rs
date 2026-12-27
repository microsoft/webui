// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

#![allow(clippy::disallowed_methods)]

use std::borrow::Cow;

use super::{
    compute_specificity, lower_cascade_layers, LayerLowerError, LayerLowerOptions,
    SelectorSpecificity,
};

fn layers(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_string()).collect()
}

fn lower(css: &str, order: &[&str]) -> Result<String, LayerLowerError> {
    let list = layers(order);
    lower_cascade_layers(css, &LayerLowerOptions { layers: &list }).map(Cow::into_owned)
}

#[test]
fn fast_path_borrows_without_allocating_when_no_layers_present() {
    let list = layers(&["reset", "atoms"]);
    let css = ".btn { color: red; } .card:hover { padding: 8px; }";
    let result = lower_cascade_layers(css, &LayerLowerOptions { layers: &list }).unwrap();
    assert!(matches!(result, Cow::Borrowed(_)));
    assert_eq!(result.as_ref(), css);
}

#[test]
fn empty_layer_order_is_a_zero_allocation_noop() {
    let css = "@layer atoms { .btn { color: red; } }";
    let result = lower_cascade_layers(css, &LayerLowerOptions { layers: &[] }).unwrap();
    assert!(matches!(result, Cow::Borrowed(_)));
    assert_eq!(result.as_ref(), css);
}

#[test]
fn lowers_declared_layers_in_order_and_places_unlayered_last() {
    let css = r#"
@layer reset, atoms, molecules;
.override { color: black; }
@layer molecules { .card .btn { padding: 12px; } }
@layer atoms { .btn { padding: 8px; } }
@layer reset { * { box-sizing: border-box; } }
"#;
    let out = lower(css, &["reset", "atoms", "molecules"]).unwrap();
    assert!(!out.contains("@layer"), "no @layer should remain: {out}");

    let reset_pos = out.find(":where(*){ box-sizing: border-box; }").unwrap();
    let atoms_pos = out.find(":where(.btn){ padding: 8px; }").unwrap();
    let mol_pos = out.find(":where(.card .btn){ padding: 12px; }").unwrap();
    let unlayered_pos = out.find(".override { color: black; }").unwrap();
    assert!(reset_pos < atoms_pos, "{out}");
    assert!(atoms_pos < mol_pos, "{out}");
    assert!(mol_pos < unlayered_pos, "{out}");
}

#[test]
fn sorts_rules_within_a_layer_by_specificity_and_splits_selector_lists() {
    let css = r#"
@layer atoms {
  #hero .btn, .btn { background: blue; }
  .btn.primary { background: navy; }
  button { background: gray; }
  .btn { background: silver; }
}
"#;
    let out = lower(css, &["atoms"]).unwrap();
    let type_pos = out.find(":where(button){ background: gray; }").unwrap();
    let first_class = out.find(":where(.btn){ background: blue; }").unwrap();
    let second_class = out.find(":where(.btn){ background: silver; }").unwrap();
    let two_class = out
        .find(":where(.btn.primary){ background: navy; }")
        .unwrap();
    let id_class = out.find(":where(#hero .btn){ background: blue; }").unwrap();

    assert!(type_pos < first_class, "{out}");
    assert!(first_class < second_class, "stable tie-break: {out}");
    assert!(second_class < two_class, "{out}");
    assert!(two_class < id_class, "{out}");
}

#[test]
fn keeps_pseudo_elements_and_host_outside_where_and_avoids_double_wrapping() {
    let css = r#"
@layer atoms {
  .btn::before { content: ""; }
  .btn:hover:after { content: "x"; }
  ::selection { background: yellow; }
  :host(.dark) { display: block; }
  :where(.already) { color: inherit; }
}
"#;
    let out = lower(css, &["atoms"]).unwrap();
    assert!(
        out.contains(":where(.btn)::before{ content: \"\"; }"),
        "{out}"
    );
    assert!(
        out.contains(":where(.btn:hover):after{ content: \"x\"; }"),
        "{out}"
    );
    assert!(out.contains("::selection{ background: yellow; }"), "{out}");
    assert!(
        out.contains(":host(:where(.dark)){ display: block; }") && !out.contains(":where(:host"),
        "{out}"
    );
    assert!(
        out.contains(":where(.already){ color: inherit; }") && !out.contains(":where(:where("),
        "{out}"
    );
}

#[test]
fn shadow_host_and_slotted_rules_preserve_unlayered_and_layer_precedence() {
    let host_css = r#"
@layer base { :host(.a.b) { display: inline; } }
@layer atoms { :host(.dark) { display: block; } :host-context(.theme.dark) { color: white; } }
:host { display: flex; }
"#;
    let host_out = lower(host_css, &["base", "atoms"]).unwrap();
    let base_pos = host_out
        .find(":host(:where(.a.b)){ display: inline; }")
        .unwrap();
    let atoms_pos = host_out
        .find(":host(:where(.dark)){ display: block; }")
        .unwrap();
    let ctx_pos = host_out
        .find(":host-context(:where(.theme.dark)){ color: white; }")
        .unwrap();
    let unlayered_pos = host_out.find(":host { display: flex; }").unwrap();
    assert!(
        base_pos < atoms_pos && atoms_pos < ctx_pos && ctx_pos < unlayered_pos,
        "{host_out}"
    );
    // All lowered host selectors share the (0, 1, 0) floor so unlayered `:host` wins.
    assert_eq!(
        compute_specificity(":host(:where(.a.b))"),
        SelectorSpecificity {
            ids: 0,
            classes: 1,
            types: 0
        }
    );
    assert_eq!(
        compute_specificity(":host(:where(.dark))"),
        SelectorSpecificity {
            ids: 0,
            classes: 1,
            types: 0
        }
    );
    assert_eq!(
        compute_specificity(":host-context(:where(.theme.dark))"),
        SelectorSpecificity {
            ids: 0,
            classes: 1,
            types: 0
        }
    );

    let slotted_css = r#"
@layer base { ::slotted(.heavy.item) { color: red; } }
@layer atoms { slot.main::slotted(.x) { color: green; } ::slotted(span) { color: yellow; } }
::slotted(*) { color: blue; }
"#;
    let slotted_out = lower(slotted_css, &["base", "atoms"]).unwrap();
    let base_slot = slotted_out
        .find("::slotted(:where(.heavy.item)){ color: red; }")
        .unwrap();
    // Within `atoms`, `::slotted(span)` (0,0,2) sorts before `slot.main::slotted(.x)` (0,2,2).
    let span_slot = slotted_out
        .find("::slotted(:where(span)){ color: yellow; }")
        .unwrap();
    let main_slot = slotted_out
        .find(":where(slot.main)::slotted(:where(.x)){ color: green; }")
        .unwrap();
    let unlayered_slot = slotted_out.find("::slotted(*) { color: blue; }").unwrap();
    assert!(
        base_slot < span_slot && span_slot < main_slot && main_slot < unlayered_slot,
        "{slotted_out}"
    );
    assert_eq!(
        compute_specificity(":where(slot.main)::slotted(:where(.x))"),
        SelectorSpecificity {
            ids: 0,
            classes: 0,
            types: 1
        }
    );

    // Selectors whose residual specificity cannot be reduced to the safe floor must fail explicitly.
    for bad in [
        "@layer atoms { :host .title { color: red; } }",
        "@layer atoms { :host > span { color: red; } }",
        "@layer atoms { :host:hover { color: red; } }",
        "@layer atoms { :host(.a):host(.b) { color: red; } }",
        "@layer atoms { ::slotted(.x):hover { color: red; } }",
        "@layer atoms { .btn::part(label):hover { color: red; } }",
    ] {
        assert!(
            matches!(
                lower(bad, &["atoms"]),
                Err(LayerLowerError::UnsupportedSelectorInLayer { .. })
            ),
            "expected UnsupportedSelectorInLayer for `{bad}`"
        );
    }
}

#[test]
fn handles_media_inside_layer_and_layer_inside_media_with_coalescing() {
    let css = r#"
@layer atoms {
  @media (prefers-color-scheme: dark) {
    .btn.primary { color: white; }
    .btn { color: #eee; }
  }
}
@media (prefers-color-scheme: dark) {
  @layer reset {
    body { background: #111; }
  }
}
"#;
    let out = lower(css, &["reset", "atoms"]).unwrap();
    assert!(!out.contains("@layer"), "{out}");
    // All three share the identical @media wrapper and coalesce into one block.
    assert_eq!(
        out.matches("@media (prefers-color-scheme: dark)").count(),
        1,
        "{out}"
    );
    let body_pos = out.find(":where(body)").unwrap();
    let btn_pos = out.find(":where(.btn){").unwrap();
    let primary_pos = out.find(":where(.btn.primary)").unwrap();
    assert!(body_pos < btn_pos && btn_pos < primary_pos, "{out}");
}

#[test]
fn preserves_keyframes_font_face_and_charset_intact() {
    let css = r#"
@charset "UTF-8";
@layer atoms {
  @keyframes fade { from { opacity: 0; } to { opacity: 1; } }
  @font-face { font-family: "Test"; src: local("Test"); }
  .fade { animation: fade 1s; }
}
"#;
    let out = lower(css, &["atoms"]).unwrap();
    assert!(out.starts_with("@charset \"UTF-8\";"), "{out}");
    assert!(
        out.contains("@keyframes fade { from { opacity: 0; } to { opacity: 1; } }"),
        "{out}"
    );
    assert!(out.contains("@font-face"), "{out}");
    assert!(out.contains(":where(.fade)"), "{out}");
}

#[test]
fn supports_nested_and_dotted_sublayers() {
    let css = r#"
@layer base {
  .root { color: black; }
  @layer reset {
    a { color: inherit; }
  }
}
"#;
    let out = lower(css, &["base.reset", "base"]).unwrap();
    let reset_pos = out.find(":where(a)").unwrap();
    let base_pos = out.find(":where(.root)").unwrap();
    assert!(reset_pos < base_pos, "{out}");
}

#[test]
fn rejects_important_inside_lowered_layer_but_allows_it_unlayered() {
    let layered_err = lower("@layer atoms { .a { color: red !important; } }", &["atoms"])
        .expect_err("!important in lowered layer must fail");
    assert_eq!(
        layered_err,
        LayerLowerError::ImportantInLayer {
            layer: "atoms".to_string()
        }
    );

    // Unlayered !important and string literal "!important" in layer are allowed.
    let ok = lower(
        r#"@layer atoms { .a::after { content: "!important"; } } .b { color: red !important; }"#,
        &["atoms"],
    )
    .unwrap();
    assert!(ok.contains(".b { color: red !important; }"), "{ok}");
}

#[test]
fn rejects_unsupported_layer_constructs_explicitly() {
    assert_eq!(
        lower("@layer { .a { color: red; } }", &["atoms"]),
        Err(LayerLowerError::AnonymousLayer)
    );
    assert_eq!(
        lower("@layer unknown { .a { color: red; } }", &["atoms"]),
        Err(LayerLowerError::UndeclaredLayer {
            name: "unknown".to_string()
        })
    );
    assert_eq!(
        lower("@layer b, a;", &["a", "b"]),
        Err(LayerLowerError::ConflictingLayerOrder {
            earlier: "b".to_string(),
            later: "a".to_string()
        })
    );
    assert_eq!(
        lower("@import \"foo.css\" layer(atoms);", &["atoms"]),
        Err(LayerLowerError::LayeredImport)
    );
    assert_eq!(
        lower("@layer atoms { .a { color: revert-layer; } }", &["atoms"]),
        Err(LayerLowerError::RevertLayerKeyword)
    );
    assert_eq!(
        lower(
            "@layer atoms { .a { &:hover { color: red; } } }",
            &["atoms"]
        ),
        Err(LayerLowerError::NestedRuleInLayer {
            layer: "atoms".to_string(),
            selector: ".a".to_string()
        })
    );
    assert_eq!(
        lower("@layer atoms { .a { color: red; }", &["atoms"]),
        Err(LayerLowerError::UnbalancedBraces)
    );
}

#[test]
fn preserves_descendant_space_before_pseudo_element_and_line_comments() {
    let css = r#"
//! Legal header
@layer atoms {
  .card ::before { content: "descendant"; }
  .card > ::after { content: "child"; }
  // non-legal line comment
  .card::before { content: "self"; }
}
"#;
    let out = lower(css, &["atoms"]).unwrap();
    assert!(out.contains("//! Legal header"), "{out}");
    assert!(!out.contains("non-legal line comment"), "{out}");
    assert!(
        out.contains(":where(.card *)::before{ content: \"descendant\"; }"),
        "descendant combinator before pseudo-element must remain descendant: {out}"
    );
    assert!(
        out.contains(":where(.card > *)::after{ content: \"child\"; }"),
        "child combinator before pseudo-element must remain child: {out}"
    );
    assert!(
        out.contains(":where(.card)::before{ content: \"self\"; }"),
        "{out}"
    );
}

#[test]
fn computes_selectors_level_4_specificity_accurately() {
    let s = |sel| compute_specificity(sel);
    assert_eq!(
        s("*"),
        SelectorSpecificity {
            ids: 0,
            classes: 0,
            types: 0
        }
    );
    assert_eq!(
        s("div"),
        SelectorSpecificity {
            ids: 0,
            classes: 0,
            types: 1
        }
    );
    assert_eq!(
        s(".btn:hover::before"),
        SelectorSpecificity {
            ids: 0,
            classes: 2,
            types: 1
        }
    );
    assert_eq!(
        s("#app > ul li.active[data-x='1']"),
        SelectorSpecificity {
            ids: 1,
            classes: 2,
            types: 2
        }
    );
    assert_eq!(
        s(":where(#app .btn.primary)"),
        SelectorSpecificity {
            ids: 0,
            classes: 0,
            types: 0
        }
    );
    assert_eq!(
        s(":is(#a, .b.c) span"),
        SelectorSpecificity {
            ids: 1,
            classes: 0,
            types: 1
        }
    );
    assert_eq!(
        s(":not(.a, #b.c)"),
        SelectorSpecificity {
            ids: 1,
            classes: 1,
            types: 0
        }
    );
    assert_eq!(
        s("li:nth-child(2n+1 of .item.featured)"),
        SelectorSpecificity {
            ids: 0,
            classes: 3,
            types: 1
        }
    );
    assert_eq!(
        s("svg|path.icon"),
        SelectorSpecificity {
            ids: 0,
            classes: 1,
            types: 1
        }
    );
}
