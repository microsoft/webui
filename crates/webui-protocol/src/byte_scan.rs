// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Fast byte-scanning primitives.
//!
//! Native builds delegate directly to SIMD-accelerated `memchr` (AVX2/SSE2/NEON).
//! `wasm32` builds use compact zero-dependency scanners to eliminate the `memchr`
//! dependency and ~7 KiB of scalar SWAR/`memmem` tables from browser WASM bundles.

/// Find the first occurrence of `needle` in `haystack`.
#[inline]
#[must_use]
pub fn find_byte(needle: u8, haystack: &[u8]) -> Option<usize> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        memchr::memchr(needle, haystack)
    }
    #[cfg(target_arch = "wasm32")]
    {
        haystack.iter().position(|&b| b == needle)
    }
}

/// Find the first occurrence of either `needle1` or `needle2` in `haystack`.
#[inline]
#[must_use]
pub fn find_byte2(needle1: u8, needle2: u8, haystack: &[u8]) -> Option<usize> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        memchr::memchr2(needle1, needle2, haystack)
    }
    #[cfg(target_arch = "wasm32")]
    {
        haystack.iter().position(|&b| b == needle1 || b == needle2)
    }
}

/// Find the first occurrence of `needle1`, `needle2`, or `needle3` in `haystack`.
#[inline]
#[must_use]
pub fn find_byte3(needle1: u8, needle2: u8, needle3: u8, haystack: &[u8]) -> Option<usize> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        memchr::memchr3(needle1, needle2, needle3, haystack)
    }
    #[cfg(target_arch = "wasm32")]
    {
        haystack
            .iter()
            .position(|&b| b == needle1 || b == needle2 || b == needle3)
    }
}

/// Find the first occurrence of the 2-byte HTML end-tag opener `"</"` in `haystack`.
#[inline]
#[must_use]
pub fn find_end_tag_opener(haystack: &[u8]) -> Option<usize> {
    let mut pos = 0;
    while pos + 1 < haystack.len() {
        let rel = find_byte(b'<', &haystack[pos..haystack.len() - 1])?;
        let idx = pos + rel;
        if haystack[idx + 1] == b'/' {
            return Some(idx);
        }
        pos = idx + 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_end_tag_opener_handles_edge_cases() {
        assert_eq!(find_end_tag_opener(b""), None);
        assert_eq!(find_end_tag_opener(b"<"), None);
        assert_eq!(find_end_tag_opener(b"<div>hello</div>"), Some(10));
        assert_eq!(find_end_tag_opener(b"<a<b</c>"), Some(4));
        assert_eq!(find_end_tag_opener(b"abc<"), None);
        assert_eq!(find_end_tag_opener(b"</"), Some(0));
    }
}
