// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Non-fatal build-time warnings for native HTML form-control attribute
//! bindings that silently fail on dirty live controls or use invalid HTML
//! attributes.

use std::borrow::Cow;
use std::ops::Range;

use crate::diagnostic::LineCursor;
use crate::html::{Attr, Element, Event, Walker};
use crate::{codes, Diagnostic, HtmlParser, ParseOp};

/// Native HTML form-control tags inspected for attribute-binding pitfalls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NativeControlTag {
    Input,
    Select,
    Option,
    Textarea,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InputTypeKind {
    Omitted,
    Editable,
    CheckboxOrRadio,
    NonEditableOrDynamic,
}

#[derive(Clone, Copy)]
struct ClassifiedInputType {
    kind: InputTypeKind,
    rejected_by_value_prop: bool,
}

enum NativeControlFinding<'a> {
    InputValue {
        attr: Attr<'a>,
        expr: &'a str,
        has_rejected_file_type: bool,
    },
    InputChecked {
        attr: Attr<'a>,
        expr: &'a str,
    },
    SelectValue {
        attr: Attr<'a>,
        expr: &'a str,
    },
    OptionSelected {
        attr: Attr<'a>,
        expr: &'a str,
    },
    TextareaValue {
        attr: Attr<'a>,
        expr: &'a str,
    },
}

struct NativeControlAnalysis<'a> {
    finding: Option<NativeControlFinding<'a>>,
    select_interactive: Option<bool>,
}

struct WarningSite<'a, 'b> {
    owner: &'a str,
    element: &'a Element<'a>,
    attr: &'a Attr<'a>,
    cursor: &'b mut LineCursor,
}

enum AuthoredScanOp {
    Range(Range<usize>),
    RestoreInteractiveSelect(bool),
}

/// Fast tag-name classifier for native HTML form controls.
///
/// Dispatches on length first so non-form elements (`div`, `span`, `button`,
/// custom elements, …) fall through without scanning attributes.
#[inline]
pub(crate) fn classify_native_control(name: &str) -> Option<NativeControlTag> {
    match name.len() {
        5 if name.eq_ignore_ascii_case("input") => Some(NativeControlTag::Input),
        6 if name.eq_ignore_ascii_case("select") => Some(NativeControlTag::Select),
        6 if name.eq_ignore_ascii_case("option") => Some(NativeControlTag::Option),
        8 if name.eq_ignore_ascii_case("textarea") => Some(NativeControlTag::Textarea),
        _ => None,
    }
}

#[inline]
fn is_interactive_control_event(attr: &Attr<'_>) -> bool {
    (attr.name.eq_ignore_ascii_case("@input") || attr.name.eq_ignore_ascii_case("@change"))
        && attr.value.is_some_and(|value| !value.trim().is_empty())
}

#[inline]
fn extract_pure_binding(value: Option<&str>) -> Option<&str> {
    let inner = HtmlParser::extract_single_handlebars(value?)?;
    (!inner.contains("}}")).then_some(inner)
}

fn classify_input_type(value: Option<&str>) -> ClassifiedInputType {
    let Some(raw) = value else {
        return ClassifiedInputType {
            kind: InputTypeKind::Editable,
            rejected_by_value_prop: false,
        };
    };
    if HtmlParser::contains_handlebars(raw) {
        return ClassifiedInputType {
            kind: InputTypeKind::NonEditableOrDynamic,
            rejected_by_value_prop: true,
        };
    }
    let decoded: Cow<'_, str> = if raw.contains('&') {
        html_escape::decode_html_entities(raw)
    } else {
        Cow::Borrowed(raw)
    };
    // HTML input `type` keywords match ASCII case-insensitively without trimming;
    // padded values such as `" file "` are invalid and default to editable `text`.
    let exact: &str = decoded.as_ref();
    let kind = if exact.eq_ignore_ascii_case("checkbox") || exact.eq_ignore_ascii_case("radio") {
        InputTypeKind::CheckboxOrRadio
    } else if exact.eq_ignore_ascii_case("hidden")
        || exact.eq_ignore_ascii_case("file")
        || exact.eq_ignore_ascii_case("button")
        || exact.eq_ignore_ascii_case("submit")
        || exact.eq_ignore_ascii_case("reset")
        || exact.eq_ignore_ascii_case("image")
    {
        InputTypeKind::NonEditableOrDynamic
    } else {
        InputTypeKind::Editable
    };
    // `validate_native_input_value_type` trims and rejects `file` on any `type`
    // attribute; track this separately so warning help never recommends an
    // invalid drop-in `:value` replacement.
    let rejected_by_value_prop = exact.trim().eq_ignore_ascii_case("file");
    ClassifiedInputType {
        kind,
        rejected_by_value_prop,
    }
}

fn analyze_native_control<'a>(
    element: &Element<'a>,
    control: NativeControlTag,
    in_interactive_select: bool,
) -> NativeControlAnalysis<'a> {
    match control {
        NativeControlTag::Input => NativeControlAnalysis {
            finding: analyze_input_control(element),
            select_interactive: None,
        },
        NativeControlTag::Select => analyze_select_control(element),
        NativeControlTag::Option => NativeControlAnalysis {
            finding: analyze_option_control(element, in_interactive_select),
            select_interactive: None,
        },
        NativeControlTag::Textarea => NativeControlAnalysis {
            finding: analyze_textarea_control(element),
            select_interactive: None,
        },
    }
}

fn analyze_input_control<'a>(element: &Element<'a>) -> Option<NativeControlFinding<'a>> {
    let mut has_event = false;
    let mut input_type = InputTypeKind::Omitted;
    let mut has_rejected_file_type = false;
    let mut value_binding: Option<(Attr<'a>, &'a str)> = None;
    let mut checked_binding: Option<(Attr<'a>, &'a str)> = None;

    for attr in element.attrs() {
        if is_interactive_control_event(&attr) {
            has_event = true;
        } else if attr.name.eq_ignore_ascii_case("type") {
            let classified = classify_input_type(attr.value);
            if input_type == InputTypeKind::Omitted {
                input_type = classified.kind;
            } else if attr.value.is_some_and(HtmlParser::contains_handlebars) {
                input_type = InputTypeKind::NonEditableOrDynamic;
            }
            has_rejected_file_type |= classified.rejected_by_value_prop;
        } else if attr.name.eq_ignore_ascii_case("value") && value_binding.is_none() {
            if let Some(expr) = extract_pure_binding(attr.value) {
                value_binding = Some((attr, expr));
            }
        } else if attr
            .name
            .strip_prefix('?')
            .is_some_and(|name| name.eq_ignore_ascii_case("checked"))
            && checked_binding.is_none()
        {
            if let Some(expr) = extract_pure_binding(attr.value) {
                checked_binding = Some((attr, expr));
            }
        }
    }

    if !has_event {
        return None;
    }

    match input_type {
        InputTypeKind::Omitted | InputTypeKind::Editable => {
            value_binding.map(|(attr, expr)| NativeControlFinding::InputValue {
                attr,
                expr,
                has_rejected_file_type,
            })
        }
        InputTypeKind::CheckboxOrRadio => {
            checked_binding.map(|(attr, expr)| NativeControlFinding::InputChecked { attr, expr })
        }
        InputTypeKind::NonEditableOrDynamic => None,
    }
}

fn analyze_select_control<'a>(element: &Element<'a>) -> NativeControlAnalysis<'a> {
    let mut is_interactive = false;
    let mut value_binding: Option<(Attr<'a>, &'a str)> = None;

    for attr in element.attrs() {
        if is_interactive_control_event(&attr) {
            is_interactive = true;
        } else if attr.name.eq_ignore_ascii_case("value") && value_binding.is_none() {
            if let Some(expr) = extract_pure_binding(attr.value) {
                value_binding = Some((attr, expr));
            }
        }
    }

    NativeControlAnalysis {
        finding: value_binding.map(|(attr, expr)| NativeControlFinding::SelectValue { attr, expr }),
        select_interactive: Some(is_interactive),
    }
}

fn analyze_option_control<'a>(
    element: &Element<'a>,
    in_interactive_select: bool,
) -> Option<NativeControlFinding<'a>> {
    if !in_interactive_select {
        return None;
    }
    for attr in element.attrs() {
        if attr
            .name
            .strip_prefix('?')
            .is_some_and(|name| name.eq_ignore_ascii_case("selected"))
        {
            return extract_pure_binding(attr.value)
                .map(|expr| NativeControlFinding::OptionSelected { attr, expr });
        }
    }
    None
}

fn analyze_textarea_control<'a>(element: &Element<'a>) -> Option<NativeControlFinding<'a>> {
    for attr in element.attrs() {
        if attr.name.eq_ignore_ascii_case("value") {
            return extract_pure_binding(attr.value)
                .map(|expr| NativeControlFinding::TextareaValue { attr, expr });
        }
    }
    None
}

impl HtmlParser {
    /// Inspect a native form control for attribute bindings that diverge from
    /// live DOM state or use invalid HTML attributes, and track enclosing
    /// interactive `<select>` state for `<option>` descendants.
    ///
    /// Marked `#[cold]`/`#[inline(never)]` so non-form elements in
    /// [`Self::enter_regular_element`] keep a tight straight-line fallthrough.
    #[cold]
    #[inline(never)]
    pub(super) fn enter_native_control<'a>(
        &mut self,
        element: &Element<'a>,
        control: NativeControlTag,
        ops: &mut Vec<ParseOp<'a>>,
    ) {
        let analysis = analyze_native_control(element, control, self.in_interactive_select);
        if let Some(finding) = analysis.finding {
            if self.parsing_transformed_component {
                self.component_native_control_warning = true;
            } else {
                self.warnings.push(build_warning(
                    &self.current_fragment_id,
                    element,
                    finding,
                    &mut self.warning_line_cursor,
                ));
            }
        }
        if let Some(interactive) = analysis.select_interactive {
            if !element.self_closing() && interactive != self.in_interactive_select {
                ops.push(ParseOp::RestoreInteractiveSelect(
                    self.in_interactive_select,
                ));
                self.in_interactive_select = interactive;
            }
        }
    }
}

/// Collect `native-control-attribute` warnings directly from a registered
/// component's authored HTML before SSR wrapper/unwrapping, comment stripping,
/// or style minification shifts source offsets.
///
/// Runs only when parsing `built.ssr` detected at least one warning, keeping
/// clean components zero-overhead. Uses an iterative pre-order stack and a
/// single forward [`LineCursor`] for linear `O(authored_html.len())` scanning.
#[cold]
#[inline(never)]
pub(super) fn collect_authored_warnings(
    owner: &str,
    authored_html: &str,
    warnings: &mut Vec<Diagnostic>,
) {
    let mut ops = Vec::with_capacity(8);
    ops.push(AuthoredScanOp::Range(0..authored_html.len()));
    let mut in_interactive_select = false;
    let mut cursor = LineCursor::new();

    while let Some(op) = ops.pop() {
        match op {
            AuthoredScanOp::RestoreInteractiveSelect(previous) => {
                in_interactive_select = previous;
            }
            AuthoredScanOp::Range(range) => {
                for event in Walker::new_range(authored_html, range.start, range.end) {
                    let Event::Element(element) = event else {
                        continue;
                    };
                    if element.close_end() < range.end {
                        ops.push(AuthoredScanOp::Range(element.close_end()..range.end));
                    }

                    let name = element.name();
                    if name.eq_ignore_ascii_case("style") {
                        break;
                    }
                    if name == "route" {
                        push_route_boundary_ranges(&element, &mut ops);
                        break;
                    }

                    let select_interactive = if let Some(control) = classify_native_control(name) {
                        let analysis =
                            analyze_native_control(&element, control, in_interactive_select);
                        if let Some(finding) = analysis.finding {
                            warnings.push(build_warning(owner, &element, finding, &mut cursor));
                        }
                        analysis.select_interactive
                    } else {
                        None
                    };

                    if !element.self_closing() && !element.is_void() {
                        let inner = element.inner();
                        if !inner.is_empty() {
                            if let Some(interactive) = select_interactive {
                                if interactive != in_interactive_select {
                                    ops.push(AuthoredScanOp::RestoreInteractiveSelect(
                                        in_interactive_select,
                                    ));
                                    in_interactive_select = interactive;
                                }
                            } else if name.eq_ignore_ascii_case("template") && in_interactive_select
                            {
                                ops.push(AuthoredScanOp::RestoreInteractiveSelect(true));
                                in_interactive_select = false;
                            }
                            ops.push(AuthoredScanOp::Range(inner));
                        }
                    }
                    break;
                }
            }
        }
    }
}

fn push_route_boundary_ranges(route: &Element<'_>, ops: &mut Vec<AuthoredScanOp>) {
    let inner = route.inner();
    if inner.is_empty() {
        return;
    }
    let start_len = ops.len();
    for event in Walker::new_range(route.source(), inner.start, inner.end) {
        if let Event::Element(child) = event {
            if child.name() == "boundary" || child.name() == "route" {
                ops.push(AuthoredScanOp::Range(child.start..child.close_end()));
            }
        }
    }
    ops[start_len..].reverse();
}

#[cold]
#[inline(never)]
fn build_warning(
    owner: &str,
    element: &Element<'_>,
    finding: NativeControlFinding<'_>,
    cursor: &mut LineCursor,
) -> Diagnostic {
    match finding {
        NativeControlFinding::InputValue {
            attr,
            expr,
            has_rejected_file_type: false,
        } => native_control_warning(
            WarningSite {
                owner,
                element,
                attr: &attr,
                cursor,
            },
            "value attribute on interactive <input> updates defaultValue, not live value",
            format!(
                "use :value=\"{{{{{expr}}}}}\" to update the live value after user edits, or keep an uncontrolled input and read/clear it with FormData and form.reset()"
            ),
        ),
        NativeControlFinding::InputValue {
            attr,
            expr,
            has_rejected_file_type: true,
        } => native_control_warning(
            WarningSite {
                owner,
                element,
                attr: &attr,
                cursor,
            },
            "value attribute on interactive <input> updates defaultValue, not live value",
            format!(
                "remove the whitespace-padded or duplicate file type attribute before using :value=\"{{{{{expr}}}}}\" (browsers treat invalid/first types as text, while :value rejects file types), or keep an uncontrolled input and read/clear it with FormData and form.reset()"
            ),
        ),
        NativeControlFinding::InputChecked { attr, expr } => native_control_warning(
            WarningSite {
                owner,
                element,
                attr: &attr,
                cursor,
            },
            "?checked attribute on interactive <input> updates defaultChecked, not live checked state",
            format!(
                "use :checked=\"{{{{{expr}}}}}\" to update the live checked property after user interaction"
            ),
        ),
        NativeControlFinding::OptionSelected { attr, expr } => native_control_warning(
            WarningSite {
                owner,
                element,
                attr: &attr,
                cursor,
            },
            "?selected attribute on <option> inside interactive <select> updates defaultSelected, not live selection",
            format!(
                "use :selected=\"{{{{{expr}}}}}\" on <option> to update live selection after user changes"
            ),
        ),
        NativeControlFinding::TextareaValue { attr, expr } => native_control_warning(
            WarningSite {
                owner,
                element,
                attr: &attr,
                cursor,
            },
            "value is not a valid HTML attribute on <textarea>",
            format!(
                "use <textarea :value=\"{{{{{expr}}}}}\"></textarea> for a live value binding, or <textarea>{{{{{expr}}}}}</textarea> for an HTML default"
            ),
        ),
        NativeControlFinding::SelectValue { attr, expr } => native_control_warning(
            WarningSite {
                owner,
                element,
                attr: &attr,
                cursor,
            },
            "value is not a valid HTML attribute on <select>",
            format!(
                "remove value from <select> and bind :selected=\"{{{{option == {expr}}}}}\" on each <option> instead"
            ),
        ),
    }
}

#[cold]
#[inline(never)]
fn native_control_warning(
    site: WarningSite<'_, '_>,
    title: &'static str,
    help: String,
) -> Diagnostic {
    let (line, column) = site.cursor.position(
        site.element.source(),
        site.element.start + site.attr.raw_range.start,
    );
    let diag = Diagnostic::warning(title)
        .code(codes::NATIVE_CONTROL_ATTRIBUTE)
        .position(line, column)
        .element(site.element.name())
        .snippet(site.attr.raw)
        .help(help);
    if site.owner.is_empty() {
        diag
    } else {
        diag.component(site.owner)
    }
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;
    use crate::plugin::webui::WebUIParserPlugin;
    use crate::{ComponentRegistration, DomStrategy, Severity};

    fn parse_warnings(html: &str) -> Vec<Diagnostic> {
        let mut parser = HtmlParser::new();
        parser.parse("index.html", html).unwrap();
        parser.take_warnings()
    }

    fn parse_warnings_with_webui_plugin(html: &str) -> Vec<Diagnostic> {
        let mut parser = HtmlParser::with_plugin(Box::new(WebUIParserPlugin::new()));
        parser.parse("index.html", html).unwrap();
        parser.take_warnings()
    }

    #[test]
    fn warns_for_interactive_editable_input_value() {
        let html = "<div>\n  <input value=\"{{query}}\" @input=\"{onInput(e)}\" />\n</div>";
        let warnings = parse_warnings(html);
        assert_eq!(warnings.len(), 1, "warnings: {warnings:?}");
        let warning = &warnings[0];
        assert_eq!(warning.severity(), Severity::Warning);
        assert_eq!(warning.error_code(), Some(codes::NATIVE_CONTROL_ATTRIBUTE));
        assert_eq!(warning.component_name(), Some("index.html"));
        assert_eq!(warning.element_name(), Some("input"));
        assert_eq!(warning.position_line_column(), Some((2, 10)));
        assert_eq!(warning.snippet_text(), Some(r#"value="{{query}}""#));
        let help = warning.help_text().expect("help text");
        assert!(help.contains(r#":value="{{query}}""#), "help: {help}");
        assert!(help.contains("FormData"), "help: {help}");
        assert!(help.contains("form.reset()"), "help: {help}");
        let rendered = warning.to_string();
        assert!(
            !rendered.contains('\x1b'),
            "ANSI in library output: {rendered:?}"
        );
        assert!(
            rendered.contains("--> index.html:2:10"),
            "rendered: {rendered}"
        );

        for template in [
            r#"<input value="{{q}}" @change="{onChange(e)}" />"#,
            r#"<input type="text" value="{{q}}" @input="{onInput(e)}" />"#,
            r#"<input type="search" value="{{q}}" @input="{onInput(e)}" />"#,
            r#"<input type="email" value="{{q}}" @change="{onChange(e)}" />"#,
            r#"<input type="url" value="{{q}}" @input="{onInput(e)}" />"#,
            r#"<input type="tel" value="{{q}}" @input="{onInput(e)}" />"#,
            r#"<input type="password" value="{{q}}" @input="{onInput(e)}" />"#,
            r#"<input type="number" value="{{q}}" @input="{onInput(e)}" />"#,
            r#"<input type="range" value="{{q}}" @input="{onInput(e)}" />"#,
            r#"<input type="date" value="{{q}}" @change="{onChange(e)}" />"#,
            r#"<input type="color" value="{{q}}" @input="{onInput(e)}" />"#,
            r#"<input type="" value="{{q}}" @input="{onInput(e)}" />"#,
            r#"<input type="TEXT" value="{{q}}" @input="{onInput(e)}" />"#,
            r#"<input type="t&#101;xt" value="{{q}}" @input="{onInput(e)}" />"#,
            r#"<input type=" file " value="{{q}}" @input="{onInput(e)}" />"#,
            r#"<input type=" hidden " value="{{q}}" @input="{onInput(e)}" />"#,
            r#"<input type=" checkbox " value="{{q}}" @input="{onInput(e)}" />"#,
            r#"<input @input="{onInput(e)}" value="{{q}}" type="text" />"#,
            r#"<INPUT VALUE="{{q}}" @INPUT="{onInput(e)}" />"#,
        ] {
            let warnings = parse_warnings_with_webui_plugin(template);
            assert_eq!(warnings.len(), 1, "template: {template} -> {warnings:?}");
            assert_eq!(
                warnings[0].error_code(),
                Some(codes::NATIVE_CONTROL_ATTRIBUTE),
                "template: {template}"
            );
            assert!(
                warnings[0]
                    .help_text()
                    .is_some_and(|h| h.contains(r#":value="{{q}}""#)),
                "template: {template} -> {:?}",
                warnings[0].help_text()
            );
        }
    }

    #[test]
    fn warns_for_interactive_checkbox_and_radio_checked() {
        let checkbox_html =
            "<label>\n  <input type=\"checkbox\" ?checked=\"{{isDone}}\" @change=\"{toggle(e)}\" />\n</label>";
        let warnings = parse_warnings(checkbox_html);
        assert_eq!(warnings.len(), 1, "warnings: {warnings:?}");
        let warning = &warnings[0];
        assert_eq!(warning.severity(), Severity::Warning);
        assert_eq!(warning.error_code(), Some(codes::NATIVE_CONTROL_ATTRIBUTE));
        assert_eq!(warning.position_line_column(), Some((2, 26)));
        assert_eq!(warning.snippet_text(), Some(r#"?checked="{{isDone}}""#));
        assert!(
            warning
                .help_text()
                .is_some_and(|h| h.contains(r#":checked="{{isDone}}""#)),
            "help: {:?}",
            warning.help_text()
        );

        let radio_html = r#"<input type="radio" name="g" value="{{item.id}}" ?checked="{{selected == item.id}}" @change="{pick(e)}" />"#;
        let warnings = parse_warnings_with_webui_plugin(radio_html);
        assert_eq!(
            warnings.len(),
            1,
            "radio must warn only on ?checked, not constant value: {warnings:?}"
        );
        assert_eq!(
            warnings[0].snippet_text(),
            Some(r#"?checked="{{selected == item.id}}""#)
        );
        assert!(warnings[0]
            .help_text()
            .is_some_and(|h| h.contains(r#":checked="{{selected == item.id}}""#)));

        for template in [
            r#"<input type="checkbox" ?checked="{{done}}" @input="{onInput(e)}" />"#,
            r#"<input type="CHECKBOX" ?CHECKED="{{done}}" @change="{onChange(e)}" />"#,
            r#"<input type="check&#98;ox" ?checked={{done}} @change="{onChange(e)}" />"#,
            r#"<input @change="{onChange(e)}" ?checked="{{done}}" type="radio" value="a" />"#,
        ] {
            let warnings = parse_warnings(template);
            assert_eq!(warnings.len(), 1, "template: {template} -> {warnings:?}");
            assert_eq!(
                warnings[0].error_code(),
                Some(codes::NATIVE_CONTROL_ATTRIBUTE)
            );
            assert!(warnings[0]
                .help_text()
                .is_some_and(|h| h.contains(r#":checked="{{done}}""#)));
        }
    }

    #[test]
    fn warns_for_option_selected_inside_interactive_select() {
        let html = concat!(
            "<select @change=\"{onChange(e)}\">\n",
            "  <for each=\"opt in opts\">\n",
            "    <option value=\"{{opt.id}}\" ?selected=\"{{opt.id == current}}\">{{opt.label}}</option>\n",
            "  </for>\n",
            "</select>"
        );
        let warnings = parse_warnings_with_webui_plugin(html);
        assert_eq!(warnings.len(), 1, "warnings: {warnings:?}");
        let warning = &warnings[0];
        assert_eq!(warning.severity(), Severity::Warning);
        assert_eq!(warning.error_code(), Some(codes::NATIVE_CONTROL_ATTRIBUTE));
        assert_eq!(warning.element_name(), Some("option"));
        assert_eq!(warning.position_line_column(), Some((3, 32)));
        assert_eq!(
            warning.snippet_text(),
            Some(r#"?selected="{{opt.id == current}}""#)
        );
        assert!(warning
            .help_text()
            .is_some_and(|h| h.contains(r#":selected="{{opt.id == current}}""#)));

        for template in [
            r#"<select @input="{onInput(e)}"><option ?selected="{{cur == 'a'}}">A</option></select>"#,
            r#"<select @change="{onChange(e)}"><optgroup label="G"><option ?selected="{{cur == 'a'}}">A</option></optgroup></select>"#,
            r#"<select @change="{onChange(e)}"><if condition="show"><option ?selected="{{cur == 'a'}}">A</option></if></select>"#,
            r#"<SELECT @CHANGE="{onChange(e)}"><OPTION ?SELECTED="{{cur == 'a'}}">A</OPTION></SELECT>"#,
        ] {
            let warnings = parse_warnings(template);
            assert_eq!(warnings.len(), 1, "template: {template} -> {warnings:?}");
            assert_eq!(
                warnings[0].error_code(),
                Some(codes::NATIVE_CONTROL_ATTRIBUTE)
            );
        }

        // Restores cleanly after </select> and isolates nested non-interactive <select> / <template>.
        let scoped = concat!(
            "<select @change=\"{onChange(e)}\">",
            "<select><option ?selected=\"{{inner}}\">Inner</option></select>",
            "<template><option ?selected=\"{{inert}}\">Inert</option></template>",
            "<option ?selected=\"{{outer}}\">Outer</option>",
            "</select>",
            "<select><option ?selected=\"{{after}}\">After</option></select>",
        );
        let warnings = parse_warnings(scoped);
        assert_eq!(warnings.len(), 1, "scoped warnings: {warnings:?}");
        assert_eq!(warnings[0].snippet_text(), Some(r#"?selected="{{outer}}""#));
    }

    #[test]
    fn warns_for_textarea_and_select_value_attributes() {
        let textarea_html = "<form>\n  <textarea value=\"{{notes}}\"></textarea>\n</form>";
        let warnings = parse_warnings(textarea_html);
        assert_eq!(warnings.len(), 1, "warnings: {warnings:?}");
        let warning = &warnings[0];
        assert_eq!(warning.severity(), Severity::Warning);
        assert_eq!(warning.error_code(), Some(codes::NATIVE_CONTROL_ATTRIBUTE));
        assert_eq!(warning.element_name(), Some("textarea"));
        assert_eq!(warning.position_line_column(), Some((2, 13)));
        assert_eq!(warning.snippet_text(), Some(r#"value="{{notes}}""#));
        let help = warning.help_text().expect("help text");
        assert!(
            help.contains(r#"<textarea :value="{{notes}}"></textarea>"#),
            "help: {help}"
        );
        assert!(
            help.contains(r#"<textarea>{{notes}}</textarea>"#),
            "help: {help}"
        );

        let self_closing_textarea = r#"<textarea value="{{notes}}" />"#;
        assert_eq!(parse_warnings(self_closing_textarea).len(), 1);

        let select_html = "<form>\n  <select value=\"{{selected}}\"><option value=\"a\">A</option></select>\n</form>";
        let warnings = parse_warnings(select_html);
        assert_eq!(warnings.len(), 1, "warnings: {warnings:?}");
        let warning = &warnings[0];
        assert_eq!(warning.severity(), Severity::Warning);
        assert_eq!(warning.error_code(), Some(codes::NATIVE_CONTROL_ATTRIBUTE));
        assert_eq!(warning.element_name(), Some("select"));
        assert_eq!(warning.position_line_column(), Some((2, 11)));
        assert_eq!(warning.snippet_text(), Some(r#"value="{{selected}}""#));
        let help = warning.help_text().expect("help text");
        assert!(help.contains(":selected"), "help: {help}");
        assert!(help.contains("<option>"), "help: {help}");

        // Combined <select value @change> + <option ?selected> reports both sites.
        let both = concat!(
            "<select value=\"{{density}}\" @change=\"{onChange(e)}\">\n",
            "  <option value=\"a\" ?selected=\"{{density == 'a'}}\">A</option>\n",
            "</select>"
        );
        let warnings = parse_warnings(both);
        assert_eq!(warnings.len(), 2, "warnings: {warnings:?}");
        assert_eq!(warnings[0].element_name(), Some("select"));
        assert_eq!(warnings[0].position_line_column(), Some((1, 9)));
        assert_eq!(warnings[1].element_name(), Some("option"));
        assert_eq!(warnings[1].position_line_column(), Some((2, 21)));
    }

    #[test]
    fn attributes_component_name_and_position_for_registered_components() {
        // Default Shadow DOM wraps `<input ...>` in `<template shadowrootmode="open">`,
        // which must NOT shift the reported line/column from authored HTML.
        let cases: &[(&str, DomStrategy, bool, &str, (usize, usize))] = &[
            (
                "shadow-first-line",
                DomStrategy::Shadow,
                false,
                r#"<input value="{{query}}" @input="{onInput(e)}" />"#,
                (1, 8),
            ),
            (
                "shadow-explicit-wrapper-and-comments",
                DomStrategy::Shadow,
                false,
                "<!-- header -->\n<template shadowrootmode=\"open\" @keydown=\"{onKey(e)}\">\n  <!-- field -->\n  <input value=\"{{query}}\" @input=\"{onInput(e)}\" />\n</template>",
                (4, 10),
            ),
            (
                "light-bare-template-unwrap-and-comment",
                DomStrategy::Shadow,
                false,
                "<template>\n  <!-- field -->\n  <input value=\"{{query}}\" @input=\"{onInput(e)}\" />\n</template>",
                (3, 10),
            ),
            (
                "light-leading-and-inline-comments",
                DomStrategy::Light,
                false,
                "<!-- leading -->\n<div><!-- inline --><input value=\"{{query}}\" @input=\"{onInput(e)}\" /></div>",
                (2, 28),
            ),
            (
                "light-minified-multiline-style",
                DomStrategy::Light,
                true,
                "<style>\n  .x {\n    color: red;\n  }\n</style>\n<input value=\"{{query}}\" @input=\"{onInput(e)}\" />",
                (6, 8),
            ),
        ];

        for &(tag, dom, minify, template, expected_pos) in cases {
            let mut options = crate::ParserOptions::default();
            options.dom_strategy = dom;
            options.minify = minify;
            let mut parser =
                HtmlParser::with_plugin_options(Box::new(WebUIParserPlugin::new()), options);
            parser
                .component_registry_mut()
                .register_component(ComponentRegistration::new(tag, template, None, true))
                .unwrap();
            parser
                .parse("index.html", &format!("<{tag}></{tag}>"))
                .unwrap();

            let warnings = parser.take_warnings();
            assert_eq!(warnings.len(), 1, "{tag}: {warnings:?}");
            assert_eq!(
                warnings[0].error_code(),
                Some(codes::NATIVE_CONTROL_ATTRIBUTE)
            );
            assert_eq!(warnings[0].component_name(), Some(tag));
            assert_eq!(
                warnings[0].position_line_column(),
                Some(expected_pos),
                "{tag}: {warnings:?}"
            );
            assert_eq!(warnings[0].snippet_text(), Some(r#"value="{{query}}""#));
        }

        // Route-mounted default Shadow component also reports authored coordinates.
        let mut route_parser = HtmlParser::with_plugin(Box::new(WebUIParserPlugin::new()));
        route_parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "search-page",
                "<!-- route page -->\n<input value=\"{{query}}\" @input=\"{onInput(e)}\" />",
                None,
                true,
            ))
            .unwrap();
        route_parser
            .parse(
                "index.html",
                r#"<route path="/" component="search-page" exact />"#,
            )
            .unwrap();
        let warnings = route_parser.take_warnings();
        assert_eq!(warnings.len(), 1, "route warnings: {warnings:?}");
        assert_eq!(warnings[0].component_name(), Some("search-page"));
        assert_eq!(warnings[0].position_line_column(), Some((2, 8)));
    }

    #[test]
    fn aligns_padded_and_duplicate_file_type_help_and_recommended_replacements_parse_cleanly() {
        // Padded or duplicate `file` types still warn (browsers default invalid/first types to text),
        // and explicitly warn about removing the padded/duplicate file type before `:value`.
        for template in [
            r#"<input type=" file " value="{{q}}" @input="{onInput(e)}" />"#,
            r#"<input type="text" type="file" value="{{q}}" @input="{onInput(e)}" />"#,
            r#"<input type="text" type=" f&#105;le " value="{{q}}" @input="{onInput(e)}" />"#,
        ] {
            let warnings = parse_warnings_with_webui_plugin(template);
            assert_eq!(warnings.len(), 1, "template: {template} -> {warnings:?}");
            let help = warnings[0].help_text().expect("help text");
            assert!(
                help.contains("remove the whitespace-padded or duplicate file type"),
                "expected file-type warning guidance for {template}, got: {help}"
            );
            assert!(help.contains(r#":value="{{q}}""#), "help: {help}");
            assert!(help.contains("FormData"), "help: {help}");
        }

        // Every warning rule's recommended replacement parses cleanly with zero errors and zero warnings.
        let warned_and_fixed = [
            (
                r#"<input value="{{q}}" @input="{onInput(e)}" />"#,
                r#"<input :value="{{q}}" @input="{onInput(e)}" />"#,
            ),
            (
                r#"<input type="text" value="{{q}}" @input="{onInput(e)}" />"#,
                r#"<input type="text" :value="{{q}}" @input="{onInput(e)}" />"#,
            ),
            (
                r#"<input type=" hidden " value="{{q}}" @input="{onInput(e)}" />"#,
                r#"<input type=" hidden " :value="{{q}}" @input="{onInput(e)}" />"#,
            ),
            (
                r#"<input type=" file " value="{{q}}" @input="{onInput(e)}" />"#,
                r#"<input :value="{{q}}" @input="{onInput(e)}" />"#,
            ),
            (
                r#"<input type="text" type="file" value="{{q}}" @input="{onInput(e)}" />"#,
                r#"<input type="text" :value="{{q}}" @input="{onInput(e)}" />"#,
            ),
            (
                r#"<input type="checkbox" ?checked="{{done}}" @change="{onChange(e)}" />"#,
                r#"<input type="checkbox" :checked="{{done}}" @change="{onChange(e)}" />"#,
            ),
            (
                r#"<input type="radio" name="g" value="{{id}}" ?checked="{{sel == id}}" @change="{onChange(e)}" />"#,
                r#"<input type="radio" name="g" value="{{id}}" :checked="{{sel == id}}" @change="{onChange(e)}" />"#,
            ),
            (
                r#"<select @change="{onChange(e)}"><option value="{{o.id}}" ?selected="{{o.id == cur}}">{{o.label}}</option></select>"#,
                r#"<select @change="{onChange(e)}"><option value="{{o.id}}" :selected="{{o.id == cur}}">{{o.label}}</option></select>"#,
            ),
            (
                r#"<textarea value="{{notes}}"></textarea>"#,
                r#"<textarea :value="{{notes}}"></textarea>"#,
            ),
            (
                r#"<textarea value="{{notes}}"></textarea>"#,
                r#"<textarea>{{notes}}</textarea>"#,
            ),
            (
                r#"<select value="{{choice}}"><option value="a">A</option></select>"#,
                r#"<select><option value="a" :selected="{{option == choice}}">A</option></select>"#,
            ),
        ];

        for (warned, fixed) in warned_and_fixed {
            let before = parse_warnings_with_webui_plugin(warned);
            assert_eq!(
                before.len(),
                1,
                "expected 1 warning for {warned}: {before:?}"
            );
            let mut parser = HtmlParser::with_plugin(Box::new(WebUIParserPlugin::new()));
            parser.parse("index.html", fixed).unwrap_or_else(|err| {
                panic!("recommended replacement failed to parse: {fixed}: {err}")
            });
            let after = parser.take_warnings();
            assert!(
                after.is_empty(),
                "recommended replacement still warned for {fixed}: {after:?}"
            );
        }
    }

    #[test]
    fn incremental_line_cursor_reports_exact_positions_across_many_siblings() {
        let mut html = String::from("<form>");
        let mut expected = Vec::new();
        for i in 0..50 {
            if i % 5 == 0 {
                html.push('\n');
                html.push_str("  ");
            }
            html.push_str("<input ");
            let offset = html.len();
            html.push_str(r#"value="{{q}}" @input="{onInput(e)}" />"#);
            expected.push(crate::diagnostic::line_column(&html, offset));
        }
        html.push_str("</form>");

        let warnings = parse_warnings(&html);
        let actual: Vec<(usize, usize)> = warnings
            .iter()
            .map(|w| w.position_line_column().expect("position"))
            .collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn stays_silent_for_all_non_trigger_invariants() {
        let clean_templates = [
            // Uncontrolled defaults without @input / @change.
            r#"<input value="{{query}}" />"#,
            r#"<input type="text" value="{{query}}" />"#,
            r#"<input type="text" value="{{query}}" @keydown="{onKey(e)}" @blur="{onBlur(e)}" />"#,
            r#"<input type="checkbox" ?checked="{{done}}" />"#,
            r#"<input type="checkbox" ?checked="{{done}}" @click="{onClick(e)}" />"#,
            r#"<input type="radio" name="g" value="{{id}}" ?checked="{{sel == id}}" />"#,
            r#"<select><option value="{{o.v}}" ?selected="{{o.v == cur}}">{{o.l}}</option></select>"#,
            r#"<select @focus="{onFocus(e)}"><option ?selected="{{cur == 'a'}}">A</option></select>"#,
            r#"<option ?selected="{{cur == 'a'}}">A</option>"#,
            r#"<textarea>{{notes}}</textarea>"#,
            r#"<textarea @input="{onInput(e)}">{{notes}}</textarea>"#,
            // Live property bindings.
            r#"<input type="text" :value="{{query}}" @input="{onInput(e)}" />"#,
            r#"<input type="checkbox" :checked="{{done}}" @change="{onChange(e)}" />"#,
            r#"<input type="radio" name="g" value="{{id}}" :checked="{{sel == id}}" @change="{onChange(e)}" />"#,
            r#"<textarea :value="{{notes}}" @input="{onInput(e)}"></textarea>"#,
            r#"<select @change="{onChange(e)}"><option value="{{o.v}}" :selected="{{o.v == cur}}">{{o.l}}</option></select>"#,
            // Constant radio / checkbox / option value attributes.
            r#"<input type="radio" name="g" value="{{item.id}}" @change="{onChange(e)}" />"#,
            r#"<input type="checkbox" value="{{item.id}}" @change="{onChange(e)}" />"#,
            r#"<select @change="{onChange(e)}"><option value="{{item.id}}">{{item.label}}</option></select>"#,
            // Hidden inputs.
            r#"<input type="hidden" value="{{token}}" @input="{onInput(e)}" @change="{onChange(e)}" />"#,
            r#"<input type="HIDDEN" value="{{token}}" @change="{onChange(e)}" />"#,
            // Non-editable file / button / submit / reset / image input types.
            r#"<input type="file" value="{{f}}" @change="{onChange(e)}" />"#,
            r#"<input type="f&#105;le" value="{{f}}" @change="{onChange(e)}" />"#,
            r#"<input type="button" value="{{label}}" @change="{onChange(e)}" />"#,
            r#"<input type="submit" value="{{label}}" @input="{onInput(e)}" />"#,
            r#"<input type="reset" value="{{label}}" @input="{onInput(e)}" />"#,
            r#"<input type="image" value="{{label}}" @change="{onChange(e)}" />"#,
            // Mixed and static attribute values.
            r#"<input type="text" value="prefix-{{q}}" @input="{onInput(e)}" />"#,
            r#"<input type="text" value="{{a}} {{b}}" @input="{onInput(e)}" />"#,
            r#"<input type="text" value="static" @input="{onInput(e)}" />"#,
            r#"<input type="checkbox" ?checked="prefix-{{c}}" @change="{onChange(e)}" />"#,
            r#"<select @change="{onChange(e)}"><option ?selected="prefix-{{s}}">A</option></select>"#,
            r#"<textarea value="hello {{world}}">Hi</textarea>"#,
            r#"<textarea value="static">Hi</textarea>"#,
            r#"<select value="prefix-{{x}}"><option>A</option></select>"#,
            r#"<select value="static"><option>A</option></select>"#,
            // Dynamic type="{{...}}".
            r#"<input type="{{inputType}}" value="{{val}}" @input="{onInput(e)}" />"#,
            r#"<input type="{{inputType}}" ?checked="{{checked}}" @change="{onChange(e)}" />"#,
            r#"<input type="text-{{suffix}}" value="{{val}}" @input="{onInput(e)}" />"#,
            // Custom elements (unregistered).
            r#"<my-input value="{{q}}" @input="{onInput(e)}"></my-input>"#,
            r#"<my-input type="checkbox" ?checked="{{c}}" @change="{onChange(e)}"></my-input>"#,
            r#"<my-textarea value="{{note}}"></my-textarea>"#,
            r#"<my-select value="{{sel}}" @change="{onChange(e)}"><my-option ?selected="{{s}}">A</my-option></my-select>"#,
            // Non-checkbox/radio input with ?checked is outside rule 2.
            r#"<input type="text" ?checked="{{flag}}" @change="{onChange(e)}" />"#,
            r#"<input type=" checkbox " ?checked="{{flag}}" @change="{onChange(e)}" />"#,
        ];

        for template in clean_templates {
            let warnings = parse_warnings_with_webui_plugin(template);
            assert!(
                warnings.is_empty(),
                "expected no warnings for {template}, got: {warnings:?}"
            );
        }
    }

    #[test]
    fn ignores_registered_custom_elements_and_resets_select_state_across_components() {
        let mut parser =
            HtmlParser::with_plugin_options(Box::new(WebUIParserPlugin::new()), DomStrategy::Light);
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "custom-input",
                r#"<option ?selected="{{flag}}">A</option>"#,
                None,
                true,
            ))
            .unwrap();
        parser
            .parse(
                "index.html",
                r#"<custom-input value="{{q}}" @input="{onInput(e)}"></custom-input><select @change="{onChange(e)}"><custom-input></custom-input></select>"#,
            )
            .unwrap();

        assert!(
            parser.take_warnings().is_empty(),
            "registered custom elements and isolated component templates must stay warning-free"
        );
    }
}
