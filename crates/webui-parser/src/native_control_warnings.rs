// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Non-fatal build-time warnings for native HTML form-control attribute
//! bindings that silently fail on dirty live controls or use invalid HTML
//! attributes.

use std::borrow::Cow;

use crate::html::{Attr, Element};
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

fn classify_input_type(value: Option<&str>) -> InputTypeKind {
    let Some(raw) = value else {
        return InputTypeKind::Editable;
    };
    if HtmlParser::contains_handlebars(raw) {
        return InputTypeKind::NonEditableOrDynamic;
    }
    let decoded: Cow<'_, str> = if raw.contains('&') {
        html_escape::decode_html_entities(raw)
    } else {
        Cow::Borrowed(raw)
    };
    // HTML input `type` keywords match ASCII case-insensitively without trimming;
    // padded values such as `" file "` are invalid and default to editable `text`.
    let kind: &str = decoded.as_ref();
    if kind.eq_ignore_ascii_case("checkbox") || kind.eq_ignore_ascii_case("radio") {
        InputTypeKind::CheckboxOrRadio
    } else if kind.eq_ignore_ascii_case("hidden")
        || kind.eq_ignore_ascii_case("file")
        || kind.eq_ignore_ascii_case("button")
        || kind.eq_ignore_ascii_case("submit")
        || kind.eq_ignore_ascii_case("reset")
        || kind.eq_ignore_ascii_case("image")
    {
        InputTypeKind::NonEditableOrDynamic
    } else {
        InputTypeKind::Editable
    }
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
        match control {
            NativeControlTag::Input => self.check_input_control(element),
            NativeControlTag::Select => {
                let interactive = self.check_select_control(element);
                if !element.self_closing() && interactive != self.in_interactive_select {
                    ops.push(ParseOp::RestoreInteractiveSelect(
                        self.in_interactive_select,
                    ));
                    self.in_interactive_select = interactive;
                }
            }
            NativeControlTag::Option => self.check_option_control(element),
            NativeControlTag::Textarea => self.check_textarea_control(element),
        }
    }

    fn check_input_control(&mut self, element: &Element<'_>) {
        let mut has_event = false;
        let mut input_type = InputTypeKind::Omitted;
        let mut value_binding: Option<(Attr<'_>, &str)> = None;
        let mut checked_binding: Option<(Attr<'_>, &str)> = None;

        for attr in element.attrs() {
            if is_interactive_control_event(&attr) {
                has_event = true;
            } else if attr.name.eq_ignore_ascii_case("type") {
                if input_type == InputTypeKind::Omitted {
                    input_type = classify_input_type(attr.value);
                } else if attr.value.is_some_and(Self::contains_handlebars) {
                    input_type = InputTypeKind::NonEditableOrDynamic;
                }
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
            return;
        }

        match input_type {
            InputTypeKind::Omitted | InputTypeKind::Editable => {
                if let Some((attr, expr)) = value_binding {
                    self.warnings.push(input_value_warning(
                        &self.current_fragment_id,
                        element,
                        &attr,
                        expr,
                    ));
                }
            }
            InputTypeKind::CheckboxOrRadio => {
                if let Some((attr, expr)) = checked_binding {
                    self.warnings.push(input_checked_warning(
                        &self.current_fragment_id,
                        element,
                        &attr,
                        expr,
                    ));
                }
            }
            InputTypeKind::NonEditableOrDynamic => {}
        }
    }

    fn check_select_control(&mut self, element: &Element<'_>) -> bool {
        let mut is_interactive = false;
        let mut value_binding: Option<(Attr<'_>, &str)> = None;

        for attr in element.attrs() {
            if is_interactive_control_event(&attr) {
                is_interactive = true;
            } else if attr.name.eq_ignore_ascii_case("value") && value_binding.is_none() {
                if let Some(expr) = extract_pure_binding(attr.value) {
                    value_binding = Some((attr, expr));
                }
            }
        }

        if let Some((attr, expr)) = value_binding {
            self.warnings.push(select_value_warning(
                &self.current_fragment_id,
                element,
                &attr,
                expr,
            ));
        }

        is_interactive
    }

    fn check_option_control(&mut self, element: &Element<'_>) {
        if !self.in_interactive_select {
            return;
        }
        for attr in element.attrs() {
            if attr
                .name
                .strip_prefix('?')
                .is_some_and(|name| name.eq_ignore_ascii_case("selected"))
            {
                if let Some(expr) = extract_pure_binding(attr.value) {
                    self.warnings.push(option_selected_warning(
                        &self.current_fragment_id,
                        element,
                        &attr,
                        expr,
                    ));
                }
                break;
            }
        }
    }

    fn check_textarea_control(&mut self, element: &Element<'_>) {
        for attr in element.attrs() {
            if attr.name.eq_ignore_ascii_case("value") {
                if let Some(expr) = extract_pure_binding(attr.value) {
                    self.warnings.push(textarea_value_warning(
                        &self.current_fragment_id,
                        element,
                        &attr,
                        expr,
                    ));
                }
                break;
            }
        }
    }
}

#[cold]
#[inline(never)]
fn native_control_warning(
    owner: &str,
    element: &Element<'_>,
    attr: &Attr<'_>,
    title: &'static str,
    help: String,
) -> Diagnostic {
    let diag = Diagnostic::warning(title)
        .code(codes::NATIVE_CONTROL_ATTRIBUTE)
        .at_offset(element.source(), element.start + attr.raw_range.start)
        .element(element.name())
        .snippet(attr.raw)
        .help(help);
    if owner.is_empty() {
        diag
    } else {
        diag.component(owner)
    }
}

#[cold]
#[inline(never)]
fn input_value_warning(
    owner: &str,
    element: &Element<'_>,
    attr: &Attr<'_>,
    expr: &str,
) -> Diagnostic {
    native_control_warning(
        owner,
        element,
        attr,
        "value attribute on interactive <input> updates defaultValue, not live value",
        format!(
            "use :value=\"{{{{{expr}}}}}\" to update the live value after user edits, or keep an uncontrolled input and read/clear it with FormData and form.reset()"
        ),
    )
}

#[cold]
#[inline(never)]
fn input_checked_warning(
    owner: &str,
    element: &Element<'_>,
    attr: &Attr<'_>,
    expr: &str,
) -> Diagnostic {
    native_control_warning(
        owner,
        element,
        attr,
        "?checked attribute on interactive <input> updates defaultChecked, not live checked state",
        format!(
            "use :checked=\"{{{{{expr}}}}}\" to update the live checked property after user interaction"
        ),
    )
}

#[cold]
#[inline(never)]
fn option_selected_warning(
    owner: &str,
    element: &Element<'_>,
    attr: &Attr<'_>,
    expr: &str,
) -> Diagnostic {
    native_control_warning(
        owner,
        element,
        attr,
        "?selected attribute on <option> inside interactive <select> updates defaultSelected, not live selection",
        format!(
            "use :selected=\"{{{{{expr}}}}}\" on <option> to update live selection after user changes"
        ),
    )
}

#[cold]
#[inline(never)]
fn textarea_value_warning(
    owner: &str,
    element: &Element<'_>,
    attr: &Attr<'_>,
    expr: &str,
) -> Diagnostic {
    native_control_warning(
        owner,
        element,
        attr,
        "value is not a valid HTML attribute on <textarea>",
        format!(
            "use <textarea :value=\"{{{{{expr}}}}}\"></textarea> for a live value binding, or <textarea>{{{{{expr}}}}}</textarea> for an HTML default"
        ),
    )
}

#[cold]
#[inline(never)]
fn select_value_warning(
    owner: &str,
    element: &Element<'_>,
    attr: &Attr<'_>,
    expr: &str,
) -> Diagnostic {
    native_control_warning(
        owner,
        element,
        attr,
        "value is not a valid HTML attribute on <select>",
        format!(
            "remove value from <select> and bind :selected=\"{{{{option == {expr}}}}}\" on each <option> instead"
        ),
    )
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
        let mut parser =
            HtmlParser::with_plugin_options(Box::new(WebUIParserPlugin::new()), DomStrategy::Light);
        parser
            .component_registry_mut()
            .register_component(ComponentRegistration::new(
                "search-box",
                "<form>\n  <input type=\"text\" value=\"{{query}}\" @input=\"{onInput(e)}\" />\n</form>",
                None,
                true,
            ))
            .unwrap();
        parser
            .parse("index.html", "<search-box></search-box>")
            .unwrap();

        let warnings = parser.take_warnings();
        assert_eq!(warnings.len(), 1, "warnings: {warnings:?}");
        assert_eq!(
            warnings[0].error_code(),
            Some(codes::NATIVE_CONTROL_ATTRIBUTE)
        );
        assert_eq!(warnings[0].component_name(), Some("search-box"));
        assert_eq!(warnings[0].position_line_column(), Some((2, 22)));
        assert_eq!(warnings[0].snippet_text(), Some(r#"value="{{query}}""#));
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
