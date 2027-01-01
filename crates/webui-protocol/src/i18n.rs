// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! The application compiler assigns slots without knowing any translated text.
//! Names, literal values and argument types belong to the release contract;
//! the caller's lexical paths stay in the render program.

mod plural;
pub use plural::{cardinal, CardinalRules};

/// Bound temporary storage for formatting a message without a heap argument list.
pub const MAX_MESSAGE_ARGS: usize = 16;

/// Maximum operand insertions in one message or one plural branch.
pub const MAX_MESSAGE_INSERTIONS: usize = 1024;

/// Maximum cardinal and exact-count forms in one plural program.
pub const MAX_PLURAL_FORMS: usize = 256;

/// Largest integer that can be transported losslessly as a JavaScript number.
pub const MAX_COUNT: u64 = (1 << 53) - 1;

/// Whether a locale tag matches the portable `language[-Script][-REGION]` profile.
#[must_use]
pub fn valid_locale(locale: &str) -> bool {
    let alpha = |part: &str| part.bytes().all(|b| b.is_ascii_alphabetic());
    let mut parts = locale.split('-');
    if !parts
        .next()
        .is_some_and(|s| (2..=3).contains(&s.len()) && alpha(s))
    {
        return false;
    }
    let mut region = parts.next();
    if region.is_some_and(|s| s.len() == 4 && alpha(s)) {
        region = parts.next();
    }
    region.is_none_or(|s| {
        s.len() == 2 && alpha(s) || s.len() == 3 && s.bytes().all(|b| b.is_ascii_digit())
    }) && parts.next().is_none()
}

/// Dense index for the six cardinal categories, including fallback `other`.
#[must_use]
pub fn cardinal_index(name: &str) -> Option<usize> {
    match name {
        "zero" => Some(0),
        "one" => Some(1),
        "two" => Some(2),
        "few" => Some(3),
        "many" => Some(4),
        "other" => Some(5),
        _ => None,
    }
}

/// Parse a canonical exact-count plural branch such as `=0`.
#[must_use]
pub fn exact_form(name: &str) -> Option<u64> {
    let digits = name.strip_prefix('=')?;
    if digits.starts_with('+') || (digits.len() > 1 && digits.starts_with('0')) {
        return None;
    }
    digits
        .parse::<u64>()
        .ok()
        .filter(|&count| count <= MAX_COUNT)
}

#[cfg(test)]
mod validation_tests {
    use super::*;

    #[test]
    fn release_and_preparation_accept_only_portable_locale_tags() {
        for tag in ["en", "fil", "pt-PT", "es-419", "zh-Hant-TW", "sr-Latn"] {
            assert!(valid_locale(tag), "{tag}");
        }
        for tag in ["en_US", "en-", "zh-Hant-TW-u", "en-1234", "en-4a"] {
            assert!(!valid_locale(tag), "{tag}");
        }
    }

    #[test]
    fn cardinal_branches_require_canonical_safe_integer_counts() {
        for form in ["few", "other", "=0", "=9007199254740991"] {
            assert!(
                cardinal_index(form).is_some() || exact_form(form).is_some(),
                "{form}"
            );
        }
        for form in ["n", "=", "=01", "=-0", "=+1", "=1.5", "=9007199254740992"] {
            assert!(
                cardinal_index(form).is_none() && exact_form(form).is_none(),
                "{form}"
            );
        }
    }
}

/// Operand kinds shared by compiler IR and the decoded message arena.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MessageArgKind {
    /// Read from the enclosing component or repeat scope.
    Path,
    /// Quoted string literal.
    Text,
    /// Numeric literal, preserved in source form.
    Number,
}

#[cfg(feature = "compiler-ir")]
pub use compiler::*;

#[cfg(feature = "compiler-ir")]
mod compiler {
    /// One immutable message use before lowering to the compact protocol.
    #[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
    #[derive(Clone, Debug, Default, Eq, PartialEq, PartialOrd, Ord, Hash)]
    pub struct MessageUse {
        /// Literal key without the leading `@`.
        pub key: String,
        /// Arguments in canonical name order, or a single positional argument.
        pub args: Vec<MessageArg>,
        /// Index within this consumer's locale data, assigned before emission.
        #[cfg_attr(feature = "serde", serde(default))]
        pub slot: u32,
    }

    /// An operand and its optional explicit placeholder name.
    #[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
    #[derive(Clone, Debug, Eq, PartialEq, PartialOrd, Ord, Hash)]
    pub struct MessageArg {
        /// Empty only for the single positional form.
        pub name: String,
        /// Typed value; quotes distinguish a literal from a path.
        pub value: MessageValue,
    }

    /// Values accepted by the message marker grammar.
    #[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
    #[derive(Clone, Debug, Eq, PartialEq, PartialOrd, Ord, Hash)]
    pub enum MessageValue {
        /// Scoped state path.
        Path(String),
        /// Quoted literal, without delimiters.
        Text(String),
        /// Numeric literal, without loss of source precision.
        Number(String),
    }

    impl MessageUse {
        /// The state reads that participate in projection and dirty dispatch.
        pub fn paths(&self) -> impl Iterator<Item = &str> {
            self.args.iter().filter_map(|arg| match &arg.value {
                MessageValue::Path(path) => Some(path.as_str()),
                _ => None,
            })
        }

        /// Whether this use can be resolved once without any instance state.
        #[must_use]
        pub fn is_static(&self) -> bool {
            self.paths().next().is_none()
        }
    }

    /// A deterministic, language-neutral contract for a single consumer.
    #[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
    #[derive(Clone, Debug, Default, Eq, PartialEq)]
    pub struct MessageScope {
        /// Content identity of the ordered slots. Empty for an unused scope.
        pub id: String,
        /// Ordered uses, with path values erased so consumers can share a slot.
        pub messages: Vec<MessageUse>,
    }

    #[cfg(feature = "content-identity")]
    impl crate::WebUIProtocol {
        /// Assign server message slots after pruning client-only assets, before
        /// computing build identity. The release manifest uses the final build
        /// ID in place of the returned scope's content ID.
        ///
        /// # Errors
        ///
        /// Returns a validation error if the slot contract cannot be represented.
        pub fn assign_message_slots(&mut self) -> crate::Result<MessageScope> {
            use crate::web_ui_fragment::Fragment;

            let uses = self
                .fragments
                .values_mut()
                .flat_map(|record| &mut record.fragments)
                .filter_map(|fragment| match fragment.fragment.as_mut()? {
                    Fragment::Message(message) => Some(message.as_mut()),
                    _ => None,
                });
            MessageScope::assign(uses)
        }
    }

    #[cfg(feature = "content-identity")]
    impl MessageScope {
        /// Check an externally supplied client manifest against its slot identity.
        pub fn has_valid_id(&self) -> crate::Result<bool> {
            Ok(!self.messages.is_empty()
                && self.id == crate::content_identity::message_scope(&self.messages)?)
        }

        /// Assign dense slots in a stable order independent of graph traversal.
        /// The same substitution pattern can serve different state paths.
        pub fn assign<'a>(
            uses: impl IntoIterator<Item = &'a mut MessageUse>,
        ) -> crate::Result<Self> {
            use std::collections::BTreeMap;

            let mut slots: BTreeMap<MessageUse, Vec<&mut MessageUse>> = BTreeMap::new();
            for message in uses {
                let spec = MessageUse {
                    key: message.key.clone(),
                    args: message
                        .args
                        .iter()
                        .map(|arg| MessageArg {
                            name: arg.name.clone(),
                            value: match &arg.value {
                                MessageValue::Path(_) => MessageValue::Path(String::new()),
                                value => value.clone(),
                            },
                        })
                        .collect(),
                    slot: 0,
                };
                slots.entry(spec).or_default().push(message);
            }
            if slots.is_empty() {
                return Ok(Self::default());
            }
            let mut messages = Vec::with_capacity(slots.len());
            for (mut spec, consumers) in slots {
                let slot = u32::try_from(messages.len()).map_err(|_| {
                    crate::ProtocolError::Validation("too many message slots in one scope".into())
                })?;
                spec.slot = slot;
                for site in consumers {
                    site.slot = slot;
                }
                messages.push(spec);
            }
            Ok(Self {
                id: crate::content_identity::message_scope(&messages)?,
                messages,
            })
        }
    }

    #[cfg(all(test, feature = "content-identity"))]
    mod tests {
        use super::*;

        #[test]
        fn slot_contract_ignores_path_spelling_and_traversal_order_but_not_literals(
        ) -> crate::Result<()> {
            let site = |value| MessageUse {
                key: "title".into(),
                args: vec![MessageArg {
                    name: String::new(),
                    value,
                }],
                slot: 0,
            };
            let mut sites = [
                site(MessageValue::Path("item.label".into())),
                site(MessageValue::Text("label".into())),
                site(MessageValue::Path("label".into())),
            ];
            let scope = MessageScope::assign(&mut sites)?;
            assert_eq!(scope.messages.len(), 2);
            assert_eq!(sites[0].slot, sites[2].slot);
            assert_ne!(sites[0].slot, sites[1].slot);
            assert!(sites[1].is_static());
            assert_eq!(sites[0].paths().next(), Some("item.label"));
            assert!(scope.has_valid_id()?);
            sites.reverse();
            assert_eq!(scope, MessageScope::assign(&mut sites)?);
            sites[1].args[0].value = MessageValue::Text("different".into());
            assert_ne!(scope.id, MessageScope::assign(&mut sites)?.id);
            Ok(())
        }
    }
}
