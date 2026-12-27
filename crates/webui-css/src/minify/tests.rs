// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use super::{minify_css, minify_css_into, CommentRetention, CssMinifyOptions};

fn classify_signal_comment(comment: &str) -> Option<CommentRetention> {
    let inner = comment.strip_prefix("/*")?.strip_suffix("*/")?.trim();
    let is_signal = (inner.starts_with("{{{") && inner.ends_with("}}}"))
        || (inner.starts_with("{{") && inner.ends_with("}}"));
    is_signal.then_some(CommentRetention::KeepAsToken)
}

fn webui_options(preserve_legal_comments: bool) -> CssMinifyOptions {
    CssMinifyOptions {
        preserve_legal_comments,
        allow_line_comments: true,
        classify_comment: Some(classify_signal_comment),
        ..CssMinifyOptions::default()
    }
}

fn minify(css: &str) -> String {
    minify_css(css, webui_options(true))
}

fn assert_minifies_and_idempotent(input: &str, expected: &str) {
    let once = minify(input);
    assert_eq!(once, expected, "first pass mismatch for:\n{input}");
    let twice = minify(&once);
    assert_eq!(twice, once, "minifier is not idempotent for:\n{input}");
}

#[test]
fn preserves_quoted_strings_and_unquoted_urls() {
    assert_minifies_and_idempotent(
        r#".a::before { content: "hello   /* not a comment */ \"quoted\" \
world"; }"#,
        r#".a:before{content:"hello   /* not a comment */ \"quoted\" \
world"}"#,
    );
    assert_minifies_and_idempotent(
        ".a { content: 'a  :  b  ;  // not a comment'; }",
        ".a{content:\"a  :  b  ;  // not a comment\"}",
    );
    assert_minifies_and_idempotent(
        ".a { background: url(  https://example.com/a/*b.png  ) no-repeat; }",
        ".a{background:url(https://example.com/a/*b.png) no-repeat}",
    );
    assert_minifies_and_idempotent(
        r#".a { background: url(  "https://example.com/a b.png"  ); }"#,
        r#".a{background:url("https://example.com/a b.png")}"#,
    );
    assert_minifies_and_idempotent(
        r#".a { background: url(  "https://example.com/icon.svg"  ); }"#,
        ".a{background:url(https://example.com/icon.svg)}",
    );
    assert_minifies_and_idempotent(
        r".a { background: url(foo\ ); }",
        r".a{background:url(foo\ )}",
    );
    assert_minifies_and_idempotent(
        ".a { mask-image: url(data:image/svg+xml,%3Csvg%20viewBox%3D%220%200%2012%2012%22%3E%3C%2Fsvg%3E); }",
        ".a{mask-image:url(data:image/svg+xml,%3Csvg%20viewBox%3D%220%200%2012%2012%22%3E%3C%2Fsvg%3E)}",
    );
}

#[test]
fn preserves_css_escapes_and_hex_trailing_space() {
    // Hex escape consumes ONE trailing space; second space is descendant combinator.
    assert_minifies_and_idempotent(r".\26 x { color: red; }", r".\26 x{color:red}");
    assert_minifies_and_idempotent(r".\26  span { color: red; }", r".\26  span{color:red}");
    assert_minifies_and_idempotent(r".\26   span { color: red; }", r".\26  span{color:red}");
    assert_minifies_and_idempotent(".\x5c26\r\nx { color: red; }", r".\26 x{color:red}");
    assert_minifies_and_idempotent(r".foo\:bar { color: red; }", r".foo\:bar{color:red}");
    assert_minifies_and_idempotent(r".\31 23 { color: red; }", r".\31 23{color:red}");
}

#[test]
fn preserves_custom_property_semantics_and_var_fallbacks() {
    assert_minifies_and_idempotent(
        ":host { --empty: ; --space:   ; color: red; }",
        ":host{--empty: ;--space: ;color:red}",
    );
    assert_minifies_and_idempotent(":host { --empty: ; }", ":host{--empty: }");
    assert_minifies_and_idempotent(
        ":host { --custom: 0px; --angle: 0deg; --dec: 0.5; --hex: #aabbcc; }",
        ":host{--angle:0deg;--custom:0px;--dec:0.5;--hex:#aabbcc}",
    );
    assert_minifies_and_idempotent(
        ".a { color: var(--x, ); background: var(--y,   ); border: var(--z,); }",
        ".a{background:var(--y, );border:var(--z,);color:var(--x, )}",
    );
    assert_minifies_and_idempotent(
        ".a { color: var( --a , var( --b , red ) ); }",
        ".a{color:var(--a,var(--b,red))}",
    );
    assert_minifies_and_idempotent(
        ".a { padding: calc(var(--pad, 0px) + 4px); }",
        ".a{padding:calc(var(--pad,0px) + 4px)}",
    );
    assert_minifies_and_idempotent(
        ".a { --url: https://example.com/a; --label: foo: bar; }",
        ".a{--label:foo: bar;--url:https://example.com/a}",
    );
    assert_minifies_and_idempotent(
        ".a { --mixin: { color: red; }; color: blue; }",
        ".a{--mixin:{color: red;};color:blue}",
    );
}

#[test]
fn preserves_math_function_operators_and_zero_units() {
    assert_minifies_and_idempotent(
        ".a { width: calc( 100% - 20px ); height: calc( 0px + var(--h) ); }",
        ".a{height:calc(0px + var(--h));width:calc(100% - 20px)}",
    );
    assert_minifies_and_idempotent(
        ".a { width: calc( 100% - ( 20px + 10px ) ); }",
        ".a{width:calc(100% - (20px + 10px))}",
    );
    assert_minifies_and_idempotent(
        ".a { width: calc( ( 100% - 20px ) / 2 ); }",
        ".a{width:calc((100% - 20px)/2)}",
    );
    assert_minifies_and_idempotent(
        ".a { width: calc( var(--a) * -1 ); height: calc( var(--b) / -2 ); }",
        ".a{height:calc(var(--b)/-2);width:calc(var(--a)*-1)}",
    );
    assert_minifies_and_idempotent(
        ".a { width: min( 0px , var(--w) ); max-width: max( 0rem , 50% ); font-size: clamp( 0px , 1rem + 2vw , 3rem ); }",
        ".a{font-size:clamp(0px,1rem + 2vw,3rem);max-width:max(0rem,50%);width:min(0px,var(--w))}",
    );
    assert_minifies_and_idempotent(
        ".a { width: calc( 10px + -5px ); }",
        ".a{width:calc(10px + -5px)}",
    );
}

#[test]
fn preserves_descendant_combinators_and_handles_explicit_combinators() {
    assert_minifies_and_idempotent("div :hover { color: red; }", "div :hover{color:red}");
    assert_minifies_and_idempotent("div:hover { color: red; }", "div:hover{color:red}");
    assert_minifies_and_idempotent(
        "a :is( .b , .c ) { color: red; }",
        "a :is(.b,.c){color:red}",
    );
    assert_minifies_and_idempotent(
        ":host ::slotted( * ) { color: red; }",
        ":host ::slotted(*){color:red}",
    );
    assert_minifies_and_idempotent(
        "div [attr = \"x\" i] { color: red; }",
        "div [attr=x i]{color:red}",
    );
    assert_minifies_and_idempotent(
        "div [attr=\"x\"i] [n=\"123\"] [neg=\"-1\"] [sp=\"a b\"] [empty=\"\"] { color: red; }",
        "div [attr=\"x\"i] [n=\"123\"] [neg=\"-1\"] [sp=\"a b\"] [empty=\"\"]{color:red}",
    );
    assert_minifies_and_idempotent(
        "a .b , div * , .a #b , ::part(x) span { color: red; }",
        ".a #b,::part(x) span,a .b,div *{color:red}",
    );
    assert_minifies_and_idempotent(
        "div > p + span ~ a { color: red; }",
        "div>p+span~a{color:red}",
    );
    assert_minifies_and_idempotent(
        ":host([size=\"small\"]) .content { padding: 0; }",
        ":host([size=small]) .content{padding:0}",
    );
    assert_minifies_and_idempotent(
        ":has( > .child ) { display: block; }",
        ":has(>.child){display:block}",
    );
    assert_minifies_and_idempotent(
        "div[a ~= \"b\"] [c |= \"d\"] { color: red; }",
        "div[a~=b] [c|=d]{color:red}",
    );
}

#[test]
fn handles_css_nesting_without_misclassifying_selectors_as_declarations() {
    assert_minifies_and_idempotent(
        r".card {
            color: red;
            & .child {
                margin: 0px;
            }
            &:hover {
                color: blue;
            }
            .b:hover {
                background: #aabbcc;
            }
            a:hover {
                text-decoration: underline;
            }
            div :hover {
                opacity: 0.5;
            }
            div::before {
                content: '';
            }
            @media (min-width: 600px) {
                display: grid;
                .nested > span {
                    gap: 0.5rem;
                }
            }
        }",
        ".card{color:red;& .child{margin:0}&:hover{color:blue}.b:hover{background:#abc}a:hover{text-decoration:underline}div :hover{opacity:.5}div:before{content:\"\"}@media(min-width:600px){display:grid;.nested>span{gap:.5rem}}}",
    );
}

#[test]
fn preserves_at_rule_keywords_ranges_and_selector_queries() {
    assert_minifies_and_idempotent(
        "@media not all and ( min-width: 600px ) { .a { display: block; } }",
        "@media not all and (min-width:600px){.a{display:block}}",
    );
    assert_minifies_and_idempotent(
        "@supports ( selector( :is( * ) ) ) and ( display: grid ) { .a { display: grid; } }",
        "@supports(selector(:is(*))) and (display:grid){.a{display:grid}}",
    );
    assert_minifies_and_idempotent(
        "@supports selector( div :hover ) { div :hover { color: red; } }",
        "@supports selector(div :hover){div :hover{color:red}}",
    );
    assert_minifies_and_idempotent(
        "@supports (--foo: ) { .a { color: red; } }",
        "@supports(--foo: ){.a{color:red}}",
    );
    assert_minifies_and_idempotent(
        "@container bento ( width >= 569px ) and ( width < 905px ) { .a { gap: 1rem; } }",
        "@container bento (width>=569px) and (width<905px){.a{gap:1rem}}",
    );
    assert_minifies_and_idempotent(
        "@scope ( :host ) to ( .limit ) { :scope > .a { color: red; } }",
        "@scope(:host) to (.limit){:scope>.a{color:red}}",
    );
    assert_minifies_and_idempotent("@layer base , components ;", "@layer base,components;");
    assert_minifies_and_idempotent(r#"@charset "UTF-8";"#, r#"@charset "UTF-8";"#);
    assert_minifies_and_idempotent(
        "@keyframes spin { from { transform: rotate(0deg); left: 0px; } 100% { transform: rotate(360deg); } }",
        "@keyframes spin{0%{left:0px;transform:rotate(0deg)}to{transform:rotate(360deg)}}",
    );
    assert_minifies_and_idempotent(
        "@property --len { syntax: \"<length>\"; inherits: false; initial-value: 0px; }",
        "@property --len{inherits:false;initial-value:0px;syntax:\"<length>\"}",
    );
}

#[test]
fn preserves_nth_child_an_plus_b_and_of_clause() {
    assert_minifies_and_idempotent(
        "li:nth-child( 2n + 1 ) { color: red; }",
        "li:nth-child(2n + 1){color:red}",
    );
    assert_minifies_and_idempotent(
        "li:nth-child( -n + 3 ) { color: red; }",
        "li:nth-child(-n + 3){color:red}",
    );
    assert_minifies_and_idempotent(
        "li:nth-child( 2n + 1 of .item > span ) { color: red; }",
        "li:nth-child(2n + 1 of .item>span){color:red}",
    );
    assert_minifies_and_idempotent(
        "li:nth-child( 2 of [slot = \"preview\"] ) { color: red; }",
        "li:nth-child(2 of [slot=preview]){color:red}",
    );
}

#[test]
fn handles_comments_legal_comments_and_signal_comments() {
    let input = r"
        /* strip me */
        /*! keep legal */
        // strip line comment
        /* @license MIT */
        /*{{tokens}}*/
        .a {
            color: red; /* strip */
            /*{{{ raw.css }}}*/
            border: 1px/*sep*/solid red;
            background: /*{{bg}}*/;
            margin: 1px /*{{m}}*/;
        }
    ";

    let inline = minify_css(input, webui_options(true));
    assert_eq!(
        inline,
        "/*! keep legal *//* @license MIT *//*{{tokens}}*/.a{color:red;/*{{{ raw.css }}}*/background:/*{{bg}}*/;border:1px solid red;margin:1px /*{{m}}*/}"
    );
    assert_eq!(minify_css(&inline, webui_options(true)), inline);

    let none = minify_css(input, webui_options(false));
    assert_eq!(
        none,
        "/*{{tokens}}*/.a{color:red;/*{{{ raw.css }}}*/background:/*{{bg}}*/;border:1px solid red;margin:1px /*{{m}}*/}"
    );

    // Default standalone options treat `/*{{...}}*/` as an ordinary CSS comment
    // and preserve legal comments without enabling `//` line comments.
    assert_eq!(
        minify_css(
            "/*! keep */ /*{{ordinary}}*/ .a { color: red; }",
            CssMinifyOptions::default()
        ),
        "/*! keep */.a{color:red}"
    );

    // Signal comment right before closing brace must NOT lose the preceding semicolon.
    assert_minifies_and_idempotent(
        ".a { color: red; /*{{extra}}*/ }",
        ".a{color:red;/*{{extra}}*/}",
    );
    // Signal comment followed by semicolon and declaration keeps the semicolon.
    assert_minifies_and_idempotent(
        ".a { /*{{extra}}*/; color: red; }",
        ".a{/*{{extra}}*/;color:red}",
    );
    // Comment between tokens in custom property uses `/**/` so no whitespace token is injected.
    assert_minifies_and_idempotent(".a { --x: foo/*c*/bar; }", ".a{--x:foo/**/bar}");
    // Comment between selector parts without whitespace must NOT become a descendant combinator.
    assert_minifies_and_idempotent(".a/**/.b { color: red; }", ".a.b{color:red}");
    // Preserved legal line comment keeps a trailing newline so following CSS is not commented out.
    let legal_line = minify_css("//! Copyright\n.a { color: red; }", webui_options(true));
    assert_eq!(legal_line, "//! Copyright\n.a{color:red}");
}

#[test]
fn applies_safe_micro_reductions_and_protects_hazards() {
    assert_minifies_and_idempotent(
        ".a { margin: 0px 0.5rem 1.0em 0.00px; color: #AABBCC; background: #11223344; border-color: #aabbccff; fill: #123456ff; }",
        ".a{background:#1234;border-color:#abc;color:#abc;fill:#123456;margin:0 .5rem 1em 0}",
    );
    // Never strip non-length zero units or `flex: 0px` or `anchor(..., 0px)`.
    assert_minifies_and_idempotent(
        ".a { flex: 0px; transition: all 0s; transform: rotate(0deg); width: 0%; grid-template-columns: 0fr; left: anchor(left, 0px); }",
        ".a{flex:0px;grid-template-columns:0fr;left:anchor(left,0px);transform:rotate(0deg);transition:0s;width:0%}",
    );
    // Never merge `0` and `.5rem` into `0.5rem`.
    assert_minifies_and_idempotent(".a { padding: 0 0.5rem; }", ".a{padding:0 .5rem}");
    // Never shorten ID selectors `#aabbcc`!
    assert_minifies_and_idempotent("#aabbcc { color: #aabbcc; }", "#aabbcc{color:#abc}");
    // Never create `/*` when `/` is followed by `*`!
    assert_minifies_and_idempotent(".a { content: a / * ; }", ".a{content:a/ *}");
    // Important flag spacing & redundant semicolons.
    assert_minifies_and_idempotent(
        ".a { ; color: red ! important ;; display: block ; }",
        ".a{color:red!important;display:block}",
    );
    // Structural-only Pass 1 mode (micro-reductions and Pass 2 disabled).
    let structural = CssMinifyOptions {
        shorten_numbers: false,
        shorten_hex_colors: false,
        strip_zero_length_units: false,
        unquote_attr_selectors: false,
        shorten_colors: false,
        optimize_values: false,
        optimize_selectors: false,
        optimize_structure: false,
        sort_declarations: false,
        ..CssMinifyOptions::default()
    };
    assert_eq!(
        minify_css(
            ".a[size=\"small\"] { margin: 0px 0.5rem; color: #aabbcc; }",
            structural
        ),
        ".a[size=\"small\"]{margin:0px 0.5rem;color:#aabbcc}"
    );
}

#[test]
fn stage_a_shortens_colors_color_mix_times_gradients_and_shorthands() {
    // rgb/rgba/hsl/hsla (comma and Color 4 space/`/`), including exact 50% -> 0x80 rounding!
    assert_minifies_and_idempotent(
        ".a { color: rgb(255, 0, 0); background-color: rgba(249, 115, 22, 0.13); border-color: hsl(210 100% 50% / 50%); outline-color: rebeccapurple; }",
        ".a{background-color:#f9731621;border-color:#0080ff80;color:red;outline-color:#639}",
    );
    // Named <-> hex strictly shorter only; never touch non-color properties like font-family/animation-name.
    assert_minifies_and_idempotent(
        ".a { color: white; background-color: #808080; fill: #ff0000; font-family: white, black; animation-name: transparent; }",
        ".a{animation-name:transparent;background-color:gray;color:#fff;fill:red;font-family:white,black}",
    );
    // Static color-mix(in srgb) folds; oklch / relative color / light-dark / currentColor stay intact.
    assert_minifies_and_idempotent(
        ".a { background: color-mix(in srgb, white 15%, transparent); color: oklch(0.7 0.15 200); border-color: rgb(from red r g b / 0.5); fill: light-dark(white, black); stroke: currentColor; }",
        ".a{background:#ffffff26;border-color:rgb(from red r g b/.5);color:oklch(.7 .15 200);fill:light-dark(#fff,#000);stroke:currentColor}",
    );
    // background: transparent / none -> 0 0
    assert_minifies_and_idempotent(".a { background: transparent; }", ".a{background:0 0}");
    assert_minifies_and_idempotent(".a { background: none; }", ".a{background:0 0}");
    // Time units, linear-gradient, box collapse, font-weight, flex, transition (not animation!).
    assert_minifies_and_idempotent(
        ".a { transition: transform 300ms ease, opacity 150ms linear 0ms; animation: ease 100ms; font-weight: bold; flex: 1 1 auto; margin: 8px 16px 8px 16px; border-radius: 4px 4px 4px 4px / 4px 4px 4px 4px; }",
        ".a{animation:ease .1s;border-radius:4px;flex:auto;font-weight:700;margin:8px 16px;transition:transform .3s,opacity .15s linear}",
    );
    assert_minifies_and_idempotent(
        ".a { background-image: linear-gradient(to top, rgba(0, 0, 0, 0.72) 0%, rgba(0, 0, 0, 0.32) 50%, transparent 100%); }",
        ".a{background-image:linear-gradient(0deg,#000000b8,#00000052 50%,#0000)}",
    );
    assert_minifies_and_idempotent(
        ".a { background-image: linear-gradient(to bottom, #ff0000 0%, #0000ff 100%); }",
        ".a{background-image:linear-gradient(red,#00f)}",
    );
    // Safe single-item :is(...) unwrap; never unwrap :where(...) or multi-item :is(...).
    assert_minifies_and_idempotent(
        ":host(:is([appearance^=\"card-\"])) { display: block; } :where(.a) { color: red; }",
        ":host([appearance^=card-]){display:block}:where(.a){color:red}",
    );
    // Preserves complex relative :has(> * > ...) selectors untouched (unlike lightningcss!).
    assert_minifies_and_idempotent(
        ":host(:has(> * > [slot=\"start\"])) { --_col-start-width: var(--_col-icon-width); }",
        ":host(:has(>*>[slot=start])){--_col-start-width:var(--_col-icon-width)}",
    );
}

#[test]
fn stage_b_and_c_merge_safely_and_preserve_modern_css_invariants() {
    // Empty style rules and empty @media are dropped; empty @layer MUST stay for cascade order!
    assert_minifies_and_idempotent(
        ".empty {} @media (min-width: 600px) { .also-empty {} } @layer first {} @layer a, b; .live { color: red; }",
        "@layer first{}@layer a,b;.live{color:red}",
    );
    // Anonymous @layer blocks must NOT be merged; named adjacent @layer blocks MAY merge.
    assert_minifies_and_idempotent(
        "@layer { .a { color: red; } } @layer { .b { color: blue; } } @layer ui { .c { color: red; } } @layer ui { .d { color: blue; } }",
        "@layer{.a{color:red}}@layer{.b{color:blue}}@layer ui{.c{color:red}.d{color:blue}}",
    );
    // Progressive enhancement fallbacks MUST NOT be deduplicated or reordered!
    assert_minifies_and_idempotent(
        ".a { height: 100vh; height: 100dvh; color: #fff; color: oklch(0.9 0.1 200); padding: 8px; padding-left: 16px; }",
        ".a{color:#fff;color:oklch(.9 .1 200);height:100vh;height:100dvh;padding:8px;padding-left:16px}",
    );
    // Longhand -> shorthand merging (container, place-items, overflow, gap, grid-area, margin).
    assert_minifies_and_idempotent(
        ".a { container-name: card; container-type: size; align-items: start; justify-items: start; overflow-x: auto; overflow-y: hidden; row-gap: 8px; column-gap: 8px; grid-row: 1; grid-column: 2; }",
        ".a{container:card/size;gap:8px;grid-area:1/2;overflow:auto hidden;place-items:start}",
    );
    // Same-selector and same-body merging across property-disjoint rules, while NEVER merging vendor pseudos!
    assert_minifies_and_idempotent(
        ".r1 { color: red; } .mid { padding: 4px; } .r1 { margin: 2px; } .x { display: none; } .y { gap: 4px; } .z { display: none; } .v::-webkit-scrollbar { display: none; }",
        ".r1{color:red;margin:2px}.mid{padding:4px}.x,.z{display:none}.y{gap:4px}.v::-webkit-scrollbar{display:none}",
    );
    // Same-body merge blocked when intervening rule overlaps body property.
    assert_minifies_and_idempotent(
        ".a { color: red; } .b { color: blue; } .c { color: red; }",
        ".a{color:red}.b{color:blue}.c{color:red}",
    );
    // Adjacent identical @media blocks merge.
    assert_minifies_and_idempotent(
        "@media (min-width: 600px) { .a { color: red; } } @media (min-width: 600px) { .b { color: red; } }",
        "@media(min-width:600px){.a,.b{color:red}}",
    );
    // Modern properties preserved intact (`corner-shape`, `text-box-trim`, `@starting-style`, `@position-try`, `:state()`).
    assert_minifies_and_idempotent(
        "@starting-style { :host(:state(open)) { corner-shape: squircle; text-box-trim: trim-both; } } @position-try --flip { bottom: anchor(top); }",
        "@starting-style{:host(:state(open)){corner-shape:squircle;text-box-trim:trim-both}}@position-try --flip{bottom:anchor(top)}",
    );
    // Signal comments on the same property are never deduplicated as overrides.
    assert_minifies_and_idempotent(
        ".a { color: /*{{a}}*/; color: /*{{b}}*/; }",
        ".a{color:/*{{a}}*/;color:/*{{b}}*/}",
    );
}

#[test]
fn review_regressions_all_border_image_flex_utf8_has_and_viewport_units() {
    // 1. `all` overlaps every standard property in declaration sorting and rule merging,
    //    while leaving custom properties independent.
    assert_minifies_and_idempotent(
        ".a { color: red; all: initial; }",
        ".a{color:red;all:initial}",
    );
    assert_minifies_and_idempotent(
        ".a { color: red; } .b { all: initial; } .a { z-index: 1; }",
        ".a{color:red}.b{all:initial}.a{z-index:1}",
    );
    assert_minifies_and_idempotent(
        ".a { --x: 1; } .b { all: initial; } .a { --y: 2; }",
        ".a{--x:1;--y:2}.b{all:initial}",
    );

    // 2. Never merge `border-width`/`border-style`/`border-color` into `border`, because
    //    the `border` shorthand implicitly resets `border-image` to `none` — including across
    //    separate rules or stylesheets matching the same element.
    assert_minifies_and_idempotent(
        ".a { border-image: url(x.png) 30; border-width: 1px; border-style: solid; border-color: red; }",
        ".a{border-image:url(x.png) 30;border-width:1px;border-style:solid;border-color:red}",
    );
    assert_minifies_and_idempotent(
        ".a { border-image: url(x.png) 30; } .b { border-width: 1px; border-style: solid; border-color: red; }",
        ".a{border-image:url(x.png) 30}.b{border-width:1px;border-style:solid;border-color:red}",
    );

    // 3. Only `flex: 1 1 0%` collapses to `flex:1`; `0px` and `0` bases remain distinct.
    assert_minifies_and_idempotent(
        ".a { flex: 1 1 0%; } .b { flex: 1 1 0px; } .c { flex: 1 1 0; }",
        ".a{flex:1}.b{flex:1 1 0px}.c{flex:1 1 0}",
    );

    // 4. Non-ASCII pseudo names and gradient tokens never panic on UTF-8 slicing boundaries.
    assert_minifies_and_idempotent(
        ".a, :is(:a💩💩) { color: red; }",
        ".a,:is(:a💩💩){color:red}",
    );
    assert_minifies_and_idempotent(
        ".a { background-image: linear-gradient(💩, red, white); }",
        ".a{background-image:linear-gradient(💩,red,#fff)}",
    );

    // 5. `:is(:has(...))` preserves the forgiving selector boundary (never unwrapped).
    assert_minifies_and_idempotent(
        ".a, :is(:has(.b)) { color: red; }",
        ".a,:is(:has(.b)){color:red}",
    );

    // 6. Full viewport min/max unit family preserves preceding `100vh` fallbacks.
    for unit in ["svmin", "svmax", "lvmin", "lvmax", "dvmin", "dvmax"] {
        let input = format!(".a {{ height: 100vh; height: 100{unit}; }}");
        let expected = format!(".a{{height:100vh;height:100{unit}}}");
        assert_minifies_and_idempotent(&input, &expected);
    }
}

#[test]
fn review_regressions_stale_meta_logical_sizes_fallbacks_and_popover_open() {
    // 1. After pulling `.a{background:red}` back into `.a{margin:1px}`, refreshed
    //    metadata must prevent pushing the combined `.a` past `.b{background:blue;width:10px}`.
    assert_minifies_and_idempotent(
        ".a{margin:1px}.a{background:red}.b{background:blue;width:10px}.a{width:20px}",
        ".a{background:red;margin:1px}.b{background:blue;width:10px}.a{width:20px}",
    );

    // 2. Physical and logical size properties overlap (both horizontal and vertical writing modes).
    assert_minifies_and_idempotent(
        ".a { width: 100px; inline-size: 200px; }",
        ".a{width:100px;inline-size:200px}",
    );
    assert_minifies_and_idempotent(
        ".a { height: 100px; block-size: 200px; }",
        ".a{height:100px;block-size:200px}",
    );
    assert_minifies_and_idempotent(
        ".a { min-width: 10px; min-inline-size: 20px; max-width: 100px; max-inline-size: 200px; }",
        ".a{max-width:100px;max-inline-size:200px;min-width:10px;min-inline-size:20px}",
    );

    // 3. Same-property override preserves earlier declaration unless the later value
    //    is positively known-valid (preserving `position:sticky` fallbacks and CSS error recovery).
    assert_minifies_and_idempotent(
        ".a { position: relative; position: sticky; }",
        ".a{position:relative;position:sticky}",
    );
    assert_minifies_and_idempotent(
        ".a { display: block; display: banana; }",
        ".a{display:block;display:banana}",
    );
    assert_minifies_and_idempotent(
        ".a { overflow: hidden; overflow: clip; }",
        ".a{overflow:hidden;overflow:clip}",
    );
    assert_minifies_and_idempotent(
        ".tile { display: inline-block; display: flex; } .grid { display: flex; display: grid; } .pad { padding: 16px; padding: 1rem; }",
        ".tile{display:inline-block;display:flex}.grid{display:flex;display:grid}.pad{padding:16px;padding:1rem}",
    );
    // Malformed decimal syntax (trailing `.` with no fraction digits) must never drop valid fallbacks
    // or be rewritten into valid hex colors.
    assert_minifies_and_idempotent(
        ".a { height: 100px; height: 1.px; } .b { width: 50px; width: .px; }",
        ".a{height:100px;height:1.px}.b{width:50px;width:.px}",
    );
    assert_minifies_and_idempotent(
        ".a { color: red; color: rgb(255., 0, 0); }",
        ".a{color:red;color:rgb(255.,0,0)}",
    );
    // Valid CSS 2.1 decimals still override earlier values cleanly.
    assert_minifies_and_idempotent(
        ".a { height: 100px; height: 1.5px; width: 10px; width: .5em; }",
        ".a{height:1.5px;width:.5em}",
    );
    // Exact duplicates still deduplicate even for flex/grid/rem.
    assert_minifies_and_idempotent(
        ".tile { display: flex; display: flex; }",
        ".tile{display:flex}",
    );
    // Known-universal overrides and exact duplicates still collapse.
    assert_minifies_and_idempotent(
        ".a { display: block; display: none; position: relative; position: absolute; }",
        ".a{display:none;position:absolute}",
    );
    assert_minifies_and_idempotent(
        ".a { display: banana; display: banana; }",
        ".a{display:banana}",
    );

    // 4. Non-baseline pseudos like `:popover-open` are never merged into a comma selector list.
    assert_minifies_and_idempotent(
        ".a { color: red; } .b:popover-open { color: red; }",
        ".a{color:red}.b:popover-open{color:red}",
    );
    assert_minifies_and_idempotent(
        ".a { color: red; } .b:state(active) { color: red; }",
        ".a{color:red}.b:state(active){color:red}",
    );
}

#[test]
fn shorthand_overlap_preserves_order_in_sort_and_rule_movement() {
    // 1. `view-timeline` family: in-rule sort, blocked pull-back, push-forward preserving order,
    //    and blocked same-body merge across an intervening shorthand.
    assert_minifies_and_idempotent(
        ".a { view-timeline-name: --foo; view-timeline: --bar block; }",
        ".a{view-timeline-name:--foo;view-timeline:--bar block}",
    );
    assert_minifies_and_idempotent(
        ".a { color: red; } .b { color: blue; view-timeline: --bar block; } .a { view-timeline-name: --foo; }",
        ".a{color:red}.b{color:blue;view-timeline:--bar block}.a{view-timeline-name:--foo}",
    );
    assert_minifies_and_idempotent(
        ".a { color: red; } .b { view-timeline: --bar block; } .a { view-timeline-name: --foo; }",
        ".b{view-timeline:--bar block}.a{color:red;view-timeline-name:--foo}",
    );
    assert_minifies_and_idempotent(
        ".a { view-timeline-name: --foo; } .b { view-timeline: --bar block; } .c { view-timeline-name: --foo; }",
        ".a{view-timeline-name:--foo}.b{view-timeline:--bar block}.c{view-timeline-name:--foo}",
    );

    // 2. `scroll-timeline` family: in-rule sort and cross-rule movement.
    assert_minifies_and_idempotent(
        ".a { scroll-timeline-name: --foo; scroll-timeline: --bar inline; }",
        ".a{scroll-timeline-name:--foo;scroll-timeline:--bar inline}",
    );
    assert_minifies_and_idempotent(
        ".a { color: red; } .b { color: blue; scroll-timeline: --bar inline; } .a { scroll-timeline-name: --foo; }",
        ".a{color:red}.b{color:blue;scroll-timeline:--bar inline}.a{scroll-timeline-name:--foo}",
    );

    // 3. `marker` family: in-rule sort and cross-rule movement.
    assert_minifies_and_idempotent(
        ".a { marker-end: url(#a); marker: url(#b); }",
        ".a{marker-end:url(#a);marker:url(#b)}",
    );
    assert_minifies_and_idempotent(
        ".a { color: red; } .b { color: blue; marker: url(#b); } .a { marker-end: url(#a); }",
        ".a{color:red}.b{color:blue;marker:url(#b)}.a{marker-end:url(#a)}",
    );

    // 4. Other shorthand / legacy-alias families (`grid-gap`/`gap`, `word-wrap`/`overflow-wrap`,
    //    `caret`/`caret-color`, `text-align`/`text-align-last`, `page-break-inside`/`break-inside`).
    assert_minifies_and_idempotent(
        ".a { grid-gap: 8px; gap: 16px; }",
        ".a{grid-gap:8px;gap:16px}",
    );
    assert_minifies_and_idempotent(
        ".a { word-wrap: break-word; overflow-wrap: normal; }",
        ".a{word-wrap:break-word;overflow-wrap:normal}",
    );
    assert_minifies_and_idempotent(
        ".a { caret-color: red; caret: auto; }",
        ".a{caret-color:red;caret:auto}",
    );
    assert_minifies_and_idempotent(
        ".a { text-align-last: right; text-align: left; }",
        ".a{text-align-last:right;text-align:left}",
    );
    assert_minifies_and_idempotent(
        ".a { page-break-inside: avoid; break-inside: auto; }",
        ".a{page-break-inside:avoid;break-inside:auto}",
    );

    // 5. Generic defense-in-depth for unmodeled/future shorthand/longhand pairs
    //    across both declaration sorting and bloom-gated rule movement.
    assert_minifies_and_idempotent(
        ".a { future-prop-sub: 1; future-prop: 2; }",
        ".a{future-prop-sub:1;future-prop:2}",
    );
    assert_minifies_and_idempotent(
        ".a { color: red; } .b { color: blue; future-prop: 2; } .a { future-prop-sub: 1; }",
        ".a{color:red}.b{color:blue;future-prop:2}.a{future-prop-sub:1}",
    );

    // 6. Custom properties with shared prefixes remain independent (no shorthands).
    assert_minifies_and_idempotent(
        ".a { color: red; } .b { --foo: 2; } .a { --foo-bar: 1; }",
        ".a{--foo-bar:1;color:red}.b{--foo:2}",
    );
}

#[test]
fn zero_length_stripping_respects_property_and_function_grammars() {
    // Non-length and unknown properties must preserve `0px` so invalid tokens never
    // become valid unitless numbers and override earlier valid fallbacks.
    assert_minifies_and_idempotent(
        ".a { opacity: 1; opacity: 0px; }",
        ".a{opacity:1;opacity:0px}",
    );
    assert_minifies_and_idempotent(
        ".a { z-index: 1; z-index: 0px; order: 2; order: 0px; line-height: 1.5; line-height: 0px; }",
        ".a{line-height:1.5;line-height:0px;order:2;order:0px;z-index:1;z-index:0px}",
    );
    assert_minifies_and_idempotent(
        ".a { unknown-prop: 0px; columns: 0px; flex: 1 1 0px; border-image-slice: 0px; }",
        ".a{border-image-slice:0px;columns:0px;flex:1 1 0px;unknown-prop:0px}",
    );
    // Function-only length properties must not strip bare top-level `0px` or `0px` inside non-length fns.
    assert_minifies_and_idempotent(
        ".a { transform: translateX(10px); transform: 0px; } .b { transform: scale(0px); } .c { border: 1px solid rgb(0px, 0, 0); }",
        ".a{transform:translateX(10px);transform:0px}.b{transform:scale(0px)}.c{border:1px solid rgb(0px,0,0)}",
    );
    // Gradient directions accept `<angle>` or `to <side>` (not `<length>`): never strip `0px`
    // into unitless `0` (a valid zero angle) and break CSS error-recovery fallbacks.
    assert_minifies_and_idempotent(
        ".a { background-image: url(fallback.png); background-image: linear-gradient(0px, red, blue); }",
        ".a{background-image:url(fallback.png);background-image:linear-gradient(0px,red,blue)}",
    );
    assert_minifies_and_idempotent(
        ".a { background: url(fallback.png); background: repeating-linear-gradient(0px, red, blue); }",
        ".a{background:url(fallback.png);background:repeating-linear-gradient(0px,red,blue)}",
    );
    // `offset` shorthand can accept `<angle>` (`offset-rotate`) and `clip` only accepts `rect(...)`.
    assert_minifies_and_idempotent(
        ".a { offset: path('M0 0') 10px 0px; clip: 0px; } .b { clip: rect(0px, 10px, 20px, 0px); }",
        ".a{clip:0px;offset:path(\"M0 0\") 10px 0px}.b{clip:rect(0,10px,20px,0)}",
    );
    // Length-accepting properties and length-accepting CSS functions still shorten `0<unit>` to `0`.
    assert_minifies_and_idempotent(
        ".a { margin: 0px; padding-inline: 0rem; flex-basis: 0px; transform: translate3d(0px, 0px, 0px); filter: blur(0px); grid-template-columns: minmax(0px, 1fr); }",
        ".a{filter:blur(0);flex-basis:0;grid-template-columns:minmax(0,1fr);margin:0;padding-inline:0;transform:translate3d(0,0,0)}",
    );
}

#[test]
fn oversized_declaration_runs_preserve_order_with_bounded_work() {
    // 1. Above `MAX_PAIRWISE_DECLS` (512): skips pairwise dedup and topological sort,
    //    preserving exact source order (even independent `z-index` before `a-prop`)
    //    without quadratic scans or edge blowup.
    let mut big_rule = String::from(".big{z-index:1");
    for i in 0..1_200usize {
        big_rule.push_str(&format!(";color:unknown-{i:04}"));
    }
    big_rule.push_str(";a-prop:1}");
    assert_minifies_and_idempotent(&big_rule, &big_rule);

    // 2. Within `65..=512` declarations but > `MAX_SORT_EDGES` (8,192): 200 overlapping
    //    declarations generate 19,900 edges -> aborts sort cleanly and preserves source order
    //    (`z-index:1` stays before `a-prop:1`).
    let mut dense_rule = String::from(".dense{z-index:1");
    for i in 0..200usize {
        dense_rule.push_str(&format!(";color:unknown-{i:03}"));
    }
    dense_rule.push_str(";a-prop:1}");
    assert_minifies_and_idempotent(&dense_rule, &dense_rule);
}

#[test]
fn minify_css_into_reuses_buffer_and_never_panics_on_malformed_input() {
    let mut buf = String::with_capacity(64);
    minify_css_into(".a { color: red; }", CssMinifyOptions::default(), &mut buf);
    assert_eq!(buf, ".a{color:red}");
    buf.clear();
    minify_css_into(".b { margin: 0px; }", CssMinifyOptions::default(), &mut buf);
    assert_eq!(buf, ".b{margin:0}");

    for malformed in [
        "",
        "   \n\t  ",
        "/* unterminated comment",
        ".a { content: \"unterminated string",
        ".a { background: url(unterminated",
        ".a { color: red",
        "}}}",
        "(((",
        "[[[",
        "\\",
        "@",
        "#",
        ".a { --x: ",
        ".a { color: var(--x, ",
    ] {
        let _ = minify(malformed);
    }
}

#[test]
fn converges_for_custom_property_values_starting_with_colon() {
    // Exact fuzz_css_minify crash input: repeated `{ --lor: :...` nested inside unclosed braces.
    let crash_bytes: &[u8] = &[
        58, 104, 111, 115, 116, 116, 43, 111, 91, 112, 119, 1, 0, 0, 14, 32, 46, 97, 92, 56, 106,
        0, 0, 16, 0, 32, 123, 32, 45, 45, 108, 111, 114, 58, 32, 58, 104, 111, 119, 112, 41, 0, 0,
        16, 0, 32, 123, 32, 45, 45, 108, 111, 114, 58, 32, 58, 104, 0, 0, 58, 32, 118, 111, 116,
        13, 40, 91, 111, 112, 101, 110, 77, 41, 96, 123, 32, 99, 111, 58, 32, 118, 97, 114, 40, 45,
        45, 98, 0, 96, 110, 100, 116, 43, 111, 91,
    ];
    let crash_input = std::str::from_utf8(crash_bytes).expect("valid utf8 fuzz crash");
    let once = minify(crash_input);
    let twice = minify(&once);
    let thrice = minify(&twice);
    assert_eq!(once, twice, "minifier must be idempotent on pass 2");
    assert_eq!(twice, thrice, "minifier must converge by pass 3");

    // Comment-separated colon in a custom property value must also converge immediately.
    let comment_colon = "a{--x:/*c*/:y{--z:/*c*/:w{co: var(--b";
    let once_c = minify(comment_colon);
    let twice_c = minify(&once_c);
    assert_eq!(once_c, twice_c);

    // Valid custom property and standard declaration values starting with `:` remain intact,
    // while nested `::before` pseudo-element selectors still optimize cleanly.
    assert_minifies_and_idempotent(
        ".a { --x: :hover; color: #aabbcc; }",
        ".a{--x::hover;color:#abc}",
    );
    assert_minifies_and_idempotent(
        ".a { div::before { color: #aabbcc; } }",
        ".a{div:before{color:#abc}}",
    );
}
