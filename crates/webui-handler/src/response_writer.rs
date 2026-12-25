// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/// Append one quoted HTML attribute to an existing string allocation.
#[doc(hidden)]
#[inline]
pub fn append_attribute_to_string(output: &mut String, name: &str, value: &str) {
    output.push(' ');
    output.push_str(name);
    output.push_str("=\"");
    output.push_str(value);
    output.push('"');
}

/// Append one boolean HTML attribute to an existing string allocation.
#[doc(hidden)]
#[inline]
pub fn append_boolean_attribute_to_string(output: &mut String, name: &str) {
    output.push(' ');
    output.push_str(name);
}

/// Append one quoted HTML attribute to an existing byte allocation.
#[doc(hidden)]
#[inline]
pub fn append_attribute_to_bytes(output: &mut Vec<u8>, name: &str, value: &str) {
    output.push(b' ');
    output.extend_from_slice(name.as_bytes());
    output.extend_from_slice(b"=\"");
    output.extend_from_slice(value.as_bytes());
    output.push(b'"');
}

/// Append one boolean HTML attribute to an existing byte allocation.
#[doc(hidden)]
#[inline]
pub fn append_boolean_attribute_to_bytes(output: &mut Vec<u8>, name: &str) {
    output.push(b' ');
    output.extend_from_slice(name.as_bytes());
}

/// Append a compiler-owned style link with an already-selected asset prefix.
#[doc(hidden)]
#[inline]
pub fn append_component_style_link_to_string(
    output: &mut String,
    base: Option<&str>,
    href: &str,
    resource: &str,
) {
    output.push_str("<link rel=\"stylesheet\" href=\"");
    if let Some(base) = base {
        crate::append_escaped_to_string(output, base);
    }
    crate::append_escaped_to_string(output, href);
    output.push_str("\" data-webui-resource=\"");
    crate::append_escaped_to_string(output, resource);
    output.push_str("\" data-webui-strategy=\"link\">");
}

/// Generate optimized HTML emission methods for a string-backed `ResponseWriter`.
#[doc(hidden)]
#[macro_export]
macro_rules! string_response_writer_methods {
    ($field:ident) => {
        #[inline]
        fn reserve(&mut self, additional: usize) {
            self.$field.reserve(additional);
        }

        #[inline]
        fn write_escaped(&mut self, content: &str) -> $crate::Result<()> {
            $crate::append_escaped_to_string(&mut self.$field, content);
            Ok(())
        }

        #[inline]
        fn write_escaped_attribute(&mut self, name: &str, value: &str) -> $crate::Result<()> {
            self.$field.reserve(name.len() + value.len() + 4);
            self.$field.push(' ');
            self.$field.push_str(name);
            self.$field.push_str("=\"");
            $crate::append_escaped_to_string(&mut self.$field, value);
            self.$field.push('"');
            Ok(())
        }

        #[inline]
        fn write_attribute(&mut self, name: &str, value: &str) -> $crate::Result<()> {
            self.$field.reserve(name.len() + value.len() + 4);
            self.$field.push(' ');
            self.$field.push_str(name);
            self.$field.push_str("=\"");
            self.$field.push_str(value);
            self.$field.push('"');
            Ok(())
        }

        #[inline]
        fn write_prefixed_escaped_attribute(
            &mut self,
            prefix: &str,
            value: &str,
        ) -> $crate::Result<()> {
            self.$field.reserve(prefix.len() + value.len() + 1);
            self.$field.push_str(prefix);
            $crate::append_escaped_to_string(&mut self.$field, value);
            self.$field.push('"');
            Ok(())
        }

        #[inline]
        fn write_prefixed_attribute(&mut self, prefix: &str, value: &str) -> $crate::Result<()> {
            self.$field.reserve(prefix.len() + value.len() + 1);
            self.$field.push_str(prefix);
            self.$field.push_str(value);
            self.$field.push('"');
            Ok(())
        }

        #[inline]
        fn write_boolean_attribute(&mut self, name: &str) -> $crate::Result<()> {
            self.$field.push(' ');
            self.$field.push_str(name);
            Ok(())
        }

        #[inline]
        fn write_component_style_link(
            &mut self,
            base: Option<&str>,
            href: &str,
            resource: &str,
        ) -> $crate::Result<()> {
            $crate::append_component_style_link_to_string(&mut self.$field, base, href, resource);
            Ok(())
        }

        #[inline]
        fn as_string_mut(&mut self) -> Option<&mut String> {
            Some(&mut self.$field)
        }
    };
}

/// Generate optimized HTML emission methods for a byte-backed `ResponseWriter`.
#[doc(hidden)]
#[macro_export]
macro_rules! bytes_response_writer_methods {
    ($field:ident) => {
        #[inline]
        fn reserve(&mut self, additional: usize) {
            self.$field.reserve(additional);
        }

        #[inline]
        fn write_u64(&mut self, value: u64) -> $crate::Result<()> {
            let mut buf = [0u8; 20];
            self.$field
                .extend_from_slice($crate::aot_runtime::format_u64_bytes(value, &mut buf));
            Ok(())
        }

        #[inline]
        fn write_i64(&mut self, value: i64) -> $crate::Result<()> {
            let mut buf = [0u8; 21];
            self.$field
                .extend_from_slice($crate::aot_runtime::format_i64_bytes(value, &mut buf));
            Ok(())
        }

        #[inline]
        fn write_escaped(&mut self, content: &str) -> $crate::Result<()> {
            $crate::append_escaped_to_bytes(&mut self.$field, content);
            Ok(())
        }

        #[inline]
        fn write_escaped_attribute(&mut self, name: &str, value: &str) -> $crate::Result<()> {
            self.$field.reserve(name.len() + value.len() + 4);
            self.$field.push(b' ');
            self.$field.extend_from_slice(name.as_bytes());
            self.$field.extend_from_slice(b"=\"");
            $crate::append_escaped_to_bytes(&mut self.$field, value);
            self.$field.push(b'"');
            Ok(())
        }

        #[inline]
        fn write_attribute(&mut self, name: &str, value: &str) -> $crate::Result<()> {
            self.$field.reserve(name.len() + value.len() + 4);
            self.$field.push(b' ');
            self.$field.extend_from_slice(name.as_bytes());
            self.$field.extend_from_slice(b"=\"");
            self.$field.extend_from_slice(value.as_bytes());
            self.$field.push(b'"');
            Ok(())
        }

        #[inline]
        fn write_prefixed_escaped_attribute(
            &mut self,
            prefix: &str,
            value: &str,
        ) -> $crate::Result<()> {
            self.$field.reserve(prefix.len() + value.len() + 1);
            self.$field.extend_from_slice(prefix.as_bytes());
            $crate::append_escaped_to_bytes(&mut self.$field, value);
            self.$field.push(b'"');
            Ok(())
        }

        #[inline]
        fn write_prefixed_attribute(&mut self, prefix: &str, value: &str) -> $crate::Result<()> {
            self.$field.reserve(prefix.len() + value.len() + 1);
            self.$field.extend_from_slice(prefix.as_bytes());
            self.$field.extend_from_slice(value.as_bytes());
            self.$field.push(b'"');
            Ok(())
        }

        #[inline]
        fn write_raw_utf8_bytes(&mut self, bytes: &[u8]) -> Option<$crate::Result<()>> {
            self.$field.extend_from_slice(bytes);
            Some(Ok(()))
        }

        #[inline]
        fn as_byte_buf_mut(&mut self) -> Option<&mut Vec<u8>> {
            Some(&mut self.$field)
        }

        #[inline]
        fn write_boolean_attribute(&mut self, name: &str) -> $crate::Result<()> {
            self.$field.push(b' ');
            self.$field.extend_from_slice(name.as_bytes());
            Ok(())
        }

        #[inline]
        fn write_component_style_link(
            &mut self,
            base: Option<&str>,
            href: &str,
            resource: &str,
        ) -> $crate::Result<()> {
            let output = &mut self.$field;
            output.extend_from_slice(b"<link rel=\"stylesheet\" href=\"");
            if let Some(base) = base {
                $crate::append_escaped_to_bytes(output, base);
            }
            $crate::append_escaped_to_bytes(output, href);
            output.extend_from_slice(b"\" data-webui-resource=\"");
            $crate::append_escaped_to_bytes(output, resource);
            output.extend_from_slice(b"\" data-webui-strategy=\"link\">");
            Ok(())
        }
    };
}

/// Define a private string-backed writer with local, inlinable methods.
#[doc(hidden)]
#[macro_export]
macro_rules! define_string_response_writer {
    ($name:ident, $field:ident) => {
        struct $name {
            $field: String,
        }

        impl $name {
            fn with_capacity(capacity: usize) -> Self {
                Self {
                    $field: String::with_capacity(capacity),
                }
            }
        }

        impl $crate::ResponseWriter for $name {
            fn write(&mut self, content: &str) -> $crate::Result<()> {
                self.$field.push_str(content);
                Ok(())
            }

            $crate::string_response_writer_methods!($field);

            fn end(&mut self) -> $crate::Result<()> {
                Ok(())
            }
        }
    };
}

/// Define a private byte-backed writer with local, inlinable methods.
#[doc(hidden)]
#[macro_export]
macro_rules! define_bytes_response_writer {
    ($name:ident, $field:ident) => {
        struct $name {
            $field: Vec<u8>,
        }

        impl $name {
            fn with_capacity(capacity: usize) -> Self {
                Self {
                    $field: Vec::with_capacity(capacity),
                }
            }
        }

        impl $crate::ResponseWriter for $name {
            fn write(&mut self, content: &str) -> $crate::Result<()> {
                self.$field.extend_from_slice(content.as_bytes());
                Ok(())
            }

            $crate::bytes_response_writer_methods!($field);

            fn end(&mut self) -> $crate::Result<()> {
                Ok(())
            }
        }
    };
}

#[cfg(test)]
mod tests {
    use crate::{HandlerError, ResponseWriter, Result};

    crate::define_string_response_writer!(StringWriter, output);
    crate::define_bytes_response_writer!(BytesWriter, output);

    struct DefaultWriter(String);

    impl ResponseWriter for DefaultWriter {
        fn write(&mut self, content: &str) -> Result<()> {
            self.0.push_str(content);
            Ok(())
        }

        fn end(&mut self) -> Result<()> {
            Ok(())
        }
    }

    #[test]
    fn buffered_escaped_writes_match_default_methods() -> Result<()> {
        let ascii: String = (0..=127).map(char::from).collect();
        let mut default = DefaultWriter(String::new());
        let mut text = StringWriter::with_capacity(1024);
        let mut bytes = BytesWriter::with_capacity(1024);
        for value in ["", "plain", "&<>\"'/", "&amp;", "é水🙂/", &ascii] {
            for writer in [
                &mut default as &mut dyn ResponseWriter,
                &mut text,
                &mut bytes,
            ] {
                writer.write_escaped(value)?;
                writer.write_escaped_attribute("data-value", value)?;
            }
        }
        assert_eq!(text.output, default.0);
        assert_eq!(bytes.output, default.0.as_bytes());
        Ok(())
    }

    #[test]
    fn fast_writer_methods_match_default_impls() -> Result<()> {
        let mut default = DefaultWriter(String::new());
        let mut text = StringWriter::with_capacity(64);
        let mut bytes = BytesWriter::with_capacity(64);
        let mut sink_str = String::new();
        let mut sink_bytes = Vec::new();
        {
            let mut str_sink = crate::aot_runtime::StringSink(&mut sink_str);
            let mut byte_sink = crate::aot_runtime::BytesSink(&mut sink_bytes);
            for writer in [
                &mut default as &mut dyn ResponseWriter,
                &mut text,
                &mut bytes,
                &mut str_sink,
                &mut byte_sink,
            ] {
                writer.reserve(256);
                for u in [0u64, 9, 10, 99, 100, u64::MAX] {
                    writer.write_u64(u)?;
                    writer.write(",")?;
                }
                for i in [i64::MIN, -100, -1, 0, 42, i64::MAX] {
                    writer.write_i64(i)?;
                    writer.write(",")?;
                }
                writer.write_prefixed_escaped_attribute(" href=\"", "/tasks/1&2\"<x>'")?;
                writer.write_prefixed_attribute(" data-n=\"", "12345")?;
            }
        }
        assert_eq!(text.output, default.0);
        assert_eq!(bytes.output, default.0.as_bytes());
        assert_eq!(sink_str, default.0);
        assert_eq!(sink_bytes, default.0.as_bytes());
        assert!(sink_bytes.capacity() >= 256);
        Ok(())
    }

    #[test]
    fn buffered_component_style_links_match_default_emission() -> Result<()> {
        let mut default = DefaultWriter(String::new());
        let mut text = StringWriter::with_capacity(256);
        let mut bytes = BytesWriter::with_capacity(256);
        for (base, href, resource) in [
            (None, "/card.css", "card"),
            (Some("/static/"), "card.css", "chunk&\""),
            (Some("https://cdn.example/é/"), "カード.css?v=1&x=2", "card"),
        ] {
            for writer in [
                &mut default as &mut dyn ResponseWriter,
                &mut text,
                &mut bytes,
            ] {
                writer.write_component_style_link(base, href, resource)?;
            }
        }
        assert_eq!(text.output, default.0);
        assert_eq!(bytes.output, default.0.as_bytes());
        assert!(default.0.contains(
            "href=\"&#x2F;static&#x2F;card.css\" data-webui-resource=\"chunk&amp;&quot;\""
        ));
        Ok(())
    }

    #[test]
    fn default_escaped_methods_preserve_writer_errors() {
        struct Disconnected;
        impl ResponseWriter for Disconnected {
            fn write(&mut self, _content: &str) -> Result<()> {
                Err(HandlerError::ClientDisconnected)
            }

            fn end(&mut self) -> Result<()> {
                Ok(())
            }
        }

        assert!(matches!(
            Disconnected.write_escaped("untrusted <text>"),
            Err(HandlerError::ClientDisconnected)
        ));
        assert!(matches!(
            Disconnected.write_escaped_attribute("title", "untrusted <text>"),
            Err(HandlerError::ClientDisconnected)
        ));
        assert!(matches!(
            Disconnected.write_component_style_link(Some("/static/"), "card.css", "card"),
            Err(HandlerError::ClientDisconnected)
        ));
    }
}
