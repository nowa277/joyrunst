//! 运行期拟真层 (服务端) — GPS 精度游走 + 偶发减速带。
//!
//! 位置拟真 (配速相位 / 横向噪声) 由 [`jr_core::Motion`] 承担 (与 RS 1:1, 不动);
//! 本模块补的是 RS 没有、runst 追加的两个维度 — 恒定精度与全程匀速配速是服务端
//! 轨迹分析里最强的机器特征:
//! - 精度随时间缓变 (模拟天空条件 / 楼宇遮挡变化), 因子乘在 provider 基准精度上;
//! - 偶发减速带 (25~60s 降速至 45%~70%), 模拟真实跑步的驻足 / 减速瞬间。
//!
//! 海拔不在这里: 真机实测 vivo `cmd location` 不支持 `--altitude`, testprovider
//! 通道的海拔由设备端 jrpatch v10.1 (地形合成 + getAltitude 兜底) 补齐。
//!
//! 两个维度都只由 `random_seed` 决定 (可复现), 而 seed 每跑随机化 (pipeline),
//! 于是同一条路线每天的轨迹不再完全重合。

use jr_core::pyrandom::PyRandom;

/// 慢变标量: 段内 uniform 随机目标 + smoothstep 插值, 拐点处斜率连续
/// (与 Motion 的 LateralNoise 同形态, 但参数由本模块自定)。
struct Walk {
    rng: PyRandom,
    lo: f64,
    hi: f64,
    step_lo: f64,
    step_hi: f64,
    start: f64,
    end: f64,
    left: f64,
    right: f64,
}

impl Walk {
    fn new(tag: &str, seed: i64, lo: f64, hi: f64, step_lo: f64, step_hi: f64) -> Self {
        let mut rng = PyRandom::from_str_seed(&format!("realism-{tag}:{seed}"));
        let left = lo + (hi - lo) * rng.random();
        let right = lo + (hi - lo) * rng.random();
        let end = step_lo + (step_hi - step_lo) * rng.random();
        Self {
            rng,
            lo,
            hi,
            step_lo,
            step_hi,
            start: 0.0,
            end,
            left,
            right,
        }
    }

    /// t 必须单调不减; 同一 t 重复采样返回同值 (幂等)。
    fn sample(&mut self, t: f64) -> f64 {
        while t >= self.end {
            self.start = self.end;
            self.end += self.step_lo + (self.step_hi - self.step_lo) * self.rng.random();
            self.left = self.right;
            self.right = self.lo + (self.hi - self.lo) * self.rng.random();
        }
        let fraction = (t - self.start) / (self.end - self.start);
        let blend = fraction * fraction * (3.0 - 2.0 * fraction);
        self.left + (self.right - self.left) * blend
    }
}

/// 偶发减速带: 首带在 180~420s, 间隔 240~660s, 宽 25~60s, 中心降至 0.45~0.75;
/// sin² 钟形保证速度进出不突变。有状态 (带尾到达时排下一次), 只应在 tick 采样。
struct Dips {
    rng: PyRandom,
    next_start: f64,
    start: f64,
    width: f64,
    depth: f64,
    active: bool,
}

impl Dips {
    fn new(seed: i64) -> Self {
        let mut rng = PyRandom::from_str_seed(&format!("realism-dip:{seed}"));
        let next_start = 180.0 + 240.0 * rng.random();
        Self {
            rng,
            next_start,
            start: 0.0,
            width: 0.0,
            depth: 1.0,
            active: false,
        }
    }

    fn sample(&mut self, t: f64) -> f64 {
        loop {
            if self.active {
                let x = (t - self.start) / self.width;
                if x < 1.0 {
                    let bump = (std::f64::consts::PI * x).sin();
                    return 1.0 - (1.0 - self.depth) * bump * bump;
                }
                self.active = false;
                self.next_start = t + 240.0 + 420.0 * self.rng.random();
            }
            if t >= self.next_start {
                self.active = true;
                self.start = self.next_start;
                self.width = 25.0 + 35.0 * self.rng.random();
                self.depth = 0.45 + 0.30 * self.rng.random();
                continue;
            }
            return 1.0;
        }
    }
}

/// 每跑一个实例 (start 时随 motion 一起创建), 种子取 `Settings::random_seed`。
pub struct Realism {
    accuracy: Walk,
    dips: Dips,
}

impl Realism {
    #[must_use]
    pub fn new(seed: i64) -> Self {
        Self {
            // 精度因子 0.7~1.9: 基准 5m 时落 3.5~9.5m, 目标每 10~25s 换一次。
            accuracy: Walk::new("acc", seed, 0.7, 1.9, 10.0, 25.0),
            dips: Dips::new(seed),
        }
    }

    /// 精度漂移因子 ∈ [0.7, 1.9], 乘在各 provider 的基准精度上 (channel 侧再钳 ≥3m)。
    pub fn accuracy_factor(&mut self, t: f64) -> f64 {
        self.accuracy.sample(t)
    }

    /// 播放速度倍率: 常态 1.0, 减速带中心降至 [0.45, 0.75]。t 为播放经过秒数。
    pub fn speed_factor(&mut self, t: f64) -> f64 {
        self.dips.sample(t)
    }
}
