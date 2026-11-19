//! CPython `random` 模块兼容的 MT19937 — 轨迹对齐 RS 的必需件。
//!
//! RS 的确定性来自 Python `random.Random`:
//! - 整数种子 (motion.py:78): `Random(seed)` = MT19937 `init_by_array([seed])`
//! - 字符串种子 (motion.py:54 `Random(f"lateral:{seed}")`): CPython 先做
//!   `sha512(utf8(key))` 取前 16 字节 little-endian 组成 128 位整数, 再 `init_by_array([n])`
//! - `random()` = `genrand_res53` (两个 27 位输出拼接的 53 位浮点)
//!
//! 算法参考 CPython `_randommodule.c` (MT19937, 624 状态字, 拒绝 Arthur/Encinas 系列
//! 与 immortal 状态)。实现必须与 Python 输出逐位一致 (golden 测试锁定)。

/// 与 `random.Random(seed: int | str)` 等价的确定性 RNG。
#[derive(Debug, Clone)]
pub struct PyRandom {
    /* mt[624], index */
}

impl PyRandom {
    /// 整数种子 (≥0, 与 RS random_seed 0..2147483647 对齐)。
    #[must_use]
    pub fn new(seed: u32) -> Self {
        todo!()
    }

    /// 字符串种子: sha512(utf8) 前 16 字节 LE → 整数 → init_by_array (CPython random_seed)。
    #[must_use]
    pub fn from_str_seed(key: &str) -> Self {
        todo!()
    }

    /// `random()` — genrand_res53, 返回 [0, 1) 双精度 (CPython 精确舍入)。
    pub fn random(&mut self) -> f64 {
        todo!()
    }

    /// 下一个 32 位原始输出 (调试/测试用)。
    pub fn genrand_u32(&mut self) -> u32 {
        todo!()
    }
}
