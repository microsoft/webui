// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Flat contiguous UTF-8 string pool (`Box<str>` + `Box<[u32]>`).
//!
//! Eliminates tens of thousands of per-string heap allocations in runtime hosts
//! (`handler.wasm`, FFI, Node, native Rust). `StrId(0)` is always the implicit
//! empty string `""` (zero bytes in the UTF-8 blob).

#[cfg(feature = "compiler-ir")]
use std::collections::HashMap;

#[cfg(feature = "compiler-ir")]
use super::varint::write_varint;
use super::varint::{read_bytes, read_varint, WupError};

/// Index into a [`StringPool`]. `StrId(0)` always resolves to `""`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StrId(pub u32);

impl StrId {
    /// Reserved sentinel for the empty string `""`.
    pub const EMPTY: Self = Self(0);

    #[inline]
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

/// Contiguous immutable string pool backed by exactly two heap allocations:
/// one single UTF-8 `Box<str>` blob and one `Box<[u32]>` offset table.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct StringPool {
    blob: Box<str>,
    /// Length is `string_count + 1` (empty when `string_count == 0`).
    /// `StrId(i)` (for `i >= 1`) spans `offsets[i - 1]..offsets[i]`.
    offsets: Box<[u32]>,
}

impl StringPool {
    /// Number of non-empty interned strings (`StrId(1)..=StrId(len)`).
    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        self.offsets.len().saturating_sub(1)
    }

    /// Whether the pool contains no non-empty strings.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Total UTF-8 payload byte size of the contiguous blob.
    #[inline]
    #[must_use]
    pub fn blob_len(&self) -> usize {
        self.blob.len()
    }

    /// Validate that `id` is either [`StrId::EMPTY`] or a valid pool entry.
    #[inline]
    #[must_use]
    pub fn contains(&self, id: StrId) -> bool {
        (id.0 as usize) <= self.len()
    }

    /// Resolve a validated [`StrId`] in O(1) without allocating.
    /// Returns `""` for `StrId::EMPTY` or an out-of-range ID.
    #[inline]
    #[must_use]
    pub fn get(&self, id: StrId) -> &str {
        if id.0 == 0 {
            return "";
        }
        let idx = (id.0 - 1) as usize;
        let Some(end_idx) = idx.checked_add(2) else {
            return "";
        };
        let Some(&[start, end]) = self.offsets.get(idx..end_idx) else {
            return "";
        };
        self.blob.get(start as usize..end as usize).unwrap_or("")
    }

    /// Encode this pool into `buf`: `[count][blob_len][blob_bytes][lens...]`.
    #[cfg(feature = "compiler-ir")]
    pub(crate) fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WupError> {
        let count = u32::try_from(self.len()).map_err(|_| WupError::VarintOverflow)?;
        let blob_len = u32::try_from(self.blob.len()).map_err(|_| WupError::VarintOverflow)?;
        write_varint(count, buf);
        write_varint(blob_len, buf);
        buf.extend_from_slice(self.blob.as_bytes());
        for pair in self.offsets.windows(2) {
            write_varint(pair[1] - pair[0], buf);
        }
        Ok(())
    }

    /// Decode and validate a string pool in a single SIMD UTF-8 pass plus O(1)
    /// per-offset UTF-8 char-boundary checks.
    pub(crate) fn decode(input: &mut &[u8]) -> Result<Self, WupError> {
        let count = read_varint(input)? as usize;
        let blob_len = read_varint(input)? as usize;
        let blob_bytes = read_bytes(input, blob_len)?;
        let blob_str = std::str::from_utf8(blob_bytes).map_err(|_| WupError::InvalidUtf8)?;
        if count == 0 {
            if blob_len != 0 {
                return Err(WupError::InvalidStructure);
            }
            return Ok(Self::default());
        }
        // Every non-empty length varint consumes at least 1 byte on the wire.
        if count > input.len() {
            return Err(WupError::UnexpectedEof);
        }
        let mut offsets = Vec::with_capacity(count + 1);
        offsets.push(0u32);
        let mut cursor = 0u32;
        for _ in 0..count {
            let len = read_varint(input)?;
            if len == 0 {
                return Err(WupError::InvalidStructure);
            }
            cursor = cursor.checked_add(len).ok_or(WupError::VarintOverflow)?;
            let pos = cursor as usize;
            if pos > blob_len || !blob_str.is_char_boundary(pos) {
                return Err(WupError::InvalidCharBoundary);
            }
            offsets.push(cursor);
        }
        if (cursor as usize) != blob_len {
            return Err(WupError::InvalidStructure);
        }
        Ok(Self {
            blob: blob_str.into(),
            offsets: offsets.into_boxed_slice(),
        })
    }
}

/// Frequency-tiered lexicographic string pool builder (build-time only).
///
/// Assigns IDs deterministically:
/// - `StrId(0)` = `""` (implicit).
/// - `StrId(1..=K)` = raw attribute names requiring a camelCase prop-name override
///   (so runtime `prop_name()` is a single branch + O(1) index).
/// - `StrId(K+1..=127)` = hottest remaining strings sorted lexicographically
///   (1-byte LEB128 varints + adjacent LZ77 clustering for gzip/brotli).
/// - `StrId(128..=16_383)` = next frequency tier sorted lexicographically
///   (2-byte varints + adjacent LZ77 clustering).
/// - `StrId(16_384..)` = tail sorted lexicographically.
#[cfg(feature = "compiler-ir")]
#[derive(Default)]
pub(crate) struct StringPoolBuilder {
    counts: HashMap<String, u32>,
    /// Raw attribute name -> camelCase prop name (only entries where raw != camel).
    prop_overrides: HashMap<String, String>,
}

#[cfg(feature = "compiler-ir")]
pub(crate) type BuiltStringPool = (StringPool, HashMap<String, StrId>, Box<[StrId]>);

#[cfg(feature = "compiler-ir")]
impl StringPoolBuilder {
    /// Record one occurrence of `value` for frequency accounting.
    pub(crate) fn count(&mut self, value: &str) {
        if value.is_empty() {
            return;
        }
        if let Some(entry) = self.counts.get_mut(value) {
            *entry = entry.saturating_add(1);
        } else {
            self.counts.insert(value.to_owned(), 1);
        }
    }

    /// Record a raw attribute name whose camelCase prop name differs.
    pub(crate) fn register_prop_override(&mut self, raw: &str, camel: String) {
        if raw.is_empty() || raw == camel {
            self.count(raw);
            return;
        }
        self.count(raw);
        self.count(&camel);
        self.prop_overrides.entry(raw.to_owned()).or_insert(camel);
    }

    /// Finalize into a [`StringPool`], a lookup table `string -> StrId`, and the
    /// `prop_name_overrides` slice indexed by `StrId(1..=K)`.
    pub(crate) fn finish(self) -> Result<BuiltStringPool, WupError> {
        let mut override_keys: Vec<String> = self.prop_overrides.keys().cloned().collect();
        override_keys.sort_unstable();

        let mut remaining: Vec<(String, u32)> = self
            .counts
            .into_iter()
            .filter(|(s, _)| !self.prop_overrides.contains_key(s))
            .collect();
        // Sort by descending frequency, breaking ties lexicographically for determinism.
        remaining.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

        let tier1_cap = 127usize.saturating_sub(override_keys.len());
        let tier1_end = remaining.len().min(tier1_cap);
        let tier2_end = remaining
            .len()
            .min(16_383usize.saturating_sub(override_keys.len()));

        // Lexicographically sort inside each varint-width tier for gzip/brotli LZ77 locality.
        remaining[..tier1_end].sort_unstable_by(|a, b| a.0.cmp(&b.0));
        if tier2_end > tier1_end {
            remaining[tier1_end..tier2_end].sort_unstable_by(|a, b| a.0.cmp(&b.0));
        }
        if remaining.len() > tier2_end {
            remaining[tier2_end..].sort_unstable_by(|a, b| a.0.cmp(&b.0));
        }

        let total_strings = override_keys.len() + remaining.len();
        if total_strings == 0 {
            return Ok((StringPool::default(), HashMap::new(), Box::default()));
        }

        let total_bytes: usize = override_keys
            .iter()
            .map(String::len)
            .chain(remaining.iter().map(|(s, _)| s.len()))
            .sum();
        let _ = u32::try_from(total_bytes).map_err(|_| WupError::VarintOverflow)?;

        let mut blob = String::with_capacity(total_bytes);
        let mut offsets = Vec::with_capacity(total_strings + 1);
        offsets.push(0u32);
        let mut ids = HashMap::with_capacity(total_strings);

        for s in override_keys
            .iter()
            .cloned()
            .chain(remaining.into_iter().map(|(s, _)| s))
        {
            let id = StrId(u32::try_from(offsets.len()).map_err(|_| WupError::VarintOverflow)?);
            blob.push_str(&s);
            let end = u32::try_from(blob.len()).map_err(|_| WupError::VarintOverflow)?;
            offsets.push(end);
            ids.insert(s, id);
        }

        let mut prop_override_ids = Vec::with_capacity(override_keys.len());
        for raw in &override_keys {
            let camel = self
                .prop_overrides
                .get(raw)
                .map_or(raw.as_str(), String::as_str);
            let target = ids.get(camel).copied().unwrap_or(StrId::EMPTY);
            prop_override_ids.push(target);
        }

        Ok((
            StringPool {
                blob: blob.into_boxed_str(),
                offsets: offsets.into_boxed_slice(),
            },
            ids,
            prop_override_ids.into_boxed_slice(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn get_handles_empty_and_extreme_out_of_range_ids_without_overflow() {
        let pool = StringPool::default();
        assert_eq!(pool.get(StrId::EMPTY), "");
        assert_eq!(pool.get(StrId(1)), "");
        assert_eq!(pool.get(StrId(u32::MAX)), "");
        assert_eq!(pool.get(StrId(u32::MAX - 1)), "");
    }
}
