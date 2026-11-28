//! CPython-compatible MT19937 PRNG for bit-exact trajectory parity with the Python reference.
//!
//! Reference determinism comes from Python `random.Random`:
//! - Integer seed (`motion.py:78`): `Random(seed)` -> MT19937 `init_by_array([seed])`
//! - String seed (`motion.py:54`, `Random(f"lateral:{seed}")`): CPython `random.py`
//!   version-2 seeding appends `sha512(utf8(key))`, decodes `key || digest` as a big-endian
//!   integer, and feeds its little-endian 32-bit words to `init_by_array`.
//! - `random()`: `genrand_res53`, combining 27-bit and 26-bit draws into a 53-bit IEEE 754 f64.
//!
//! Mirrors CPython `_randommodule.c` (624-word state); bit-exactness is locked by golden tests.

use sha2::{Digest, Sha512};

/// MT19937 state vector length (`N` in CPython `_randommodule.c`).
const N: usize = 624;
/// Middle word offset (`M` in CPython `_randommodule.c`).
const M: usize = 397;
/// Twist matrix constant (`MATRIX_A` in CPython `_randommodule.c`).
const MATRIX_A: u32 = 0x9908_b0df;
/// Most-significant-bit mask (`UPPER_MASK` in CPython `_randommodule.c`).
const UPPER_MASK: u32 = 0x8000_0000;
/// Lower 31-bit mask (`LOWER_MASK` in CPython `_randommodule.c`).
const LOWER_MASK: u32 = 0x7fff_ffff;

/// Deterministic PRNG matching Python `random.Random(seed: int | str)`.
#[derive(Debug, Clone)]
pub struct PyRandom {
    mt: [u32; N],
    index: usize,
}

impl PyRandom {
    /// Seeds from a non-negative 32-bit integer (matches `random_seed` range `0..=2147483647`).
    #[must_use]
    pub fn new(seed: u32) -> Self {
        // CPython random_seed splits |int| into little-endian u32 words; for < 2^32 that is [seed].
        let mut rng = Self {
            mt: [0; N],
            index: 0,
        };
        rng.init_by_array(&[seed]);
        rng
    }

    /// Seeds from a string using CPython `random.py` version-2 seeding:
    /// `int.from_bytes(key + sha512(key), "big")` -> little-endian u32 words -> `init_by_array`.
    #[must_use]
    pub fn from_str_seed(key: &str) -> Self {
        let bytes = key.as_bytes();
        let digest = Sha512::digest(bytes);
        // digest occupies the low-order bytes (appended after key); reverse for little-endian layout.
        let mut little_endian = Vec::with_capacity(bytes.len() + digest.len());
        little_endian.extend(digest.iter().rev());
        little_endian.extend(bytes.iter().rev());
        // Pad high bytes to a 4-byte boundary (<= 3 zero bytes, preserving CPython keyused word count).
        while little_endian.len() % 4 != 0 {
            little_endian.push(0);
        }
        let words: Vec<u32> = little_endian
            .as_chunks::<4>()
            .0
            .iter()
            .map(|chunk| u32::from_le_bytes(*chunk))
            .collect();
        let mut rng = Self {
            mt: [0; N],
            index: 0,
        };
        rng.init_by_array(&words);
        rng
    }

    /// Draws a 53-bit uniform f64 in `[0, 1)` via CPython `genrand_res53`.
    pub fn random(&mut self) -> f64 {
        let a = f64::from(self.genrand_u32() >> 5);
        let b = f64::from(self.genrand_u32() >> 6);
        (a * 67_108_864.0 + b) * (1.0 / 9_007_199_254_740_992.0)
    }

    /// Draws the next raw 32-bit MT19937 word (exposed for testing/debugging).
    pub fn genrand_u32(&mut self) -> u32 {
        if self.index >= N {
            for kk in 0..N - M {
                let y = (self.mt[kk] & UPPER_MASK) | (self.mt[kk + 1] & LOWER_MASK);
                self.mt[kk] = self.mt[kk + M] ^ (y >> 1) ^ twist(y);
            }
            for kk in N - M..N - 1 {
                let y = (self.mt[kk] & UPPER_MASK) | (self.mt[kk + 1] & LOWER_MASK);
                self.mt[kk] = self.mt[kk + M - N] ^ (y >> 1) ^ twist(y);
            }
            let y = (self.mt[N - 1] & UPPER_MASK) | (self.mt[0] & LOWER_MASK);
            self.mt[N - 1] = self.mt[M - 1] ^ (y >> 1) ^ twist(y);
            self.index = 0;
        }
        let mut y = self.mt[self.index];
        self.index += 1;
        y ^= y >> 11;
        y ^= (y << 7) & 0x9d2c_5680;
        y ^= (y << 15) & 0xefc6_0000;
        y ^= y >> 18;
        y
    }

    /// CPython `init_genrand`: populates the 624-word state via an LCG.
    fn init_genrand(&mut self, seed: u32) {
        self.mt[0] = seed;
        for i in 1..N {
            self.mt[i] = 1812433253u32
                .wrapping_mul(self.mt[i - 1] ^ (self.mt[i - 1] >> 30))
                .wrapping_add(i as u32);
        }
        self.index = N;
    }

    /// CPython `init_by_array`: mixes key words into the state (shared by int and str seeds).
    fn init_by_array(&mut self, key: &[u32]) {
        self.init_genrand(19650218);
        let mut i = 1;
        let mut j = 0;
        for _ in 0..N.max(key.len()) {
            self.mt[i] = (self.mt[i]
                ^ (self.mt[i - 1] ^ (self.mt[i - 1] >> 30)).wrapping_mul(1664525))
            .wrapping_add(key[j].wrapping_add(j as u32));
            i += 1;
            j += 1;
            if i >= N {
                self.mt[0] = self.mt[N - 1];
                i = 1;
            }
            if j >= key.len() {
                j = 0;
            }
        }
        for _ in 0..N - 1 {
            self.mt[i] = (self.mt[i]
                ^ (self.mt[i - 1] ^ (self.mt[i - 1] >> 30)).wrapping_mul(1566083941))
            .wrapping_sub(i as u32);
            i += 1;
            if i >= N {
                self.mt[0] = self.mt[N - 1];
                i = 1;
            }
        }
        // Force MSB=1 to guarantee a non-zero initial state.
        self.mt[0] = 0x8000_0000;
        self.index = N;
    }
}

/// Branching equivalent of CPython's `mag01[y & 1]` lookup.
fn twist(y: u32) -> u32 {
    if y & 1 != 0 { MATRIX_A } else { 0 }
}
