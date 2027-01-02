// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Zero-dependency, deterministic 128-bit integrity hash (`MurmurHash3_x86_128`)
//! for opt-in route-split protocol shards (`mmh3-128:<32-lowercase-hex>`).
//!
//! This hash verifies accidental corruption, truncation, cache staleness, and
//! version skew within a shared trust boundary (packaged native resources or
//! same-origin HTTPS + Cache Storage). It is intentionally non-cryptographic;
//! hosts fetching shards over an untrusted channel must authenticate transport
//! externally before calling `load_shard`.

/// Canonical algorithm prefix for protocol shard integrity digests.
pub(crate) const SHARD_HASH_PREFIX: &str = "mmh3-128:";

/// Exact byte length of `"mmh3-128:<32-lowercase-hex>"`.
pub(crate) const SHARD_HASH_STR_LEN: usize = SHARD_HASH_PREFIX.len() + 32;

const C1: u32 = 0x239b_961b;
const C2: u32 = 0xab0e_9789;
const C3: u32 = 0x38b3_4ae5;
const C4: u32 = 0xa1e3_8b93;

/// Compute the 128-bit `MurmurHash3_x86_128` digest of `data` (seed `0`).
#[must_use]
pub(crate) fn murmur3_x86_128(data: &[u8]) -> [u8; 16] {
    murmur3_x86_128_seeded(data, 0)
}

#[inline]
fn murmur3_x86_128_seeded(data: &[u8], seed: u32) -> [u8; 16] {
    let mut state = [seed; 4];

    let (blocks, tail) = data.as_chunks::<16>();
    for block in blocks {
        mix_block(&mut state, block);
    }
    if !tail.is_empty() {
        mix_tail(&mut state, tail);
    }

    finalize_state(&mut state, len_low_u32(data.len()));

    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&state[0].to_le_bytes());
    out[4..8].copy_from_slice(&state[1].to_le_bytes());
    out[8..12].copy_from_slice(&state[2].to_le_bytes());
    out[12..16].copy_from_slice(&state[3].to_le_bytes());
    out
}

#[inline]
fn mix_block(s: &mut [u32; 4], b: &[u8; 16]) {
    let k1 = u32::from_le_bytes([b[0], b[1], b[2], b[3]])
        .wrapping_mul(C1)
        .rotate_left(15)
        .wrapping_mul(C2);
    s[0] ^= k1;
    s[0] = s[0]
        .rotate_left(19)
        .wrapping_add(s[1])
        .wrapping_mul(5)
        .wrapping_add(0x561c_cd1b);

    let k2 = u32::from_le_bytes([b[4], b[5], b[6], b[7]])
        .wrapping_mul(C2)
        .rotate_left(16)
        .wrapping_mul(C3);
    s[1] ^= k2;
    s[1] = s[1]
        .rotate_left(17)
        .wrapping_add(s[2])
        .wrapping_mul(5)
        .wrapping_add(0x0bca_a747);

    let k3 = u32::from_le_bytes([b[8], b[9], b[10], b[11]])
        .wrapping_mul(C3)
        .rotate_left(17)
        .wrapping_mul(C4);
    s[2] ^= k3;
    s[2] = s[2]
        .rotate_left(15)
        .wrapping_add(s[3])
        .wrapping_mul(5)
        .wrapping_add(0x96cd_1c35);

    let k4 = u32::from_le_bytes([b[12], b[13], b[14], b[15]])
        .wrapping_mul(C4)
        .rotate_left(18)
        .wrapping_mul(C1);
    s[3] ^= k4;
    s[3] = s[3]
        .rotate_left(13)
        .wrapping_add(s[0])
        .wrapping_mul(5)
        .wrapping_add(0x32ac_3b17);
}

#[inline]
fn mix_tail(s: &mut [u32; 4], tail: &[u8]) {
    let mut buf = [0u8; 16];
    buf[..tail.len()].copy_from_slice(tail);

    if tail.len() > 12 {
        s[3] ^= u32::from_le_bytes([buf[12], buf[13], buf[14], buf[15]])
            .wrapping_mul(C4)
            .rotate_left(18)
            .wrapping_mul(C1);
    }
    if tail.len() > 8 {
        s[2] ^= u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]])
            .wrapping_mul(C3)
            .rotate_left(17)
            .wrapping_mul(C4);
    }
    if tail.len() > 4 {
        s[1] ^= u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]])
            .wrapping_mul(C2)
            .rotate_left(16)
            .wrapping_mul(C3);
    }
    s[0] ^= u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]])
        .wrapping_mul(C1)
        .rotate_left(15)
        .wrapping_mul(C2);
}

#[inline]
fn finalize_state(s: &mut [u32; 4], len: u32) {
    for lane in s.iter_mut() {
        *lane ^= len;
    }
    cross_add(s);
    for lane in s.iter_mut() {
        *lane = fmix32(*lane);
    }
    cross_add(s);
}

#[inline]
fn cross_add(s: &mut [u32; 4]) {
    s[0] = s[0]
        .wrapping_add(s[1])
        .wrapping_add(s[2])
        .wrapping_add(s[3]);
    s[1] = s[1].wrapping_add(s[0]);
    s[2] = s[2].wrapping_add(s[0]);
    s[3] = s[3].wrapping_add(s[0]);
}

#[inline]
const fn fmix32(mut h: u32) -> u32 {
    h ^= h >> 16;
    h = h.wrapping_mul(0x85eb_ca6b);
    h ^= h >> 13;
    h = h.wrapping_mul(0xc2b2_ae35);
    h ^ (h >> 16)
}

#[inline]
fn len_low_u32(len: usize) -> u32 {
    let bytes = u64::try_from(len).unwrap_or(u64::MAX).to_le_bytes();
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

/// Format a 16-byte digest as `"mmh3-128:<32-lowercase-hex>"`.
#[must_use]
pub(crate) fn format_shard_hash(digest: &[u8; 16]) -> String {
    let mut out = String::with_capacity(SHARD_HASH_STR_LEN);
    out.push_str(SHARD_HASH_PREFIX);
    push_hex(&mut out, digest);
    out
}

/// Format a 16-byte digest as `<32-lowercase-hex>` (for content-addressed filenames).
#[must_use]
pub(crate) fn format_shard_hash_hex(digest: &[u8; 16]) -> String {
    let mut out = String::with_capacity(32);
    push_hex(&mut out, digest);
    out
}

#[inline]
fn push_hex(out: &mut String, bytes: &[u8; 16]) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for &b in bytes {
        out.push(char::from(HEX[usize::from(b >> 4)]));
        out.push(char::from(HEX[usize::from(b & 0x0f)]));
    }
}

/// Parse a canonical `"mmh3-128:<32-lowercase-hex>"` string into raw bytes
/// without allocating. Rejects wrong prefixes, wrong lengths, and uppercase hex.
#[must_use]
pub(crate) fn parse_shard_hash(input: &str) -> Option<[u8; 16]> {
    let hex = input.strip_prefix(SHARD_HASH_PREFIX)?;
    let bytes = hex.as_bytes();
    if bytes.len() != 32 {
        return None;
    }
    let (pairs, _) = bytes.as_chunks::<2>();
    let mut out = [0u8; 16];
    for (slot, pair) in out.iter_mut().zip(pairs) {
        let hi = decode_lower_hex_nibble(pair[0])?;
        let lo = decode_lower_hex_nibble(pair[1])?;
        *slot = (hi << 4) | lo;
    }
    Some(out)
}

#[inline]
const fn decode_lower_hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smhasher_official_verification_test_matches_reference() {
        // Austin Appleby's canonical SMHasher VerificationTest for MurmurHash3_x86_128:
        // exercises every length 0..=255 and distinct non-zero seeds.
        let mut key = [0u8; 256];
        let mut hashes = [0u8; 256 * 16];
        for i in 0..256usize {
            key[i] = u8::try_from(i).expect("0..256 fits u8");
            let seed = u32::try_from(256 - i).expect("1..=256 fits u32");
            let digest = murmur3_x86_128_seeded(&key[..i], seed);
            hashes[i * 16..(i + 1) * 16].copy_from_slice(&digest);
        }
        let final_digest = murmur3_x86_128_seeded(&hashes, 0);
        let verification = u32::from_le_bytes([
            final_digest[0],
            final_digest[1],
            final_digest[2],
            final_digest[3],
        ]);
        assert_eq!(verification, 0xB3EC_E62A);
    }

    #[test]
    fn cross_language_golden_vectors_and_hex_roundtrip() {
        // Shared golden vectors also verified in `packages/webui-delivery/src/sw-shards.test.ts`.
        let vectors: &[(&[u8], &str)] = &[
            (b"", "mmh3-128:00000000000000000000000000000000"),
            (b"a", "mmh3-128:3c9394a71bb056551bb056551bb05655"),
            (b"hello world", "mmh3-128:881ab2c0e1c1f3141a150d1c2c9e0c9b"),
            (
                b"0123456789abcdef",
                "mmh3-128:09447dfb0ad3ae369b1dad48fd3b2b57",
            ),
            (
                b"0123456789abcdef!",
                "mmh3-128:876782542ee11f1c9ad05f7477e80a61",
            ),
        ];
        for &(input, expected) in vectors {
            let digest = murmur3_x86_128(input);
            let formatted = format_shard_hash(&digest);
            assert_eq!(formatted, expected);
            assert_eq!(parse_shard_hash(&formatted), Some(digest));
            assert_eq!(format_shard_hash_hex(&digest).len(), 32);
        }

        // Multi-block 49-byte pattern + single-bit flip at every byte position.
        let mut payload = [0u8; 49];
        for (idx, b) in payload.iter_mut().enumerate() {
            *b = u8::try_from((idx * 37 + 11) & 0xff).expect("masked to u8");
        }
        let base = murmur3_x86_128(&payload);
        assert_eq!(
            format_shard_hash(&base),
            "mmh3-128:33ec6313f7e7ad07a804d5080c45f0e9"
        );
        for idx in 0..payload.len() {
            payload[idx] ^= 0x01;
            assert_ne!(murmur3_x86_128(&payload), base, "collision at byte {idx}");
            payload[idx] ^= 0x01;
        }

        // Cumulative 0..255 seed-0 prefix digest (exercises every tail length 0..=15
        // and multi-block boundary; also verified in `sw-shards.test.ts`).
        let mut key = [0u8; 256];
        let mut acc = [0u8; 256 * 16];
        for i in 0..256usize {
            key[i] = u8::try_from(i).expect("0..256 fits u8");
            let digest = murmur3_x86_128(&key[..i]);
            acc[i * 16..(i + 1) * 16].copy_from_slice(&digest);
        }
        assert_eq!(
            format_shard_hash(&murmur3_x86_128(&acc)),
            "mmh3-128:2da8b0d95b74baa129fc9888107a272d"
        );
    }

    #[test]
    fn parse_shard_hash_rejects_invalid_and_legacy_inputs() {
        assert_eq!(parse_shard_hash(""), None);
        // Legacy sha256 prefix must be rejected.
        assert_eq!(
            parse_shard_hash(&format!("sha256:{}", "0".repeat(64))),
            None
        );
        // Uppercase hex must be rejected to keep canonical representation unique.
        assert_eq!(
            parse_shard_hash("mmh3-128:0123456789ABCDEF0123456789abcdef"),
            None
        );
        // Wrong length (31 or 33 hex chars).
        assert_eq!(
            parse_shard_hash("mmh3-128:0123456789abcdef0123456789abcde"),
            None
        );
        assert_eq!(
            parse_shard_hash("mmh3-128:0123456789abcdef0123456789abcdef0"),
            None
        );
        // Non-hex character.
        assert_eq!(
            parse_shard_hash("mmh3-128:0123456789abcdef0123456789abcdeg"),
            None
        );
    }
}
