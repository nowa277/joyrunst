//! CPython `random` 模块兼容的 MT19937 — 轨迹对齐 RS 的必需件。
//!
//! RS 的确定性来自 Python `random.Random`:
//! - 整数种子 (motion.py:78): `Random(seed)` = MT19937 `init_by_array([seed])`
//! - 字符串种子 (motion.py:54 `Random(f"lateral:{seed}")`): CPython `random.py` 的
//!   `seed()` 先取 `sha512(utf8(key))`, 组成大端整数
//!   `int.from_bytes(key + digest, "big")`, 再按 little-endian 32 位字喂给
//!   `init_by_array` (即 CPython `random_seed` 的整数分支)
//! - `random()` = `genrand_res53` (两个 27/26 位输出拼接的 53 位浮点)
//!
//! 算法参考 CPython `_randommodule.c` (MT19937, 624 状态字)。
//! 实现必须与 Python 输出逐位一致 (golden 测试锁定)。

use sha2::{Digest, Sha512};

/// MT19937 状态字数 (CPython `_randommodule.c` 的 `N`)。
const N: usize = 624;
/// 位移参数 (CPython `_randommodule.c` 的 `M`)。
const M: usize = 397;
/// 状态混合常数 (CPython `_randommodule.c` 的 `MATRIX_A`)。
const MATRIX_A: u32 = 0x9908_b0df;
/// 高位掩码 (CPython `_randommodule.c` 的 `UPPER_MASK`)。
const UPPER_MASK: u32 = 0x8000_0000;
/// 低位掩码 (CPython `_randommodule.c` 的 `LOWER_MASK`)。
const LOWER_MASK: u32 = 0x7fff_ffff;

/// 与 `random.Random(seed: int | str)` 等价的确定性 RNG。
#[derive(Debug, Clone)]
pub struct PyRandom {
    mt: [u32; N],
    index: usize,
}

impl PyRandom {
    /// 整数种子 (≥0, 与 RS random_seed 0..2147483647 对齐)。
    #[must_use]
    pub fn new(seed: u32) -> Self {
        // CPython random_seed: |int| 分解为 little-endian 32 位字, < 2^32 时恰为 [seed]。
        let mut rng = Self {
            mt: [0; N],
            index: 0,
        };
        rng.init_by_array(&[seed]);
        rng
    }

    /// 字符串种子: `int.from_bytes(key + sha512(key), "big")` → 32 位 LE 字 → init_by_array
    /// (CPython `random.py` `seed()` version-2 字符串分支)。
    #[must_use]
    pub fn from_str_seed(key: &str) -> Self {
        let bytes = key.as_bytes();
        let digest = Sha512::digest(bytes);
        // digest 是整数的低位部分 (拼接在后), key 字节是高位部分。
        let mut little_endian = Vec::with_capacity(bytes.len() + digest.len());
        little_endian.extend(digest.iter().rev());
        little_endian.extend(bytes.iter().rev());
        // 高位补零到 4 字节对齐; 补零数 ≤ 3, 不改变 32 位字数 (CPython keyused)。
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

    /// `random()` — genrand_res53, 返回 [0, 1) 双精度 (CPython 精确舍入)。
    pub fn random(&mut self) -> f64 {
        let a = f64::from(self.genrand_u32() >> 5);
        let b = f64::from(self.genrand_u32() >> 6);
        (a * 67_108_864.0 + b) * (1.0 / 9_007_199_254_740_992.0)
    }

    /// 下一个 32 位原始输出 (调试/测试用)。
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

    /// CPython `init_genrand`: 线性同余铺设 624 个状态字。
    fn init_genrand(&mut self, seed: u32) {
        self.mt[0] = seed;
        for i in 1..N {
            self.mt[i] = 1812433253u32
                .wrapping_mul(self.mt[i - 1] ^ (self.mt[i - 1] >> 30))
                .wrapping_add(i as u32);
        }
        self.index = N;
    }

    /// CPython `init_by_array`: 用种子字重铺状态 (整数与字符串种子共用入口)。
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
        // MSB 为 1, 保证非零初始状态。
        self.mt[0] = 0x8000_0000;
        self.index = N;
    }
}

/// `y & 1` 非零时混入 `MATRIX_A` (mag01 查表的分支形式)。
fn twist(y: u32) -> u32 {
    if y & 1 != 0 { MATRIX_A } else { 0 }
}
