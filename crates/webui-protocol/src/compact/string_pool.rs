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

// Never allocate more than four bytes of string data per literal byte on the wire.
const MAX_POOL_EXPANSION: usize = 4;

// Shorter matches save little after transfer compression and turn a bulk copy
// into thousands of small copies on cold loads.
#[cfg(feature = "compiler-ir")]
const MIN_SHARED_PREFIX: usize = 16;
#[cfg(feature = "compiler-ir")]
const MIN_POOL_STRINGS: u32 = 256;

#[cfg(feature = "compiler-ir")]
struct SharedPrefixes {
    entries: Vec<(u32, u32)>,
    bytes: u32,
}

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

    #[cfg(feature = "compiler-ir")]
    pub(crate) fn encode(&self, buf: &mut Vec<u8>) -> Result<(), WupError> {
        let count = u32::try_from(self.len()).map_err(|_| WupError::VarintOverflow)?;
        let blob_len = u32::try_from(self.blob.len()).map_err(|_| WupError::VarintOverflow)?;
        write_varint(count, buf);
        if count >= MIN_POOL_STRINGS {
            let SharedPrefixes {
                entries: prefixes,
                bytes: shared,
            } = self.shared_prefixes()?;
            // Require at least 10% gross savings before adding a patch table.
            let literal_len = blob_len - shared;
            if shared > blob_len / 10
                && (literal_len as usize).saturating_mul(MAX_POOL_EXPANSION) >= self.blob.len()
            {
                write_varint(0, buf);
                write_varint(blob_len, buf);
                write_varint(literal_len, buf);
                let bytes = self.blob.as_bytes();
                let mut start = 0;
                for &(i, prefix) in &prefixes {
                    let end = self.offsets[i as usize] as usize;
                    buf.extend_from_slice(&bytes[start..end]);
                    start = end + prefix as usize;
                }
                buf.extend_from_slice(&bytes[start..]);
                self.encode_lengths(buf);
                write_varint(
                    u32::try_from(prefixes.len()).map_err(|_| WupError::VarintOverflow)?,
                    buf,
                );
                let mut last = 0;
                for (i, prefix) in prefixes {
                    write_varint(i - last, buf);
                    write_varint(prefix, buf);
                    last = i;
                }
                return Ok(());
            }
        }
        write_varint(blob_len, buf);
        buf.extend_from_slice(self.blob.as_bytes());
        self.encode_lengths(buf);
        Ok(())
    }

    #[cfg(feature = "compiler-ir")]
    fn encode_lengths(&self, buf: &mut Vec<u8>) {
        for pair in self.offsets.windows(2) {
            write_varint(pair[1] - pair[0], buf);
        }
    }

    #[cfg(feature = "compiler-ir")]
    fn shared_prefixes(&self) -> Result<SharedPrefixes, WupError> {
        let mut prefixes = Vec::with_capacity(self.len() / 4);
        let bytes = self.blob.as_bytes();
        let mut shared = 0u32;
        for (i, span) in self.offsets.windows(3).enumerate() {
            let prev = &bytes[span[0] as usize..span[1] as usize];
            let cur = &bytes[span[1] as usize..span[2] as usize];
            if prev.len().min(cur.len()) < MIN_SHARED_PREFIX
                || prev[..MIN_SHARED_PREFIX] != cur[..MIN_SHARED_PREFIX]
            {
                continue;
            }
            let len = MIN_SHARED_PREFIX
                + prev[MIN_SHARED_PREFIX..]
                    .iter()
                    .zip(&cur[MIN_SHARED_PREFIX..])
                    .take_while(|(a, b)| a == b)
                    .count();
            let prefix = u32::try_from(len).map_err(|_| WupError::VarintOverflow)?;
            prefixes.push((
                u32::try_from(i + 1).map_err(|_| WupError::VarintOverflow)?,
                prefix,
            ));
            shared += prefix;
        }
        Ok(SharedPrefixes {
            entries: prefixes,
            bytes: shared,
        })
    }

    fn restore_prefixes(
        input: &mut &[u8],
        offsets: &[u32],
        expanded: usize,
        mut literals: &[u8],
    ) -> Result<String, WupError> {
        let patches = read_varint(input)? as usize;
        if patches == 0 || patches >= offsets.len() - 1 || patches > input.len() / 2 {
            return Err(WupError::InvalidStructure);
        }
        let mut blob = Vec::with_capacity(expanded);
        let mut index = 0usize;
        for _ in 0..patches {
            let delta = read_varint(input)? as usize;
            let len = read_varint(input)? as usize;
            index = index.checked_add(delta).ok_or(WupError::VarintOverflow)?;
            if delta == 0 || index >= offsets.len() - 1 || len == 0 {
                return Err(WupError::InvalidStructure);
            }
            let start = offsets[index] as usize;
            let prev = offsets[index - 1] as usize;
            if len > start - prev || len > offsets[index + 1] as usize - start {
                return Err(WupError::InvalidStructure);
            }
            // Strictly increasing destinations and the two length bounds keep
            // each copy inside the previous entry and out of the next one.
            blob.extend_from_slice(read_bytes(&mut literals, start - blob.len())?);
            blob.extend_from_within(prev..prev + len);
        }
        if literals.len() != expanded - blob.len() {
            return Err(WupError::InvalidStructure);
        }
        blob.extend_from_slice(literals);
        // Prefixes are bytes, not code points. They can end mid-character.
        String::from_utf8(blob).map_err(|_| WupError::InvalidUtf8)
    }

    /// Decode and validate a string pool in a single SIMD UTF-8 pass plus O(1)
    /// per-offset UTF-8 char-boundary checks.
    pub(crate) fn decode(input: &mut &[u8]) -> Result<Self, WupError> {
        let count = read_varint(input)? as usize;
        let size = read_varint(input)? as usize;
        if count == 0 {
            if size != 0 {
                return Err(WupError::InvalidStructure);
            }
            return Ok(Self::default());
        }
        let (expanded, literal_len) = if size == 0 {
            (read_varint(input)? as usize, read_varint(input)? as usize)
        } else {
            (size, size)
        };
        let literals = read_bytes(input, literal_len)?;
        if count > input.len() || count > expanded {
            return Err(WupError::UnexpectedEof);
        }
        if expanded > literal_len.saturating_mul(MAX_POOL_EXPANSION)
            || expanded > isize::MAX as usize
            || count >= (isize::MAX as usize) / size_of::<u32>()
        {
            return Err(WupError::InvalidStructure);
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
            offsets.push(cursor);
        }
        if (cursor as usize) != expanded {
            return Err(WupError::InvalidStructure);
        }
        let blob = if size == 0 {
            Self::restore_prefixes(input, &offsets, expanded, literals)?.into_boxed_str()
        } else {
            Box::<str>::from(std::str::from_utf8(literals).map_err(|_| WupError::InvalidUtf8)?)
        };
        if offsets.iter().any(|&i| !blob.is_char_boundary(i as usize)) {
            return Err(WupError::InvalidCharBoundary);
        }
        Ok(Self {
            blob,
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
