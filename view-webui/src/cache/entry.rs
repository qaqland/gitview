//! On-disk entry envelope: magic, payload length, key digest, XXH64 checksum.

use bincode::Options as _;

pub(super) const HEADER_MAGIC: [u8; 4] = *b"GVC1";
pub(super) const HEADER_LEN: usize = 48; // 4B magic + 4B payload_len LE + 32B key digest + 8B XXH64

pub(super) fn bincode_options(limit: usize) -> impl bincode::Options + Copy {
    bincode::DefaultOptions::new()
        .with_fixint_encoding()
        .with_limit(limit as u64)
        .reject_trailing_bytes()
}

/// Fast 64-bit checksum (XXH64) for detecting torn/zero-filled writes and
/// bit-rot at multi-GB/s without slowing down cache hits.
pub(super) fn xxh64(data: &[u8], seed: u64) -> u64 {
    const P1: u64 = 0x9E37_79B1_85EB_CA87;
    const P2: u64 = 0xC2B2_AE3D_27D4_EB4F;
    const P3: u64 = 0x1656_67B1_9E37_79F9;
    const P4: u64 = 0x85EB_CA77_C2B2_AE63;
    const P5: u64 = 0x27D4_EB2F_1656_67C5;

    #[inline(always)]
    fn round(acc: u64, input: u64) -> u64 {
        acc.wrapping_add(input.wrapping_mul(P2))
            .rotate_left(31)
            .wrapping_mul(P1)
    }

    #[inline(always)]
    fn merge_round(acc: u64, val: u64) -> u64 {
        (acc ^ round(0, val)).wrapping_mul(P1).wrapping_add(P4)
    }

    let mut h: u64;
    let mut rest = data;
    if rest.len() >= 32 {
        let mut v1 = seed.wrapping_add(P1).wrapping_add(P2);
        let mut v2 = seed.wrapping_add(P2);
        let mut v3 = seed;
        let mut v4 = seed.wrapping_sub(P1);
        let mut chunks = rest.chunks_exact(32);
        for chunk in &mut chunks {
            v1 = round(v1, u64::from_le_bytes(chunk[0..8].try_into().unwrap()));
            v2 = round(v2, u64::from_le_bytes(chunk[8..16].try_into().unwrap()));
            v3 = round(v3, u64::from_le_bytes(chunk[16..24].try_into().unwrap()));
            v4 = round(v4, u64::from_le_bytes(chunk[24..32].try_into().unwrap()));
        }
        rest = chunks.remainder();
        h = v1
            .rotate_left(1)
            .wrapping_add(v2.rotate_left(7))
            .wrapping_add(v3.rotate_left(12))
            .wrapping_add(v4.rotate_left(18));
        h = merge_round(h, v1);
        h = merge_round(h, v2);
        h = merge_round(h, v3);
        h = merge_round(h, v4);
    } else {
        h = seed.wrapping_add(P5);
    }
    h = h.wrapping_add(data.len() as u64);

    let mut qwords = rest.chunks_exact(8);
    for chunk in &mut qwords {
        let k1 = round(0, u64::from_le_bytes(chunk.try_into().unwrap()));
        h = (h ^ k1).rotate_left(27).wrapping_mul(P1).wrapping_add(P4);
    }
    rest = qwords.remainder();

    if rest.len() >= 4 {
        let k1 = u64::from(u32::from_le_bytes(rest[0..4].try_into().unwrap()));
        h = (h ^ k1.wrapping_mul(P1))
            .rotate_left(23)
            .wrapping_mul(P2)
            .wrapping_add(P3);
        rest = &rest[4..];
    }

    for &b in rest {
        h = (h ^ u64::from(b).wrapping_mul(P5))
            .rotate_left(11)
            .wrapping_mul(P1);
    }

    h ^= h >> 33;
    h = h.wrapping_mul(P2);
    h ^= h >> 29;
    h = h.wrapping_mul(P3);
    h ^ (h >> 32)
}

pub(super) fn entry_checksum(key_digest: &[u8; 32], payload_len: u32, payload: &[u8]) -> u64 {
    let seed = u64::from_le_bytes(key_digest[0..8].try_into().unwrap())
        ^ u64::from(payload_len).wrapping_mul(0x9E37_79B1_85EB_CA87);
    xxh64(payload, seed)
}

pub(super) fn build_header(
    key_digest: &[u8; 32],
    payload_len: u32,
    payload: &[u8],
) -> [u8; HEADER_LEN] {
    let sum = entry_checksum(key_digest, payload_len, payload);
    let mut header = [0u8; HEADER_LEN];
    header[0..4].copy_from_slice(&HEADER_MAGIC);
    header[4..8].copy_from_slice(&payload_len.to_le_bytes());
    header[8..40].copy_from_slice(key_digest);
    header[40..48].copy_from_slice(&sum.to_le_bytes());
    header
}

pub(super) fn decode_envelope<'a>(key_digest: &[u8; 32], raw: &'a [u8]) -> Option<&'a [u8]> {
    if raw.len() < HEADER_LEN || raw[0..4] != HEADER_MAGIC {
        return None;
    }
    let payload_len = u32::from_le_bytes(raw[4..8].try_into().unwrap());
    let expected_len = HEADER_LEN.checked_add(payload_len as usize)?;
    if raw.len() != expected_len || raw[8..40] != key_digest[..] {
        return None;
    }
    let payload = &raw[HEADER_LEN..];
    let expected_sum = entry_checksum(key_digest, payload_len, payload);
    if raw[40..48] != expected_sum.to_le_bytes() {
        return None;
    }
    Some(payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xxh64_matches_vectors() {
        assert_eq!(xxh64(b"", 0), 0xEF46_DB37_51D8_E999);
        assert_eq!(xxh64(b"hello", 0), 0x26C7_827D_889F_6DA3);
        assert_eq!(
            xxh64(b"Nobody inspects the spammish repetition", 0),
            0xFBCE_A83C_8A37_8BF1
        );
        assert_eq!(
            xxh64(b"The quick brown fox jumps over the lazy dog", 0),
            0x0B24_2D36_1FDA_71BC
        );
    }
}
