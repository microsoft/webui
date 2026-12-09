// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! High-level server helper for custom Rust servers using `webui-delivery`.
//!
//! This module provides [`serve_request`] which encapsulates:
//! - Route parameter extraction from the URL
//! - HTML SSR rendering via [`WebUIHandler`]
//! - JSON partial responses for client-side navigation
//! - Template inventory management
//! - Zero-allocation HTTP `Accept` negotiation for buffered JSON vs streaming
//!   NDJSON partials
//!
//! # Example
//!
//! ```rust,ignore
//! use webui::{
//!     server::{serve_request, ServeRequest, ServeResponse},
//!     RenderOptions,
//! };
//!
//! let options = RenderOptions::new("index.html", "/email/thread-5")
//!     .with_nonce("request-csp-nonce");
//! let request = ServeRequest::from_accept(options, accept_header, inventory_header);
//!
//! let response = serve_request(&protocol, &handler, state, &request)?;
//! let content_type = response.content_type();
//! match response {
//!     ServeResponse::Html(html) => { /* serve HTML with content_type */ }
//!     ServeResponse::Json(json) => { /* serve JSON with content_type */ }
//! }
//! ```

use crate::{Protocol, WebUIHandler};
use webui_handler::route_handler;
use webui_handler::RenderOptions;

webui_handler::define_string_response_writer!(MemWriter, buf);

/// Default `Content-Type` header value for full HTML SSR documents.
pub const HTML_CONTENT_TYPE: &str = "text/html; charset=utf-8";

/// `Content-Type` header value for single-record buffered partial responses.
///
/// Always prefer this over [`PARTIAL_NDJSON_CONTENT_TYPE`] for buffered
/// single-record partials, even when the browser sent
/// `Accept: application/x-ndjson, application/json`: `webui-delivery`'s
/// `ndjson()` transport accepts `application/json` transparently, and standard
/// HTTP compression middleware compresses `application/json` by default.
pub const PARTIAL_JSON_CONTENT_TYPE: &str = "application/json";

/// `Content-Type` header value reserved for multi-record streaming NDJSON
/// partial responses.
pub const PARTIAL_NDJSON_CONTENT_TYPE: &str = "application/x-ndjson";

/// Negotiated response kind from an HTTP `Accept` header for full-document
/// SPA fallback and partial-navigation routing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcceptKind {
    /// Neither an explicit HTML document nor a partial response was negotiated.
    None,
    /// Full HTML document (`text/html` or `application/xhtml+xml`).
    Html,
    /// Single-record buffered JSON partial (`application/json`).
    Json,
    /// Multi-record streaming NDJSON partial (`application/x-ndjson`).
    Ndjson,
}

#[derive(Clone, Copy, Default)]
struct MediaMatch {
    seen: bool,
    q: f32,
}

impl MediaMatch {
    fn record(&mut self, q: f32) {
        if !self.seen || q > self.q {
            self.q = q;
        }
        self.seen = true;
    }
}

#[derive(Clone, Copy, Default)]
struct AcceptWeights {
    text_html: MediaMatch,
    xhtml: MediaMatch,
    text_star: MediaMatch,
    any_star: MediaMatch,
    json: MediaMatch,
    x_ndjson: MediaMatch,
}

impl AcceptWeights {
    fn record(&mut self, media: &str, q: f32) {
        if media.eq_ignore_ascii_case("text/html") {
            self.text_html.record(q);
        } else if media.eq_ignore_ascii_case("application/xhtml+xml") {
            self.xhtml.record(q);
        } else if media.eq_ignore_ascii_case("text/*") {
            self.text_star.record(q);
        } else if media == "*/*" {
            self.any_star.record(q);
        } else if media.eq_ignore_ascii_case("application/json") {
            self.json.record(q);
        } else if media.eq_ignore_ascii_case("application/x-ndjson") {
            self.x_ndjson.record(q);
        }
    }

    fn explicit_html_q(&self) -> f32 {
        self.text_html.q.max(self.xhtml.q)
    }

    fn effective_html_q(&self) -> f32 {
        let text_html_q = if self.text_html.seen {
            self.text_html.q
        } else if self.text_star.seen {
            self.text_star.q
        } else if self.any_star.seen {
            self.any_star.q
        } else {
            0.0
        };
        text_html_q.max(self.xhtml.q)
    }
}

fn split_unquoted_once(input: &str, delim: u8) -> (&str, Option<&str>) {
    let bytes = input.as_bytes();
    let Some(first) = memchr::memchr2(delim, b'"', bytes) else {
        return (input, None);
    };
    if bytes[first] == delim {
        return (&input[..first], Some(&input[first + 1..]));
    }
    split_unquoted_quoted(input, delim, first)
}

#[cold]
#[inline(never)]
fn split_unquoted_quoted(input: &str, delim: u8, quote_start: usize) -> (&str, Option<&str>) {
    let mut in_quotes = true;
    let mut escaped = false;
    for (offset, &byte) in input.as_bytes()[quote_start + 1..].iter().enumerate() {
        if in_quotes {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_quotes = false;
            }
        } else if byte == b'"' {
            in_quotes = true;
        } else if byte == delim {
            let index = quote_start + 1 + offset;
            return (&input[..index], Some(&input[index + 1..]));
        }
    }
    (input, None)
}

fn parse_accept_q(mut params: &str) -> f32 {
    loop {
        let (raw_param, rest) = split_unquoted_once(params, b';');
        if let Some((key, value)) = raw_param.trim().split_once('=') {
            if key.trim().eq_ignore_ascii_case("q") {
                // HTTP qvalues are finite and within 0..=1. Anything outside
                // that range is malformed and falls back to the default of 1.0
                // so an invalid header cannot force a 404 or skew tie-breaking.
                return value
                    .trim()
                    .parse::<f32>()
                    .ok()
                    .filter(|q| (0.0..=1.0).contains(q))
                    .unwrap_or(1.0);
            }
        }
        let Some(next) = rest else {
            return 1.0;
        };
        params = next;
    }
}

fn parse_accept_weights(mut accept: &str) -> AcceptWeights {
    let mut weights = AcceptWeights::default();
    loop {
        let (raw_media, rest) = split_unquoted_once(accept, b',');
        let (media, params) = split_unquoted_once(raw_media, b';');
        let q = params.map_or(1.0, parse_accept_q);
        weights.record(media.trim(), q);
        let Some(next) = rest else {
            return weights;
        };
        accept = next;
    }
}

/// Negotiate the response kind from an HTTP `Accept` header.
///
/// Honors RFC 9110 quoted media parameters, `q=0` exclusions, and `text/*` /
/// `*/*` wildcard specificity when comparing HTML against explicit partial
/// media types (`application/json` and canonical `application/x-ndjson`).
/// Wildcards never trigger HTML SPA fallback or partial opt-in on their own;
/// [`AcceptKind::Html`] is returned only when `text/html` or
/// `application/xhtml+xml` is explicitly accepted (`q > 0`).
#[must_use]
pub fn negotiate_accept(accept: Option<&str>, streaming: bool) -> AcceptKind {
    let Some(accept) = accept else {
        return AcceptKind::None;
    };
    let weights = parse_accept_weights(accept);
    let effective_html_q = weights.effective_html_q();
    if streaming
        && weights.x_ndjson.q > 0.0
        && weights.x_ndjson.q >= effective_html_q
        && weights.x_ndjson.q >= weights.json.q
    {
        return AcceptKind::Ndjson;
    }
    if weights.json.q > 0.0 && weights.json.q >= effective_html_q {
        return AcceptKind::Json;
    }
    if weights.explicit_html_q() > 0.0 {
        return AcceptKind::Html;
    }
    AcceptKind::None
}

/// Negotiate the partial-navigation `Content-Type` from an HTTP `Accept` header.
///
/// When `streaming` is `false` (the default for single-record buffered partials
/// such as [`Protocol::render_partial`] and [`serve_request`]), this returns
/// `Some("application/json")` only when the client explicitly accepts
/// `application/json` (`q > 0`) with weight at least as high as HTML — including
/// `webui-delivery`'s `ndjson()` header `application/x-ndjson, application/json`.
/// When `application/json` is omitted or forbidden (for example
/// `Accept: application/x-ndjson, application/json;q=0`), this returns `None`
/// instead of violating the client's `Accept` header.
///
/// When `streaming` is `true` (for multi-record newline-delimited responses),
/// this returns `Some("application/x-ndjson")` when the client accepts
/// `application/x-ndjson` with weight at least as high as both HTML and JSON,
/// and falls back to `Some("application/json")` when JSON is acceptable with
/// weight at least as high as HTML.
#[must_use]
pub fn partial_content_type(accept: Option<&str>, streaming: bool) -> Option<&'static str> {
    match negotiate_accept(accept, streaming) {
        AcceptKind::Json => Some(PARTIAL_JSON_CONTENT_TYPE),
        AcceptKind::Ndjson => Some(PARTIAL_NDJSON_CONTENT_TYPE),
        AcceptKind::Html | AcceptKind::None => None,
    }
}

/// Return `true` when an HTTP `Accept` header accepts a buffered JSON
/// partial-navigation response (`application/json` with `q > 0`) over HTML.
#[must_use]
#[inline]
pub fn accepts_partial(accept: Option<&str>) -> bool {
    partial_content_type(accept, false).is_some()
}

/// A server request to be handled by [`serve_request`].
pub struct ServeRequest<'a> {
    render_options: RenderOptions<'a>,
    accept_json: bool,
    inventory_hex: &'a str,
}

impl<'a> ServeRequest<'a> {
    /// Create a server request from the complete per-render configuration.
    ///
    /// Set `accept_json` when the request accepts a partial-navigation response.
    /// `inventory_hex` is the client's `X-WebUI-Inventory` value, or an empty
    /// string when the header is absent.
    #[must_use]
    #[inline]
    pub fn new(
        render_options: RenderOptions<'a>,
        accept_json: bool,
        inventory_hex: &'a str,
    ) -> Self {
        Self {
            render_options,
            accept_json,
            inventory_hex,
        }
    }

    /// Create a server request by negotiating the incoming HTTP `Accept` header.
    ///
    /// Selects [`ServeResponse::Json`] with [`PARTIAL_JSON_CONTENT_TYPE`]
    /// whenever the client accepts `application/json` (`q > 0`) with weight at
    /// least as high as HTML — including `webui-delivery`'s `ndjson()` header
    /// `application/x-ndjson, application/json`.
    #[must_use]
    #[inline]
    pub fn from_accept(
        render_options: RenderOptions<'a>,
        accept: Option<&str>,
        inventory_hex: &'a str,
    ) -> Self {
        Self::new(render_options, accepts_partial(accept), inventory_hex)
    }
}

/// The response from [`serve_request`].
pub enum ServeResponse {
    /// Full HTML page for initial load or browser refresh.
    Html(String),
    /// JSON partial for client-side navigation via `webui-delivery`.
    Json(String),
}

impl ServeResponse {
    /// HTTP `Content-Type` header value for this response.
    ///
    /// Returns [`HTML_CONTENT_TYPE`] for full-document renders and
    /// [`PARTIAL_JSON_CONTENT_TYPE`] (`"application/json"`) for single-record
    /// buffered partials.
    #[must_use]
    #[inline]
    pub const fn content_type(&self) -> &'static str {
        match self {
            Self::Html(_) => HTML_CONTENT_TYPE,
            Self::Json(_) => PARTIAL_JSON_CONTENT_TYPE,
        }
    }
}

/// Handle a server request with automatic route handling.
///
/// For HTML requests: renders the full page with route-matched SSR.
/// The handler emits a consolidated `window.__webui` script block
/// containing state, chain, inventory, and template metadata.
///
/// For JSON requests: returns a partial response with route-scoped state,
/// needed templates, and inventory for the `webui-delivery` client.
///
/// # Arguments
/// - `protocol` — The compiled WebUI protocol from [`build`](crate::build)
/// - `handler` — The WebUI handler (with plugin configured)
/// - `state` — The state JSON to render. For HTML requests, this should be
///   the full app state. For JSON requests, the caller should provide
///   route-scoped state (only what the target page component needs).
/// - `request` — The incoming request details and complete [`RenderOptions`]
///
/// # Route Parameters
/// Route parameters (`:param` in route paths) are automatically extracted
/// and injected into the state object.
///
/// # Content Security Policy
/// Set the response nonce with [`RenderOptions::with_nonce`]. Full-document
/// rendering forwards the options unchanged so every generated inline script
/// and the `webui-nonce` metadata receive the request nonce.
pub fn serve_request(
    protocol: &Protocol,
    handler: &WebUIHandler,
    state: serde_json::Value,
    request: &ServeRequest<'_>,
) -> Result<ServeResponse, String> {
    let options = &request.render_options;

    // Extract route params and inject into state
    let params = route_handler::collect_nested_route_params(
        protocol,
        options.entry_id,
        options.request_path,
    );
    let mut data = state;
    if let Some(map) = data.as_object_mut() {
        for (key, value) in params {
            map.insert(key, serde_json::Value::String(value));
        }
    }

    if request.accept_json {
        // JSON partial response for client-side navigation.
        let partial = protocol
            .render_partial(
                data,
                options.entry_id,
                options.request_path,
                request.inventory_hex,
            )
            .map_err(|e| format!("render_partial failed: {e}"))?;
        Ok(ServeResponse::Json(partial))
    } else {
        // Full HTML SSR — handler emits the consolidated window.__webui
        // script block (state, chain, inventory, templates) automatically.
        let mut writer = MemWriter::with_capacity(131_072);
        handler
            .render(protocol, &data, options, &mut writer)
            .map_err(|e| format!("render failed: {e}"))?;

        Ok(ServeResponse::Html(writer.buf))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::HashMap;
    use webui_handler::plugin::webui::WebUIHydrationPlugin;
    use webui_protocol::{
        ComponentData, ComponentStyleClosure, CssStrategy, FragmentList, WebUIFragment,
        WebUIProtocol,
    };

    fn structural_fragment(value: &str) -> WebUIFragment {
        let mut signal = String::with_capacity("}}}webui:".len() + value.len());
        signal.push_str("}}}webui:");
        signal.push_str(value);
        WebUIFragment::signal(signal, true)
    }

    fn add_page_style_closures(protocol: &mut WebUIProtocol) {
        let closure = ComponentStyleClosure {
            component_tags: vec!["my-page".to_string()],
            style_chunks: Vec::new(),
        };
        protocol
            .style_closures
            .insert("index.html".to_string(), closure.clone());
        protocol
            .style_closures
            .insert("my-page".to_string(), closure);
    }

    fn response_json(response: ServeResponse) -> serde_json::Value {
        match response {
            ServeResponse::Json(json) => {
                serde_json::from_str(&json).expect("partial response should be valid JSON")
            }
            ServeResponse::Html(_) => panic!("expected JSON partial response"),
        }
    }

    fn full_document_protocol() -> Protocol {
        let fragments = HashMap::from([
            (
                "index.html".to_string(),
                FragmentList {
                    fragments: vec![
                        WebUIFragment::raw("<!doctype html><html><head>"),
                        structural_fragment("head_end"),
                        WebUIFragment::raw("</head><body>"),
                        WebUIFragment::component("my-page"),
                        structural_fragment("body_end"),
                        WebUIFragment::raw("</body></html>"),
                    ],
                    contains_boundary: false,
                },
            ),
            (
                "my-page".to_string(),
                FragmentList {
                    fragments: vec![WebUIFragment::raw("<main>ready</main>")],
                    contains_boundary: false,
                },
            ),
        ]);
        let mut protocol = WebUIProtocol::new(fragments);
        protocol.components.insert(
            "my-page".to_string(),
            ComponentData {
                template_json: r#"{"h":"<main>ready</main>","th":1}"#.to_string(),
                ..Default::default()
            },
        );
        Protocol::new(protocol)
    }

    #[test]
    fn serve_request_html_forwards_complete_render_options() {
        let protocol = full_document_protocol();
        let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));
        let request = ServeRequest::new(
            RenderOptions::new("index.html", "/")
                .with_nonce("request-nonce")
                .with_head_inject("<meta name=\"host-head\">")
                .with_body_inject("<script src=\"host.js\"></script>"),
            false,
            "",
        );

        let response = serve_request(&protocol, &handler, json!({}), &request)
            .expect("full-document response should succeed");
        let html = match response {
            ServeResponse::Html(html) => html,
            ServeResponse::Json(_) => panic!("expected full-document response"),
        };

        let mut direct = MemWriter::with_capacity(131_072);
        handler
            .render(&protocol, &json!({}), &request.render_options, &mut direct)
            .expect("direct render should succeed");

        assert_eq!(html, direct.buf);
        assert!(html.contains(r#"<meta name="webui-nonce" content="request-nonce">"#));
        assert!(html
            .contains(r#"<script type="application/json" id="webui-data" nonce="request-nonce">"#));
        assert!(!html.contains("templateFns"));
        assert!(html.contains(r#"<meta name="host-head">"#));
        assert!(html.contains(r#"<script src="host.js"></script>"#));
    }

    #[test]
    fn serve_request_json_partial_carries_module_component_styles() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("my-page")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "my-page".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<p>page</p>")],
                contains_boundary: false,
            },
        );

        let mut protocol = WebUIProtocol::with_tokens(fragments, Vec::new());
        protocol.set_css_strategy(webui_protocol::CssStrategy::Module);
        let component = protocol
            .components
            .entry("my-page".to_string())
            .or_default();
        component.template_json = r#"{"h":"<p>page</p>"}"#.to_string();
        component.css = ".page{color:red}".to_string();
        add_page_style_closures(&mut protocol);
        let protocol = Protocol::new(protocol);

        let handler = WebUIHandler::new();
        let request = ServeRequest::new(RenderOptions::new("index.html", "/"), true, "");

        let response = serve_request(&protocol, &handler, json!({}), &request)
            .expect("partial response should succeed");

        let json = response_json(response);

        assert_eq!(
            json["componentStyles"]["resources"]["my-page"],
            json!({
                "kind": "module",
                "specifier": "my-page",
                "css": ".page{color:red}"
            })
        );
        // templates must not contain any style tags
        assert!(
            !json["templates"]["my-page"]["h"]
                .as_str()
                .unwrap_or_default()
                .contains("<style"),
            "template metadata should not contain module style tags"
        );
    }

    #[test]
    fn serve_request_link_strategy_returns_component_styles() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("my-page")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "my-page".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<p>page</p>")],
                contains_boundary: false,
            },
        );

        let mut protocol = WebUIProtocol::with_tokens(fragments, Vec::new());
        let comp = protocol
            .components
            .entry("my-page".to_string())
            .or_default();
        comp.template_json = r#"{"h":"<p>page</p>"}"#.to_string();
        comp.css_href = "my-page.css".to_string();
        add_page_style_closures(&mut protocol);
        let protocol = Protocol::new(protocol);

        let handler = WebUIHandler::new();
        let request = ServeRequest::new(RenderOptions::new("index.html", "/"), true, "");

        let response = serve_request(&protocol, &handler, json!({}), &request)
            .expect("partial response should succeed");

        let json = response_json(response);

        assert_eq!(
            json["componentStyles"]["resources"]["my-page"],
            json!({"kind": "link", "href": "my-page.css"})
        );
        assert!(
            json["templates"].as_object().is_some_and(|a| a.len() == 1),
            "Link strategy should still return templates"
        );
    }

    #[test]
    fn serve_request_style_strategy_returns_component_styles() {
        let mut fragments = HashMap::new();
        fragments.insert(
            "index.html".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::component("my-page")],
                contains_boundary: false,
            },
        );
        fragments.insert(
            "my-page".to_string(),
            FragmentList {
                fragments: vec![WebUIFragment::raw("<p>page</p>")],
                contains_boundary: false,
            },
        );

        let mut protocol = WebUIProtocol::with_tokens(fragments, Vec::new());
        protocol.set_css_strategy(CssStrategy::Style);
        let comp = protocol
            .components
            .entry("my-page".to_string())
            .or_default();
        comp.template_json = r#"{"h":"<p/>"}"#.to_string();
        comp.css = ".p{color:red}".to_string();
        add_page_style_closures(&mut protocol);
        let protocol = Protocol::new(protocol);

        let handler = WebUIHandler::new();
        let request = ServeRequest::new(RenderOptions::new("index.html", "/"), true, "");

        let response = serve_request(&protocol, &handler, json!({}), &request)
            .expect("partial response should succeed");

        let json = response_json(response);

        assert_eq!(
            json["componentStyles"]["resources"]["my-page"],
            json!({"kind": "style", "css": ".p{color:red}"})
        );
        assert!(
            json["templates"].as_object().is_some_and(|a| a.len() == 1),
            "Style strategy should still return templates"
        );
    }

    #[test]
    fn partial_content_type_defaults_buffered_partials_to_json() {
        let ndjson_and_json = Some("application/x-ndjson, application/json");
        assert_eq!(
            partial_content_type(ndjson_and_json, false),
            Some(PARTIAL_JSON_CONTENT_TYPE)
        );
        assert_eq!(
            partial_content_type(ndjson_and_json, true),
            Some(PARTIAL_NDJSON_CONTENT_TYPE)
        );

        // JSON-only clients never receive NDJSON, even if the handler supports streaming.
        assert_eq!(
            partial_content_type(Some("application/json"), false),
            Some(PARTIAL_JSON_CONTENT_TYPE)
        );
        assert_eq!(
            partial_content_type(Some("application/json"), true),
            Some(PARTIAL_JSON_CONTENT_TYPE)
        );
        assert_eq!(
            partial_content_type(Some("application/x-ndjson;q=0, application/json"), true),
            Some(PARTIAL_JSON_CONTENT_TYPE)
        );

        // When application/json is forbidden or omitted, non-streaming never emits JSON;
        // streaming selects application/x-ndjson.
        assert_eq!(
            partial_content_type(Some("application/x-ndjson, application/json;q=0"), false),
            None
        );
        assert_eq!(
            partial_content_type(Some("application/x-ndjson, application/json;q=0"), true),
            Some(PARTIAL_NDJSON_CONTENT_TYPE)
        );
        assert_eq!(
            partial_content_type(Some("application/x-ndjson"), false),
            None
        );
        assert_eq!(
            partial_content_type(Some("application/x-ndjson"), true),
            Some(PARTIAL_NDJSON_CONTENT_TYPE)
        );
        assert_eq!(
            partial_content_type(Some("APPLICATION/X-NDJSON ; Q=0.5"), true),
            Some(PARTIAL_NDJSON_CONTENT_TYPE)
        );

        // q-weights, client preference between NDJSON and JSON, and non-partial headers
        assert_eq!(
            partial_content_type(
                Some("application/x-ndjson;q=0.5, application/json;q=0.9"),
                true
            ),
            Some(PARTIAL_JSON_CONTENT_TYPE)
        );
        assert_eq!(
            partial_content_type(
                Some("text/html;q=0.8, application/x-ndjson;q=0.9, application/json;q=0.9"),
                false,
            ),
            Some(PARTIAL_JSON_CONTENT_TYPE)
        );
        assert_eq!(
            partial_content_type(
                Some("text/html;q=0.8, application/x-ndjson;q=0.9, application/json;q=0.5"),
                false,
            ),
            None
        );
        assert_eq!(
            partial_content_type(Some("text/html;q=0.8, application/x-ndjson;q=0.9"), true),
            Some(PARTIAL_NDJSON_CONTENT_TYPE)
        );
        assert_eq!(
            partial_content_type(
                Some("text/html;q=1, application/x-ndjson;q=1, application/json;q=1"),
                false,
            ),
            Some(PARTIAL_JSON_CONTENT_TYPE)
        );
        assert_eq!(
            partial_content_type(Some("text/html;q=0.9, application/x-ndjson;q=0.8"), true),
            None
        );
        assert_eq!(
            partial_content_type(
                Some("text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8"),
                false,
            ),
            None
        );
        assert_eq!(partial_content_type(Some("*/*"), false), None);
        assert_eq!(
            partial_content_type(Some("application/x-ndjson;q=0"), true),
            None
        );
        assert_eq!(partial_content_type(None, false), None);
        assert!(accepts_partial(ndjson_and_json));
        assert!(!accepts_partial(Some(
            "application/x-ndjson, application/json;q=0"
        )));
        assert!(!accepts_partial(Some("text/html")));

        // Quoted parameters with embedded commas, semicolons, and escaped quotes
        assert_eq!(
            negotiate_accept(
                Some(r#"application/json;profile="a,b";q=0, text/html"#),
                false,
            ),
            AcceptKind::Html
        );
        assert_eq!(
            partial_content_type(
                Some(r#"application/json;profile="a,b";q=0, text/html"#),
                false,
            ),
            None
        );
        assert_eq!(
            partial_content_type(
                Some(r#"application/json;profile="a\"b;q=0";q=0.9, text/html;q=0.8"#),
                false,
            ),
            Some(PARTIAL_JSON_CONTENT_TYPE)
        );

        // Wildcard specificity for HTML (`text/*` and `*/*`) vs explicit overrides
        assert_eq!(
            partial_content_type(Some("text/*;q=1, application/json;q=0.5"), false),
            None
        );
        assert_eq!(
            partial_content_type(Some("*/*;q=1, application/json;q=0.5"), false),
            None
        );
        assert_eq!(
            partial_content_type(
                Some("text/html;q=0, text/*;q=1, application/json;q=0.5"),
                false
            ),
            Some(PARTIAL_JSON_CONTENT_TYPE)
        );
        assert_eq!(
            partial_content_type(
                Some("text/html;q=0, */*;q=1, application/json;q=0.5"),
                false
            ),
            Some(PARTIAL_JSON_CONTENT_TYPE)
        );
        assert_eq!(
            partial_content_type(Some("text/*;q=0, */*;q=1, application/json;q=0.5"), false),
            Some(PARTIAL_JSON_CONTENT_TYPE)
        );
        assert_eq!(
            partial_content_type(
                Some("text/html;q=0.2, text/*;q=1, application/json;q=0.5"),
                false
            ),
            Some(PARTIAL_JSON_CONTENT_TYPE)
        );
        assert_eq!(
            partial_content_type(Some("*/*, application/json"), false),
            Some(PARTIAL_JSON_CONTENT_TYPE)
        );
        // Wildcards alone never fabricate HTML fallback or JSON opt-in
        assert_eq!(negotiate_accept(Some("*/*"), false), AcceptKind::None);
        assert_eq!(
            negotiate_accept(Some("text/javascript,*/*;q=0.1"), false),
            AcceptKind::None
        );

        // Canonical application/x-ndjson q=0 must not be overridden by application/ndjson alias
        assert_eq!(
            partial_content_type(
                Some("application/x-ndjson;q=0, application/ndjson;q=1, application/json;q=0.5"),
                true,
            ),
            Some(PARTIAL_JSON_CONTENT_TYPE)
        );
        assert_eq!(partial_content_type(Some("application/ndjson"), true), None);
    }

    #[test]
    fn serve_request_from_accept_uses_json_content_type_for_ndjson_header() {
        let protocol = full_document_protocol();
        let handler = WebUIHandler::with_plugin(|| Box::new(WebUIHydrationPlugin::new()));

        let partial_req = ServeRequest::from_accept(
            RenderOptions::new("index.html", "/"),
            Some("application/x-ndjson, application/json"),
            "",
        );
        let partial_res = serve_request(&protocol, &handler, json!({}), &partial_req)
            .expect("partial response should succeed");
        assert_eq!(partial_res.content_type(), PARTIAL_JSON_CONTENT_TYPE);
        assert!(matches!(partial_res, ServeResponse::Json(_)));

        let html_req = ServeRequest::from_accept(
            RenderOptions::new("index.html", "/"),
            Some("text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8"),
            "",
        );
        let html_res = serve_request(&protocol, &handler, json!({}), &html_req)
            .expect("html response should succeed");
        assert_eq!(html_res.content_type(), HTML_CONTENT_TYPE);
        assert!(matches!(html_res, ServeResponse::Html(_)));
    }
}
