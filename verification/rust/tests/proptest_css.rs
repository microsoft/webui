// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use proptest::prelude::*;
use webui_css::{minify_css, minify_css_into, CssMinifyOptions};

fn arb_selector() -> impl Strategy<Value = String> {
    prop_oneof![
        Just(".card".to_string()),
        Just("#main > .item:not(.hidden)".to_string()),
        Just(":host([open]) ::slotted(span)".to_string()),
        Just("ul > li + li:nth-child(2n + 1)".to_string()),
        Just("a[href^=\"https://\"]::after".to_string()),
        Just(".foo\\:bar".to_string()),
    ]
}

fn arb_token_name() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("colorBrand".to_string()),
        Just("spacingMd".to_string()),
        Just("radius-sm".to_string()),
        Just("surface_bg".to_string()),
    ]
}

fn arb_decl() -> impl Strategy<Value = (String, Option<String>)> {
    prop_oneof![
        arb_token_name().prop_map(|tok| (format!("color: var(--{tok}, #ff00aa);"), Some(tok))),
        Just(("margin: 0px 10px 0px 10px;".to_string(), None)),
        Just(("padding: 12px 12px 12px 12px;".to_string(), None)),
        Just((
            "background-color: rgba(255, 0, 128, 0.5);".to_string(),
            None
        )),
        Just(("border: 1px solid #ffffff;".to_string(), None)),
        Just(("width: calc(100% - 2 * 8px);".to_string(), None)),
        Just(("content: \"/* keep */ ) ; {\";".to_string(), None)),
        Just(("display: flex; gap: 0.5rem;".to_string(), None)),
        Just(("--local-pad: 4px;".to_string(), None)),
    ]
}

fn arb_stylesheet() -> impl Strategy<Value = (String, Vec<String>)> {
    prop::collection::vec(
        (arb_selector(), prop::collection::vec(arb_decl(), 1..5)),
        1..6,
    )
    .prop_map(|rules| {
        let mut css = String::new();
        let mut tokens = Vec::new();
        for (i, (sel, decls)) in rules.into_iter().enumerate() {
            if i % 2 == 1 {
                css.push_str("/* comment */ ");
            }
            css.push_str(&sel);
            css.push_str(" { ");
            for (decl, tok) in decls {
                css.push_str(&decl);
                css.push(' ');
                if let Some(t) = tok {
                    tokens.push(t);
                }
            }
            css.push_str("}\n");
        }
        (css, tokens)
    })
}

proptest! {
    #[test]
    fn minify_css_is_idempotent_and_preserves_tokens((css, tokens) in arb_stylesheet()) {
        let default_opts = CssMinifyOptions::default();
        let once = minify_css(&css, default_opts);
        let twice = minify_css(&once, default_opts);
        prop_assert_eq!(&twice, &once, "minifier is not idempotent on:\n{}", css);

        let mut into_buf = String::from("/*prefix*/");
        minify_css_into(&css, default_opts, &mut into_buf);
        prop_assert_eq!(&into_buf["/*prefix*/".len()..], once.as_str());

        for tok in &tokens {
            let needle = format!("--{tok}");
            prop_assert!(
                once.contains(&needle),
                "lost token {} in minified output:\ninput: {}\noutput: {}",
                needle,
                css,
                once
            );
        }

        for preserve_legal_comments in [false, true] {
            let opts = CssMinifyOptions {
                preserve_legal_comments,
                ..CssMinifyOptions::default()
            };
            let mut a = String::new();
            minify_css_into(&css, opts, &mut a);
            let mut b = String::new();
            minify_css_into(&a, opts, &mut b);
            prop_assert_eq!(&b, &a, "non-idempotent under preserve_legal_comments={}", preserve_legal_comments);
        }
    }

    #[test]
    fn minify_css_never_panics_and_converges_on_arbitrary_input(raw in "\\PC{0,160}") {
        let opts = CssMinifyOptions::default();
        let once = minify_css(&raw, opts);
        let twice = minify_css(&once, opts);
        let thrice = minify_css(&twice, opts);
        prop_assert_eq!(&thrice, &twice, "did not converge on malformed input: {:?}", raw);
    }
}
