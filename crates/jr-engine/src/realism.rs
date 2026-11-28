//! Server-side runtime realism layer: GPS accuracy drift and intermittent pace dips.
//!
//! Core kinematic variation (pace phase and lateral noise) lives in [`jr_core::Motion`].
//! This module adds two joyrunst-specific dimensions that eliminate strong synthetic signatures
//! (constant accuracy and flat pace):
//! - Slowly drifting accuracy multiplier simulating changing sky visibility and urban canyon effects.
//! - Intermittent pace dips (25-60 s decelerations down to 45%-75%) mimicking natural slowdowns.
//!
//! Altitude is intentionally excluded here: on-device `cmd location` lacks `--altitude` support
//! on some ROMs, so altitude synthesis is handled on the device side.
//!
//! Both dimensions are deterministically seeded by `random_seed` (randomized per run upstream),
//! ensuring repeat runs on the same route never produce identical tracks.

use jr_core::pyrandom::PyRandom;

/// Smoothstep-interpolated random walk between piecewise-uniform targets with zero slope at knots.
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

    /// Requires monotonically non-decreasing `t`; repeated samples at the same `t` are idempotent.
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

/// Intermittent pace dips: first dip at 180-420 s, spacing 240-660 s, width 25-60 s, trough 0.45-0.75.
/// Uses a `sin^2` bell curve for smooth entry/exit; stateful across ticks.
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

/// Per-run realism generator instantiated alongside [`jr_core::Motion`] using `Settings::random_seed`.
pub struct Realism {
    accuracy: Walk,
    dips: Dips,
}

impl Realism {
    #[must_use]
    pub fn new(seed: i64) -> Self {
        Self {
            // Accuracy multiplier in [0.7, 1.9] (3.5-9.5 m at 5 m base), retargeted every 10-25 s.
            accuracy: Walk::new("acc", seed, 0.7, 1.9, 10.0, 25.0),
            dips: Dips::new(seed),
        }
    }

    /// Returns the accuracy drift multiplier in `[0.7, 1.9]` (channel clamps final accuracy to >=3 m).
    pub fn accuracy_factor(&mut self, t: f64) -> f64 {
        self.accuracy.sample(t)
    }

    /// Returns the playback speed multiplier: `1.0` normally, dipping to `[0.45, 0.75]` at trough. `t` is elapsed seconds.
    pub fn speed_factor(&mut self, t: f64) -> f64 {
        self.dips.sample(t)
    }
}
