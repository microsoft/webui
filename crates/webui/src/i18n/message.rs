// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use super::catalog_error;
use crate::WebUIError;
use serde_json::{Map, Value};
use webui_protocol::i18n::{CardinalRules, MessageUse, MessageValue, MAX_COUNT};

const MAX_TEXT_BYTES: usize = 1024 * 1024;
const MAX_INSERTIONS: usize = 1024;
const MAX_FORMS: usize = 256;

pub(super) fn compile(site: &MessageUse, locale: &str, value: &Value) -> Result<Value, WebUIError> {
    let mut compiler = Compiler {
        site,
        locale,
        positional: None,
        used: 0,
    };
    let program = match value {
        Value::String(text) => compiler.text(text)?,
        Value::Object(forms) => compiler.plural(forms)?,
        _ => return Err(compiler.error("supply a string or a plural object with an `other` form")),
    };
    for (index, arg) in site.args.iter().enumerate() {
        if compiler.used & (1 << index) == 0 {
            let name = if arg.name.is_empty() {
                "the positional argument"
            } else {
                &arg.name
            };
            return Err(compiler.error(&format!("remove {name} or use it in the translation")));
        }
    }
    Ok(program)
}

struct Compiler<'a> {
    site: &'a MessageUse,
    locale: &'a str,
    positional: Option<&'a str>,
    used: u32,
}

impl<'a> Compiler<'a> {
    #[cold]
    #[inline(never)]
    fn error(&self, help: &str) -> WebUIError {
        catalog_error(self.locale, &self.site.key, help)
    }

    fn operand(&mut self, name: &'a str) -> Result<usize, WebUIError> {
        if name.is_empty()
            || !name
                .bytes()
                .enumerate()
                .all(|(i, b)| b.is_ascii_alphabetic() || b == b'_' || (i > 0 && b.is_ascii_digit()))
        {
            return Err(
                self.error("use a named placeholder like `{name}` or double literal braces")
            );
        }
        let index = if self.site.args.len() == 1 && self.site.args[0].name.is_empty() {
            if self.positional.is_some_and(|previous| previous != name) {
                return Err(self.error("supply each of the message's parameters by name"));
            }
            self.positional = Some(name);
            0
        } else {
            self.site
                .args
                .iter()
                .position(|arg| arg.name == name)
                .ok_or_else(|| {
                    self.error(&format!(
                        "supply the missing `{name}` argument in the template"
                    ))
                })?
        };
        self.used |= 1 << index;
        Ok(index)
    }

    fn text(&mut self, text: &'a str) -> Result<Value, WebUIError> {
        let mut parts = Vec::new();
        let mut literal = String::new();
        self.scan(text, |span, index| {
            literal.push_str(span);
            if let Some(index) = index {
                parts.push(Value::String(std::mem::take(&mut literal)));
                parts.push(Value::from(index));
            }
        })?;
        if parts.is_empty() {
            return Ok(Value::String(literal));
        }
        parts.push(Value::String(literal));
        Ok(Value::Array(parts))
    }

    // The same scanner validates discarded plural arms with a no-op sink.
    // Never expand repeated constants or allocate parts for those arms.
    fn scan(
        &mut self,
        text: &'a str,
        mut emit: impl FnMut(&str, Option<usize>),
    ) -> Result<(), WebUIError> {
        if text.len() > MAX_TEXT_BYTES {
            return Err(self.error("split the translation into smaller messages"));
        }
        let mut tail = text;
        let mut insertions = 0;
        let mut bytes = text.len();
        while let Some(at) = tail.find(['{', '}']) {
            let span = &tail[..at];
            tail = &tail[at..];
            if tail.starts_with("{{") || tail.starts_with("}}") {
                emit(span, None);
                emit(&tail[..1], None);
                tail = &tail[2..];
                continue;
            }
            let Some((name, rest)) = tail.strip_prefix('{').and_then(|s| s.split_once('}')) else {
                return Err(self.error("close each `{name}` placeholder or double literal braces"));
            };
            tail = rest;
            insertions += 1;
            if insertions > MAX_INSERTIONS {
                return Err(self.error("split the message; too many placeholder insertions"));
            }
            let index = self.operand(name)?;
            let value = match &self.site.args[index].value {
                MessageValue::Path(_) => {
                    emit(span, Some(index));
                    continue;
                }
                MessageValue::Number(value) => decimal_text(value),
                MessageValue::Text(value) => value.as_str(),
            };
            bytes = bytes.saturating_add(value.len());
            if bytes > MAX_TEXT_BYTES {
                return Err(self.error("split the expanded message into smaller messages"));
            }
            emit(span, None);
            emit(value, None);
        }
        emit(tail, None);
        Ok(())
    }

    fn plural(&mut self, forms: &'a Map<String, Value>) -> Result<Value, WebUIError> {
        if !forms.contains_key("other") || forms.len() > MAX_FORMS {
            return Err(self.error("provide an `other` plural form and at most 256 forms"));
        }
        let rules = CardinalRules::for_locale(self.locale)
            .ok_or_else(|| self.error("use a supported cardinal language for this translation"))?;
        let index = self.operand("count")?;
        let selected = match &self.site.args[index].value {
            MessageValue::Number(value) => {
                let count = safe_count(decimal_text(value))
                    .ok_or_else(|| self.error("use a nonnegative safe integer for `count`"))?;
                let exact = format!("={count}");
                Some(if forms.contains_key(&exact) {
                    exact
                } else {
                    let category = rules.select(count);
                    if forms.contains_key(category) {
                        category
                    } else {
                        "other"
                    }
                    .to_owned()
                })
            }
            MessageValue::Text(_) => {
                return Err(self.error("use a numeric `count`, not a quoted string"))
            }
            MessageValue::Path(_) => None,
        };
        let mut compiled = Map::new();
        let mut folded = None;
        for (name, value) in forms {
            if !valid_form(name) {
                return Err(self.error(&format!(
                    "replace `{name}` with a cardinal category or an exact form such as `=0`"
                )));
            }
            let text = value
                .as_str()
                .ok_or_else(|| self.error(&format!("provide text for the `{name}` plural form")))?;
            match selected.as_ref() {
                Some(branch) if name != branch => self.scan(text, |_, _| {})?,
                Some(_) => folded = Some(self.text(text)?),
                None => {
                    compiled.insert(name.clone(), self.text(text)?);
                }
            }
        }
        if selected.is_some() {
            return folded.ok_or_else(|| self.error("provide a fallback `other` plural form"));
        }
        compiled.insert("n".into(), Value::from(index));
        Ok(Value::Object(compiled))
    }
}

fn decimal_text(value: &str) -> &str {
    let text = if value.contains('.') {
        value.trim_end_matches('0').trim_end_matches('.')
    } else {
        value
    };
    if text == "-0" {
        "0"
    } else {
        text
    }
}

fn safe_count(s: &str) -> Option<u64> {
    s.parse::<u64>().ok().filter(|&count| count <= MAX_COUNT)
}

fn valid_form(name: &str) -> bool {
    matches!(name, "zero" | "one" | "two" | "few" | "many" | "other")
        || name.strip_prefix('=').is_some_and(|n| {
            n.bytes().all(|b| b.is_ascii_digit())
                && (n.len() == 1 || !n.starts_with('0'))
                && safe_count(n).is_some()
        })
}
