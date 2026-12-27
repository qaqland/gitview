//! DoorKeeper that admits an entry to disk only on its second miss.

// 2 generations * 256 KiB = 512 KiB RAM (~2.1M bits per generation).
const BLOOM_WORDS: usize = 32_768;
const BLOOM_BITS_MASK: usize = (BLOOM_WORDS * 64) - 1;
const BLOOM_ROTATE_INSERTS: usize = 120_000;

/// Two-generation rotating Bloom filter blocking one-hit crawler writes.
pub(super) struct DoorKeeper {
    curr: Box<[u64]>,
    prev: Box<[u64]>,
    inserts: usize,
}

impl DoorKeeper {
    pub(super) fn new() -> Self {
        Self {
            curr: vec![0u64; BLOOM_WORDS].into_boxed_slice(),
            prev: vec![0u64; BLOOM_WORDS].into_boxed_slice(),
            inserts: 0,
        }
    }

    /// Three probe indexes taken from independent 32-bit slices of the SHA-256 key.
    fn positions(digest: &[u8; 32]) -> [usize; 3] {
        std::array::from_fn(|i| {
            u32::from_le_bytes(digest[i * 4..i * 4 + 4].try_into().unwrap()) as usize
                & BLOOM_BITS_MASK
        })
    }

    fn contains(bits: &[u64], pos: [usize; 3]) -> bool {
        pos.into_iter()
            .all(|p| (bits[p >> 6] & (1u64 << (p & 63))) != 0)
    }

    /// Returns `true` if `digest` was already seen in the current or previous window.
    pub(super) fn admit(&mut self, digest: &[u8; 32]) -> bool {
        let pos = Self::positions(digest);
        let seen = Self::contains(&self.curr, pos) || Self::contains(&self.prev, pos);
        let mut added = false;
        for p in pos {
            let mask = 1u64 << (p & 63);
            let word = &mut self.curr[p >> 6];
            if (*word & mask) == 0 {
                *word |= mask;
                added = true;
            }
        }
        if added {
            self.inserts += 1;
            if self.inserts >= BLOOM_ROTATE_INSERTS {
                std::mem::swap(&mut self.curr, &mut self.prev);
                self.curr.fill(0);
                self.inserts = 0;
            }
        }
        seen
    }
}
