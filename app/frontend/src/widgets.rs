//! joyrunst widgets — Leptos 0.8 CSR port of Bencho interactive controls (MIT, bencho.dev/licence).
//!
//! 1:1 behavioral port of the React + framer-motion originals. Spring physics
//! follow RollingCounter's `lab/spring` model (60 Hz frame-normalized `dt` with
//! exponential damping `d^frame`, making dropped frames energy-equivalent).
//! Geometry is scaled from Bencho's 46px baseline to joyrunst's 32px control
//! system (scale factors noted on constants). All styling binds directly to
//! existing joyrunst CSS tokens (`--ink`, `--surface-*` in `styles.css`) without
//! introducing component-global variables. Each widget drives a self-stopping
//! `requestAnimationFrame` loop whose state lives in `Rc<RefCell<...>>` and
//! whose frame closure is cached in a per-component slot, scheduling the next
//! frame only while motion remains unsettled.
//!
//! - [`RollingCounter`] — odometer readout with column carry, right-to-left
//!   stagger, press-and-hold acceleration, and vertical drag/fling inertia.
//!   Supports arbitrary radices: integers ([`int_cols`]), tenths ([`decimal_cols`]),
//!   and `m:ss` pace with a base-6 tens-of-seconds column ([`pace_cols`]).
//! - [`WakeSlider`] — thumbless bar slider whose swept bars spike proportionally
//!   to pointer velocity and decay exponentially into a trailing wake.
//! - [`LiquidToggle`] — controlled switch (`checked` + `on_change`) with
//!   area-preserving directional stretch (`scaleY = 1 / scaleX`) and hover swell,
//!   requiring no SVG goo filter (reconstructed variant).

use std::cell::Cell;
use std::cell::RefCell;
use std::rc::Rc;

use leptos::ev::PointerEvent;
use leptos::html::{Button, Div, Span};
use leptos::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;

// ---------- Shared: spring & rAF ----------

/// Sampled once at mount (not live-tracked), matching Bencho's wheel/pill nav.
fn stillness() -> bool {
    web_sys::window()
        .and_then(|window| window.match_media("(prefers-reduced-motion: reduce)").ok())
        .flatten()
        .map(|media| media.matches())
        .unwrap_or(false)
}

fn performance_now() -> f64 {
    web_sys::window()
        .and_then(|window| window.performance())
        .map(|performance| performance.now())
        .unwrap_or_default()
}

// Shared spring parameterization for all settling animations.
// Time is normalized to 60 Hz frames (`frame = dt * 60.0`) and velocity decays
// via `d.powf(frame)` rather than linear multiplication, preserving energy decay
// across dropped frames. Loops stop automatically once settled.
//
// `tune` in 0..=100 maps to `(stiffness, decay)`: 50 matches the original
// Humidity/Brightness feel; 0 is heavy and critically damped, 100 is snappy
// with visible overshoot.
/// Returns `(stiffness, per_frame_decay)`.
const fn spring_of(tune: f64) -> (f64, f64) {
    (0.08 + (tune / 100.0) * 0.16, 0.62 + (tune / 100.0) * 0.2)
}

/// Default counter tuning (Bencho defaults): bounce=45, stagger=45ms, blur=50.
const COUNTER_BOUNCE: f64 = 45.0;
const COUNTER_STAGGER_MS: f64 = 45.0;
const COUNTER_BLUR: f64 = 50.0;

/// Component-scoped `requestAnimationFrame` driver. `drive` installs a step
/// closure that returns `false` to halt the loop; if already running, the
/// replacement is staged for the next frame so two loops never overlap.
struct FrameLoop {
    inner: Rc<LoopInner>,
}

struct LoopInner {
    running: Cell<bool>,
    last_now: Cell<Option<f64>>,
    step: RefCell<Option<Box<dyn FnMut(f64) -> bool>>>,
    // Deferred step replacement: event handlers (bump/drag) can call `drive`
    // re-entrantly while the rAF callback holds a mutable borrow on `step`.
    // Staging into `pending` + `swap` avoids a `RefCell` already-borrowed panic.
    pending: RefCell<Option<Box<dyn FnMut(f64) -> bool>>>,
    swap: Cell<bool>,
    slot: RefCell<Option<Closure<dyn FnMut(f64)>>>,
}

impl FrameLoop {
    fn new() -> Self {
        Self {
            inner: Rc::new(LoopInner {
                running: Cell::new(false),
                last_now: Cell::new(None),
                step: RefCell::new(None),
                pending: RefCell::new(None),
                swap: Cell::new(false),
                slot: RefCell::new(None),
            }),
        }
    }

    fn drive(&self, step: impl FnMut(f64) -> bool + 'static) {
        *self.inner.pending.borrow_mut() = Some(Box::new(step));
        self.inner.swap.set(true);
        if self.inner.running.get() {
            return;
        }
        self.inner.running.set(true);
        self.inner.last_now.set(None);
        let inner = Rc::clone(&self.inner);
        let closure = Closure::new(move |now: f64| {
            // rAF passes `now` as DOMHighResTimeStamp (ms). Convert to seconds
            // and clamp to [1ms, 50ms] to guard against background-tab resume
            // spikes and duplicate timestamps.
            let dt = match inner.last_now.get() {
                Some(prev) => ((now - prev) / 1000.0).clamp(0.001, 0.05),
                None => 1.0 / 60.0,
            };
            inner.last_now.set(Some(now));
            // Commit any staged step replacement before borrowing `step`.
            if inner.swap.get() {
                inner.swap.set(false);
                if let Some(next) = inner.pending.borrow_mut().take() {
                    *inner.step.borrow_mut() = Some(next);
                }
            }
            let more = match inner.step.borrow_mut().as_mut() {
                Some(step) => step(dt),
                None => false,
            };
            if (more || inner.swap.get()) && let Some(window) = web_sys::window() {
                let slot = inner.slot.borrow();
                if let Some(self_closure) = slot.as_ref() {
                    let f: &js_sys::Function = self_closure.as_ref().unchecked_ref();
                    let _ = window.request_animation_frame(f);
                    return;
                }
            }
            inner.running.set(false);
            inner.last_now.set(None);
        });
        *self.inner.slot.borrow_mut() = Some(closure);
        let slot = self.inner.slot.borrow();
        if let Some(self_closure) = slot.as_ref() {
            let f: &js_sys::Function = self_closure.as_ref().unchecked_ref();
            if let Some(window) = web_sys::window() {
                let _ = window.request_animation_frame(f);
            }
        }
    }

}

// ---------- RollingCounter ----------

/// Column specification: cumulative target is `value / divisor`; displayed digit
/// is `count % base`. Standard decimal columns use `base = 10`; pace tens-of-
/// seconds uses `base = 6` (`0..5`) and tens-of-minutes uses `base = 7` (`0..6`).
#[derive(Clone, Copy)]
pub struct ColSpec {
    pub divisor: u64,
    pub base: u64,
}

/// Builds `places` decimal integer columns (most-significant digit first).
pub fn int_cols(places: usize) -> Vec<ColSpec> {
    (0..places)
        .rev()
        .map(|p| ColSpec {
            divisor: 10u64.pow(p as u32),
            base: 10,
        })
        .collect()
}

/// Builds one-decimal-place columns (internal unit = tenths): `int_places`
/// integer digits plus a trailing tenths column. Integer divisors are shifted
/// by x10 (`value = 10` formats as `"1.0"`).
pub fn decimal_cols(int_places: usize) -> Vec<ColSpec> {
    let mut cols: Vec<ColSpec> = (0..int_places)
        .rev()
        .map(|p| ColSpec {
            divisor: 10u64.pow(p as u32 + 1),
            base: 10,
        })
        .collect();
    cols.push(ColSpec {
        divisor: 1,
        base: 10,
    });
    cols
}

/// Builds `m:ss` pace columns (internal unit = seconds/km): tens-of-minutes
/// (`0..6`), ones-of-minutes, tens-of-seconds (`0..5`), ones-of-seconds.
/// Base-6 tens-of-seconds preserves monotonic odometer carry (`4:59` -> `5:00`
/// advances each strip forward by 1 instead of rewinding backwards).
pub fn pace_cols() -> Vec<ColSpec> {
    vec![
        ColSpec {
            divisor: 600,
            base: 7,
        },
        ColSpec {
            divisor: 60,
            base: 10,
        },
        ColSpec {
            divisor: 10,
            base: 6,
        },
        ColSpec {
            divisor: 1,
            base: 10,
        },
    ]
}

/// Formats `value` for ARIA readouts using column specs: e.g. `270` + [`pace_cols`]
/// + `":"` -> `"04:30"`, `10` + [`decimal_cols(2)`] + `"."` -> `"1.0"`,
/// `30` + [`int_cols(3)`] -> `"30"`.
pub fn format_units(value: u64, cols: &[ColSpec], sep: &str, sep_at: usize) -> String {
    let mut out = String::new();
    let keep_leading_zeros = sep == ":";
    let mut started = keep_leading_zeros;
    for (index, spec) in cols.iter().enumerate() {
        if index == sep_at && !sep.is_empty() {
            if !started {
                out.push('0');
                started = true;
            }
            out.push_str(sep);
        }
        let digit = ((value / spec.divisor) % spec.base) as u8;
        let is_last_int = if sep == "." {
            index + 1 == sep_at
        } else {
            index + 1 == cols.len()
        };
        if digit != 0 || started || is_last_int || (sep == "." && index >= sep_at) {
            started = true;
            out.push((b'0' + digit) as char);
        }
    }
    out
}

// RollingCounter: decrement-readout-increment control with odometer digit strips.
//
// Cumulative column targets: each column tracks `value / divisor` rather than
// the isolated digit (e.g. 1284 -> ones=1284, tens=128, hundreds=12). On 9->10,
// both columns advance +1 through a trailing duplicate '0' cell, avoiding any
// reverse rewind across intermediate digits.
//
// Per-column staggered springs: changes reach the least-significant column
// first and propagate leftward by `COUNTER_STAGGER_MS`, making carries read
// naturally. Supports single-click stepping, press-and-hold acceleration, and
// vertical pointer drag with momentum fling.
#[component]
pub fn RollingCounter(
    /// Controlled value in internal units (pace=s/km, decimal=tenths, int=raw).
    value: RwSignal<u64>,
    min: u64,
    max: u64,
    cols: Vec<ColSpec>,
    /// Separator inserted before column `sep_at` (`""` disables separator).
    #[prop(default = "")] sep: &'static str,
    #[prop(default = 0)] sep_at: usize,
    /// Single-click increment in internal units; switches to `hold_step` after 1.5s hold.
    #[prop(default = 1)] step: u64,
    #[prop(default = 10)] hold_step: u64,
    /// Digit viewport height in px (pace=32, param=24; scaled from Bencho's 46px by 0.70 / 0.52).
    #[prop(default = 24)] cell: u32,
    /// Digit font size in px.
    #[prop(default = 15)] font: u32,
    #[prop(default = "")] testid: &'static str,
    #[prop(default = "Count. Drag up or down to change it.")]
    label: &'static str,
) -> impl IntoView {
    let still = stillness();
    let cols = Rc::new(cols);
    let cols_len = cols.len();
    let val = Rc::new(Cell::new(value.get_untracked().clamp(min, max)));
    let strips: Vec<NodeRef<Span>> = (0..cols_len).map(|_| NodeRef::new()).collect();
    let strips = Rc::new(strips);
    let num_ref = NodeRef::<Div>::new();

    // Per-column spring state: `pos`/`vel`/`target` drive physics; `due`/`next`
    // hold pending staggered target timestamps and values.
    struct ColState {
        pos: f64,
        vel: f64,
        target: f64,
        due: Vec<f64>,
        next: Vec<f64>,
    }
    let state: Rc<RefCell<Vec<ColState>>> = Rc::new(RefCell::new(
        cols
            .iter()
            .map(|spec| {
                let n = (val.get() / spec.divisor) as f64;
                ColState {
                    pos: n,
                    vel: 0.0,
                    target: n,
                    due: Vec::new(),
                    next: Vec::new(),
                }
            })
            .collect(),
    ));

    // Imperative DOM paint: mutates `transform` and motion-blur `filter`
    // directly on strip nodes, bypassing Leptos reactive signal overhead.
    let paint: Rc<dyn Fn()> = Rc::new({
        let state = Rc::clone(&state);
        let strips = Rc::clone(&strips);
        let cols = Rc::clone(&cols);
        move || {
            let cols_state = state.borrow();
            for (p, col) in cols_state.iter().enumerate() {
                let Some(el) = strips[p].get() else { continue };
                let base = cols[p].base as f64;
                let m = ((col.pos % base) + base) % base;
                let smear = (col.vel.abs() * 2.4).min(3.0) * (COUNTER_BLUR / 50.0);
                let style = std::ops::Deref::deref(&el).style();
                let _ = style.set_property(
                    "transform",
                    &format!("translateY({:.2}px)", -m * f64::from(cell)),
                );
                if smear > 0.15 {
                    let _ = style.set_property("filter", &format!("blur({smear:.2}px)"));
                } else {
                    let _ = style.remove_property("filter");
                }
            }
        }
    });

    let loop_ = Rc::new(FrameLoop::new());
    // Separate rAF loop for fling deceleration: each fling tick invokes
    // `steps` -> `bump` -> `loop_.drive(...)`; sharing one FrameLoop would
    // clobber the fling stepper on the first bump.
    let fling_loop = Rc::new(FrameLoop::new());

    // Single value-mutation funnel: enqueues staggered targets (or snaps when
    // reduced motion is active) and updates the external `value` signal.
    let bump: Rc<dyn Fn(i64)> = {
        let val = Rc::clone(&val);
        let state = Rc::clone(&state);
        let cols = Rc::clone(&cols);
        let value = value;
        let loop_ = Rc::clone(&loop_);
        let paint = Rc::clone(&paint);
        Rc::new(move |delta: i64| {
            let next = (val.get() as i64 + delta).clamp(min as i64, max as i64) as u64;
            if next == val.get() {
                return;
            }
            val.set(next);
            value.set(next);
            let now_ms = performance_now();
            {
                let mut cols_state = state.borrow_mut();
                for (p, col) in cols_state.iter_mut().enumerate() {
                    let to = (next / cols[p].divisor) as f64;
                    if still {
                        col.pos = to;
                        col.target = to;
                        col.vel = 0.0;
                        col.due.clear();
                        col.next.clear();
                    } else {
                        // Stagger columns right-to-left so carries ripple upward.
                        let rank_from_right = cols_len - 1 - p;
                        col.due
                            .push(now_ms + rank_from_right as f64 * COUNTER_STAGGER_MS);
                        col.next.push(to);
                    }
                }
            }
            if still {
                paint();
            } else {
                let state = Rc::clone(&state);
                let cols_inner = Rc::clone(&cols);
                let paint_inner = Rc::clone(&paint);
                loop_.drive(move |dt| {
                    let (k, d) = spring_of(COUNTER_BOUNCE);
                    // Normalize dt to 60 Hz frames; exponential damping is frame-drop invariant.
                    let frame = dt * 60.0;
                    let now_ms = performance_now();
                    let mut busy = false;
                    {
                        let mut cols_state = state.borrow_mut();
                        for (p, col) in cols_state.iter_mut().enumerate() {
                            // Drain staggered targets whose activation timestamp has elapsed.
                            while col.due.first().is_some_and(|due| *due <= now_ms) {
                                col.due.remove(0);
                                col.target = col.next.remove(0);
                            }
                            if !col.due.is_empty() {
                                busy = true;
                            }
                            // Fast-forward distant columns by whole multiples of `base` so
                            // large jumps don't spin the ones strip endlessly while keeping
                            // strip phase aligned (including base-6 pace columns).
                            let gap = col.target - col.pos;
                            if gap.abs() > 24.0 {
                                let base = cols_inner[p].base as f64;
                                col.pos +=
                                    ((gap - gap.signum() * 24.0) / base).round() * base;
                            }
                            col.vel += (col.target - col.pos) * k * frame;
                            col.vel *= f64::powf(d, frame);
                            col.pos += col.vel * frame;
                            if (col.target - col.pos).abs() < 0.004 && col.vel.abs() < 0.004 {
                                col.pos = col.target;
                                col.vel = 0.0;
                            } else {
                                busy = true;
                            }
                        }
                    }
                    paint_inner();
                    busy
                });
            }
        })
    };

    // Sync external signal writes (including initial session hydration) through
    // `bump`. Internal `bump` updates `val` before `value.set`, so self-triggered
    // runs observe `target == cur` and short-circuit.
    {
        let bump = Rc::clone(&bump);
        let val = Rc::clone(&val);
        Effect::new(move |_| {
            let target = value.get().clamp(min, max);
            let cur = val.get();
            if target != cur {
                bump(target as i64 - cur as i64);
            }
        });
    }

    // Generation-stamped press-and-hold repeat: `release` bumps `hold_gen`,
    // causing any pending timer callback with a stale epoch to no-op cleanly
    // without tracking JS timer IDs.
    let hold_gen = Rc::new(Cell::new(0_u64));
    let hold_since = Rc::new(Cell::new(0.0_f64));
    let release: Rc<dyn Fn()> = {
        let hold_gen = Rc::clone(&hold_gen);
        Rc::new(move || hold_gen.set(hold_gen.get() + 1))
    };

    // Chained one-shot timers: 380ms initial delay, 90ms repeat accelerating to
    // 55ms after 900ms, switching from unit step to `hold_step` after 1.5s.
    fn schedule_repeat(
        dir: i64,
        epoch: u64,
        delay_ms: i32,
        bump: Rc<dyn Fn(i64)>,
        hold_gen: Rc<Cell<u64>>,
        hold_since: Rc<Cell<f64>>,
        hold_step: u64,
    ) {
        let Some(window) = web_sys::window() else { return };
        let bump2 = Rc::clone(&bump);
        let hg = Rc::clone(&hold_gen);
        let hs = Rc::clone(&hold_since);
        let cb = Closure::once_into_js(move || {
            if hg.get() != epoch {
                return; // Released — stale generation.
            }
            let held = performance_now() - hs.get();
            // Step by 1 initially, then jump to `hold_step` past 1.5s.
            let magnitude = if held > 1500.0 { hold_step.max(1) } else { 1 };
            bump2(dir * magnitude as i64);
            let next_delay = if held > 900.0 { 55 } else { 90 };
            schedule_repeat(dir, epoch, next_delay, bump2, hg, hs, hold_step);
        });
        let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(
            cb.unchecked_ref(),
            delay_ms,
        );
    }

    let press: Rc<dyn Fn(i64)> = Rc::new({
        let bump = Rc::clone(&bump);
        let hold_gen = Rc::clone(&hold_gen);
        let hold_since = Rc::clone(&hold_since);
        let release = Rc::clone(&release);
        move |dir: i64| {
            release();
            bump(dir * step.max(1) as i64);
            hold_since.set(performance_now());
            let epoch = hold_gen.get() + 1;
            hold_gen.set(epoch);
            schedule_repeat(
                dir,
                epoch,
                380,
                Rc::clone(&bump),
                Rc::clone(&hold_gen),
                Rc::clone(&hold_since),
                hold_step,
            );
        }
    });

    // Vertical drag: 1 step per DRAG_PX_PER_STEP; release coasts with 0.94/frame decay.
    struct Drag {
        y: f64,
        acc: f64,
        v: f64,
        t: f64,
    }
    let drag: Rc<RefCell<Option<Drag>>> = Rc::new(RefCell::new(None));
    const DRAG_PX_PER_STEP: f64 = 12.0; // Bencho PX=12

    let steps = {
        let bump = Rc::clone(&bump);
        Rc::new(move |acc: f64| -> f64 {
            let n = if acc > 0.0 {
                (acc / DRAG_PX_PER_STEP).floor()
            } else {
                (acc / DRAG_PX_PER_STEP).ceil()
            };
            if n != 0.0 {
                bump(n as i64);
            }
            acc - n * DRAG_PX_PER_STEP
        })
    };

    let on_down = {
        let drag = Rc::clone(&drag);
        let num_ref = num_ref.clone();
        let release = Rc::clone(&release);
        move |ev: PointerEvent| {
            release();
            if let Some(el) = num_ref.get() {
                let _ = el.set_pointer_capture(ev.pointer_id());
            }
            *drag.borrow_mut() = Some(Drag {
                y: f64::from(ev.client_y()),
                acc: 0.0,
                v: 0.0,
                t: performance_now(),
            });
        }
    };
    let on_move = {
        let drag = Rc::clone(&drag);
        let steps = Rc::clone(&steps);
        move |ev: PointerEvent| {
            let mut slot = drag.borrow_mut();
            let Some(g) = slot.as_mut() else { return };
            let now = performance_now();
            // Dragging upward increments the counter.
            let dy = g.y - f64::from(ev.client_y());
            g.y = f64::from(ev.client_y());
            let dt = (now - g.t).max(1.0);
            g.t = now;
            // EMA-smooth velocity so single-frame pointer jitter cannot trigger a fling.
            g.v = g.v * 0.6 + (dy / dt) * 0.4;
            g.acc = steps(g.acc + dy);
        }
    };
    let on_up = {
        let drag = Rc::clone(&drag);
        let num_ref = num_ref.clone();
        let steps = Rc::clone(&steps);
        let fling_loop = Rc::clone(&fling_loop);
        move |ev: PointerEvent| {
            let g = drag.borrow_mut().take();
            if let Some(el) = num_ref.get() {
                let _ = el.release_pointer_capture(ev.pointer_id());
            }
            let Some(g) = g else { return };
            if still {
                return;
            }
            // Suppress fling if the pointer paused for >90ms before release.
            let mut v = if performance_now() - g.t > 90.0 {
                0.0
            } else {
                g.v * 16.67
            };
            if v.abs() < 2.0 {
                return;
            }
            let mut acc = g.acc;
            let steps_inner = Rc::clone(&steps);
            fling_loop.drive(move |dt| {
                let frame = dt * 60.0;
                acc = steps_inner(acc + v * frame);
                v *= f64::powf(0.94, frame);
                v.abs() > 0.4
            });
        }
    };
    let on_cancel = {
        let drag = Rc::clone(&drag);
        let release = Rc::clone(&release);
        move |_ev: PointerEvent| {
            drag.borrow_mut().take();
            release();
        }
    };

    // Keyboard spinbutton semantics: ArrowUp/ArrowDown adjust by +-step.
    let on_key = {
        let bump = Rc::clone(&bump);
        move |ev: leptos::ev::KeyboardEvent| {
            let delta = match ev.key().as_str() {
                "ArrowUp" => step.max(1) as i64,
                "ArrowDown" => -(step.max(1) as i64),
                _ => return,
            };
            ev.prevent_default();
            bump(delta);
        }
    };

    // Defer initial paint by one rAF: Effects run synchronously before DOM mount,
    // so NodeRefs are unbound until the next frame and an immediate paint would
    // leave every strip stuck at 0.
    {
        let paint = paint.clone();
        Effect::new(move |_| {
            if let Some(window) = web_sys::window() {
                let paint = paint.clone();
                let cb = Closure::once_into_js(move || paint());
                let f: &js_sys::Function = cb.unchecked_ref();
                let _ = window.request_animation_frame(f);
            }
        });
    }

    let view_cols_owned = (*cols).clone();
    let view_cols_for_aria = (*cols).clone();
    let view_strips_owned = (*strips).clone();
    let view_value = value;
    // Static column DOM: value updates toggle `class:lit` without recreating
    // strip elements, preserving imperatively written `translateY` transforms.
    let cols_view = {
        let view_value = view_value.clone();
        view_cols_owned
            .iter()
            .enumerate()
            .map(|(p, spec)| {
                let strip_ref = view_strips_owned[p].clone();
                let digits: Vec<char> = (0..spec.base)
                    .map(|d| char::from(b'0' + d as u8))
                    .chain(std::iter::once('0'))
                    .collect();
                let is_tenths = sep == "." && p + 1 == cols_len;
                let lit_fn = move || {
                    if sep == ":" || is_tenths {
                        return true;
                    }
                    let shown_int = if sep == "." {
                        (view_value.get() / 10).to_string().len().max(1)
                    } else {
                        view_value.get().to_string().len()
                    };
                    if sep == "." {
                        p >= cols_len - 1 - shown_int
                    } else {
                        p >= cols_len.saturating_sub(shown_int)
                    }
                };
                let digits_view = digits
                    .into_iter()
                    .map(|d| view! { <span>{d}</span> })
                    .collect_view();
                let sep_here = (p == sep_at && !sep.is_empty()).then(|| {
                    let sep = sep;
                    view! { <span class="rct-sep">{sep}</span> }
                });
                view! {
                    <>
                        {sep_here}
                        <span class="rct-col" class:lit=lit_fn>
                            <span class="rct-strip" node_ref=strip_ref>
                                {digits_view}
                            </span>
                        </span>
                    </>
                }
            })
            .collect::<Vec<_>>()
    };
    let counter_style = format!("--rct-cell:{cell}px;--rct-font:{font}px");

    view! {
        <div
            class="rct"
            class:small=move || cell <= 24
            style=counter_style
            data-testid=testid
        >
            <button
                type="button"
                class="rct-btn"
                aria-label="Decrease"
                on:pointerdown={let press = Rc::clone(&press); move |_| press(-1)}
                on:pointerup={let release = Rc::clone(&release); move |_| release()}
                on:pointerleave={let release = Rc::clone(&release); move |_| release()}
                on:pointercancel={let release = Rc::clone(&release); move |_| release()}
                on:keydown={let bump = Rc::clone(&bump); move |ev: leptos::ev::KeyboardEvent| {
                    if ev.key() == "Enter" || ev.key() == " " {
                        ev.prevent_default();
                        bump(-1);
                    }
                }}
            >
                {/* Inline minus icon (matches Lucide minus without JS deps). */}
                <svg width="14" height="14" viewBox="0 0 24 24" fill="none"
                    stroke="currentColor" stroke-width="2.4" stroke-linecap="round">
                    <path d="M5 12h14" />
                </svg>
            </button>

            <div
                class="rct-num"
                node_ref=num_ref
                role="spinbutton"
                aria-valuenow=move || format_units(value.get(), &view_cols_for_aria, sep, sep_at)
                aria-valuemin=min
                aria-valuemax=max
                aria-label=label
                tabindex="0"
                on:keydown=on_key
                on:pointerdown=on_down
                on:pointermove=on_move
                on:pointerup=on_up
                on:pointercancel=on_cancel
            >
                {cols_view}
            </div>

            <button
                type="button"
                class="rct-btn"
                aria-label="Increase"
                on:pointerdown={let press = Rc::clone(&press); move |_| press(1)}
                on:pointerup={let release = Rc::clone(&release); move |_| release()}
                on:pointerleave={let release = Rc::clone(&release); move |_| release()}
                on:pointercancel={let release = Rc::clone(&release); move |_| release()}
                on:keydown={let bump = Rc::clone(&bump); move |ev: leptos::ev::KeyboardEvent| {
                    if ev.key() == "Enter" || ev.key() == " " {
                        ev.prevent_default();
                        bump(1);
                    }
                }}
            >
                <svg width="14" height="14" viewBox="0 0 24 24" fill="none"
                    stroke="currentColor" stroke-width="2.4" stroke-linecap="round">
                    <path d="M12 5v14M5 12h14" />
                </svg>
            </button>
        </div>
    }
}

// ---------- Wake slider ----------

const WAKE_BAR_H: f64 = 14.0; // Bencho H=20 -> x0.70
const WAKE_GAP: f64 = 4.0;
const WAKE_BAR_W: f64 = 3.0;

// WakeSlider: thumbless bar slider with a velocity-driven trailing wake.
//
// Each bar stores a scalar energy level that spikes when swept by the pointer
// (scaled via a saturating curve on pointer speed) and decays exponentially
// each frame. Bars swept earlier have decayed further, producing the wake
// organically. `scaleY` transforms are written directly to DOM nodes on each
// rAF tick while reactive signals only update lit state and numeric readout.
#[component]
pub fn WakeSlider(
    /// Controlled value in domain units (e.g. speed variation %).
    value: RwSignal<u64>,
    min: u64,
    max: u64,
    /// Number of vertical bars along the track (clamped to 12..=64).
    #[prop(default = 28)] bars: u32,
    /// Wake amplitude multiplier (0..=100).
    #[prop(default = 60)] wake: u32,
    /// Unit suffix rendered next to the numeric readout (e.g. "%").
    #[prop(default = "")] unit: &'static str,
    #[prop(default = "")] testid: &'static str,
    #[prop(default = "Value")]
    label: &'static str,
) -> impl IntoView {
    let n = bars.clamp(12, 64) as usize;
    let still = stillness();
    let track_ref = NodeRef::<Div>::new();
    let els: Vec<NodeRef<Span>> = (0..n).map(|_| NodeRef::new()).collect();
    let els = Rc::new(els);
    let loop_ = Rc::new(FrameLoop::new());

    struct WakeState {
        energy: Vec<f32>,
        down: bool,
        last_x: f64,
        last_t: f64,
        speed: f64,
        at: f64, // Normalized 0..=1 position kept outside reactive tracking.
    }
    let initial_frac = if max > min {
        (value.get_untracked().clamp(min, max) - min) as f64 / (max - min) as f64
    } else {
        0.0
    };
    let st: Rc<RefCell<WakeState>> = Rc::new(RefCell::new(WakeState {
        energy: vec![0.0; n],
        down: false,
        last_x: 0.0,
        last_t: 0.0,
        speed: 0.0,
        at: initial_frac,
    }));

    let paint_wake = {
        let els = Rc::clone(&els);
        move |energy: &[f32]| {
            for (i, e) in energy.iter().enumerate() {
                if let Some(bar) = els[i].get() {
                    // Peak bar height reaches 2.6x baseline at full wake energy.
                    let _ = std::ops::Deref::deref(&bar).style().set_property(
                        "transform",
                        &format!("scaleY({:.3})", 1.0 + f64::from(*e) * 1.6),
                    );
                }
            }
        }
    };

    // Advance to normalized position `f`, injecting wake energy into swept bars.
    let to: Rc<dyn Fn(f64, f64)> = {
        let st = Rc::clone(&st);
        let value = value;
        let loop_ = Rc::clone(&loop_);
        let paint_wake = paint_wake.clone();
        Rc::new(move |f: f64, speed: f64| {
            let f = f.clamp(0.0, 1.0);
            {
                let mut s = st.borrow_mut();
                let from = s.at;
                s.at = f;
                let a = (from * (n - 1) as f64).round() as usize;
                let b = (f * (n - 1) as f64).round() as usize;
                // Saturating velocity-to-energy curve (px/s), scaled by `wake`.
                let push = (1.0 - (-speed / 900.0).exp()) * (f64::from(wake) / 60.0);
                let (lo, hi) = (a.min(b), a.max(b));
                for (i, energy) in s.energy.iter_mut().enumerate() {
                    if i >= lo && i <= hi {
                        *energy = energy.max(push as f32);
                    }
                }
            }
            value.set(min + (f * (max - min) as f64).round() as u64);
            if still {
                let s = st.borrow();
                paint_wake(&s.energy);
            } else {
                let st2 = Rc::clone(&st);
                let paint2 = paint_wake.clone();
                loop_.drive(move |dt| {
                    let mut s = st2.borrow_mut();
                    let fall = (-dt * 6.5).exp() as f32;
                    let mut live = false;
                    for energy in s.energy.iter_mut() {
                        *energy *= fall;
                        if *energy < 0.002 {
                            *energy = 0.0;
                        } else {
                            live = true;
                        }
                    }
                    let snapshot = s.energy.clone();
                    drop(s);
                    paint2(&snapshot);
                    let down = st2.borrow().down;
                    live || down
                });
            }
        })
    };

    let frac_at = {
        let track_ref = track_ref.clone();
        move |client_x: f64| -> f64 {
            track_ref
                .get()
                .map(|el| {
                    let rect = el.get_bounding_client_rect();
                    (client_x - rect.left()) / rect.width().max(1.0)
                })
                .unwrap_or(0.0)
        }
    };

    let on_down = {
        let st = Rc::clone(&st);
        let to = Rc::clone(&to);
        let frac_at = frac_at.clone();
        let track_ref = track_ref.clone();
        move |ev: PointerEvent| {
            {
                let mut s = st.borrow_mut();
                s.down = true;
                s.last_x = f64::from(ev.client_x());
                s.last_t = performance_now();
                s.speed = 0.0;
            }
            if let Some(el) = track_ref.get() {
                let _ = el.set_pointer_capture(ev.pointer_id());
            }
            to(frac_at(f64::from(ev.client_x())), 0.0);
        }
    };
    let on_move = {
        let st = Rc::clone(&st);
        let to = Rc::clone(&to);
        let frac_at = frac_at.clone();
        move |ev: PointerEvent| {
            let speed = {
                let mut s = st.borrow_mut();
                if !s.down {
                    return;
                }
                let now = performance_now();
                let dt = ((now - s.last_t) / 1000.0).max(0.008);
                // EMA-smooth speed (px/s) so single-frame pointer jitter does not spike wake.
                let v = (f64::from(ev.client_x()) - s.last_x).abs() / dt;
                s.speed = s.speed * 0.5 + v * 0.5;
                s.last_x = f64::from(ev.client_x());
                s.last_t = now;
                s.speed
            };
            to(frac_at(f64::from(ev.client_x())), speed);
        }
    };
    let on_up = {
        let st = Rc::clone(&st);
        let track_ref = track_ref.clone();
        move |ev: PointerEvent| {
            st.borrow_mut().down = false;
            if let Some(el) = track_ref.get() {
                let _ = el.release_pointer_capture(ev.pointer_id());
            }
        }
    };
    let on_key = {
        let value = value;
        let to = Rc::clone(&to);
        move |ev: leptos::ev::KeyboardEvent| {
            let step = if ev.shift_key() { 10 } else { 1 };
            let next = match ev.key().as_str() {
                "ArrowRight" | "ArrowUp" => value.get().saturating_add(step),
                "ArrowLeft" | "ArrowDown" => value.get().saturating_sub(step),
                "Home" => min,
                "End" => max,
                _ => return,
            };
            ev.prevent_default();
            let f = if max > min {
                (next.clamp(min, max) - min) as f64 / (max - min) as f64
            } else {
                0.0
            };
            // Keyboard steps inject a modest synthetic velocity (600 px/s) for subtle wake feedback.
            to(f, 600.0);
        }
    };

    // FrameLoop closure lives for the page lifetime: Leptos `on_cleanup` requires
    // `Send`, which `wasm_bindgen::Closure` is not. Once settled the loop halts
    // cleanly, leaving only a small idle `Rc` ring (~100 B per remount).

    let bars_view = (0..n)
        .map(|i| {
            let bar_ref = els[i].clone();
            let value = value;
            view! {
                <WakeBar
                    bar_ref=bar_ref
                    lit=move || {
                        if max > min {
                            let v = value.get().clamp(min, max);
                            ((v - min) as f64 / (max - min) as f64 * (n - 1) as f64).round()
                                as usize
                                >= i
                        } else {
                            false
                        }
                    }
                />
            }
        })
        .collect::<Vec<_>>();

    view! {
        <div class="wks" data-testid=testid>
            <div
                class="wks-track"
                node_ref=track_ref
                role="slider"
                tabindex="0"
                aria-label=label
                aria-valuemin=min
                aria-valuemax=max
                aria-valuenow=move || value.get()
                style=format!(
                    "width:{}px;height:{}px",
                    n as f64 * (WAKE_BAR_W + WAKE_GAP) - WAKE_GAP,
                    WAKE_BAR_H * 2.6,
                )
                on:pointerdown=on_down
                on:pointermove=on_move
                on:pointerup=on_up.clone()
                on:pointercancel=on_up.clone()
                on:keydown=on_key
            >
                {bars_view}
            </div>
            <span class="wks-value">{move || format!("{}{}", value.get(), unit)}</span>
        </div>
    }
}

// ---------- Liquid toggle ----------

// LiquidToggle (reconstructed variant, no SVG goo filter):
// Single droplet that elongates along travel direction while thinning
// perpendicularly (`scaleY = 1 / scaleX`) to conserve area. Hover swell is
// composed into the same `transform` because CSS `scale` applies prior to
// `transform` and would shift the coordinate frame.
// Geometry scaled from 92x46 -> 52x26 (thumb 36->18, pad 5->4; ratio ~0.565).
const LIQ_TRACK: f64 = 52.0;
const LIQ_THUMB: f64 = 18.0;
const LIQ_PAD: f64 = (LIQ_TRACK / 2.0 - LIQ_THUMB) / 2.0; // 4px uniform inset on all sides.
const LIQ_SHUT_X: f64 = LIQ_PAD;
const LIQ_OPEN_X: f64 = LIQ_TRACK - LIQ_THUMB - LIQ_PAD;
const LIQ_MID_X: f64 = (LIQ_SHUT_X + LIQ_OPEN_X) / 2.0;
// Stretch tuning: divisor 700 matches the original 600 on 56px travel for 26px
// manual drag speeds (200..800 px/s), capped at 0.4.
const LIQ_STRETCH_DIV: f64 = 700.0;
const LIQ_STRETCH_CAP: f64 = 0.4;
// Settle spring mapped from framer-motion (stiffness=170, damping=21.5, mass=0.9,
// zeta~0.87) to 60 Hz frame-normalized parameters.
const LIQ_K: f64 = 0.10;
const LIQ_D: f64 = 0.78;

/// Controlled liquid toggle: parent owns state via `checked`/`on_change`; this
/// component manages pointer physics only. Crossing track midpoint flips
/// immediately during drag; zero-displacement press acts as click; Space/Enter
/// toggle via keyboard. Snaps without spring under `prefers-reduced-motion`.
#[component]
pub fn LiquidToggle(
    checked: Signal<bool>,
    /// Invoked on click, midpoint drag crossing, or keyboard activation.
    on_change: impl Fn(bool) + Copy + 'static,
    #[prop(default = "")] testid: &'static str,
    #[prop(default = "Toggle")]
    label: &'static str,
) -> impl IntoView {
    let still = stillness();
    let rail_ref = NodeRef::<Button>::new();
    let thumb_ref = NodeRef::<Span>::new();
    let x = Rc::new(Cell::new(if checked.get_untracked() {
        LIQ_OPEN_X
    } else {
        LIQ_SHUT_X
    }));
    let vel = Rc::new(Cell::new(0.0_f64));
    let swell = Rc::new(Cell::new(1.0_f64));
    let held = RwSignal::new(false);
    let hot = RwSignal::new(false);
    let loop_ = Rc::new(FrameLoop::new());

    // Active drag state: `(pointer_id, grab_offset, moved)`.
    let grip: Rc<RefCell<Option<(i32, Option<f64>, bool)>>> = Rc::new(RefCell::new(None));

    // Compose translation, velocity stretch, and hover swell into one transform.
    let paint = {
        let thumb_ref = thumb_ref.clone();
        let x = Rc::clone(&x);
        let vel = Rc::clone(&vel);
        let swell = Rc::clone(&swell);
        move || {
            let Some(el) = thumb_ref.get() else { return };
            // Conserve droplet area (`scaleX * scaleY = swell^2`).
            let stretch = 1.0
                + (vel.get().abs() / LIQ_STRETCH_DIV).min(LIQ_STRETCH_CAP) * (36.0 / 100.0);
            let s = swell.get();
            let _ = std::ops::Deref::deref(&el).style().set_property(
                "transform",
                &format!(
                    "translateX({:.2}px) scaleX({:.3}) scaleY({:.3})",
                    x.get(),
                    stretch * s,
                    s / stretch,
                ),
            );
        }
    };

    // Settle loop: tracks `checked` whenever the pointer does not hold the thumb.
    {
        let x = Rc::clone(&x);
        let vel = Rc::clone(&vel);
        let swell = Rc::clone(&swell);
        let loop_ = Rc::clone(&loop_);
        let paint = paint.clone();
        Effect::new(move |_| {
            let on = checked.get();
            if still {
                x.set(if on { LIQ_OPEN_X } else { LIQ_SHUT_X });
                vel.set(0.0);
                swell.set(if hot.get_untracked() && on { 1.035 } else { 1.0 });
                // Defer initial paint by 1 rAF so NodeRefs are bound after DOM mount.
                if let Some(window) = web_sys::window() {
                    let paint = paint.clone();
                    let cb = Closure::once_into_js(move || paint());
                    let f: &js_sys::Function = cb.unchecked_ref();
                    let _ = window.request_animation_frame(f);
                }
                return;
            }
            let x2 = Rc::clone(&x);
            let vel2 = Rc::clone(&vel);
            let swell2 = Rc::clone(&swell);
            let paint2 = paint.clone();
            loop_.drive(move |dt| {
                let on_now = checked.get_untracked();
                let target = if on_now { LIQ_OPEN_X } else { LIQ_SHUT_X };
                let swell_target = if hot.get_untracked() && on_now { 1.035 } else { 1.0 };
                let frame = (dt * 60.0).clamp(0.2, 2.5);
                if !held.get_untracked() {
                    // Spring pursues `checked`; yields immediately while held by pointer.
                    let mut v = vel2.get();
                    let mut px = x2.get();
                    v += (target - px) * LIQ_K * frame;
                    v *= f64::powf(LIQ_D, frame);
                    px += v * frame;
                    if (target - px).abs() < 0.02 && v.abs() < 0.02 {
                        px = target;
                        v = 0.0;
                    }
                    vel2.set(v);
                    x2.set(px);
                }
                let s = swell2.get();
                swell2.set(s + (swell_target - s) * (frame * 0.25).min(1.0));
                paint2();
                let settled = !held.get_untracked()
                    && (target - x2.get()).abs() < 0.02
                    && vel2.get().abs() < 0.02
                    && (swell_target - swell2.get()).abs() < 0.001;
                !settled
            });
        });
    }

    // Map client X into rail-local coordinates, compensating for any ancestor CSS scale.
    let local_x = {
        let rail_ref = rail_ref.clone();
        move |client_x: f64| -> f64 {
            rail_ref
                .get()
                .map(|el| {
                    let rect = el.get_bounding_client_rect();
                    let scale = rect.width() / f64::from(el.offset_width()).max(1.0);
                    (client_x - rect.left()) / if scale > 0.0 { scale } else { 1.0 }
                })
                .unwrap_or(0.0)
        }
    };

    let on_down = {
        let grip = Rc::clone(&grip);
        let rail_ref = rail_ref.clone();
        let held = held;
        move |ev: PointerEvent| {
            // Defer grab offset capture until first pointermove so pressing off-thumb
            // never teleports the droplet across the rail.
            *grip.borrow_mut() = Some((ev.pointer_id(), None, false));
            held.set(true);
            if let Some(el) = rail_ref.get() {
                let _ = el.set_pointer_capture(ev.pointer_id());
            }
        }
    };
    let on_move = {
        let grip = Rc::clone(&grip);
        let x = Rc::clone(&x);
        let vel = Rc::clone(&vel);
        let checked = checked;
        let on_change = on_change;
        move |ev: PointerEvent| {
            let flip = {
                let mut slot = grip.borrow_mut();
                let Some((id, grab, moved)) = slot.as_mut() else {
                    return;
                };
                if *id != ev.pointer_id() {
                    return;
                }
                let at = local_x(f64::from(ev.client_x()));
                if grab.is_none() {
                    // Anchor grab offset to current droplet x so the first move has zero jump.
                    *grab = Some(at - x.get());
                }
                let next = (at - grab.unwrap_or(0.0)).clamp(LIQ_SHUT_X, LIQ_OPEN_X);
                if (next - x.get()).abs() > 0.4 {
                    *moved = true;
                }
                // Record per-event delta before mutating `x` to feed directional stretch.
                vel.set(next - x.get());
                x.set(next);
                // Flip live as soon as the droplet crosses the midpoint.
                let past = next > LIQ_MID_X;
                past != checked.get_untracked()
            };
            if flip {
                on_change(!checked.get_untracked());
            }
        }
    };
    // Suppress duplicate synthetic `click` events after direct `pointerup`,
    // while still honoring clicks forwarded from an enclosing `<label>`.
    let pointer_handled = Rc::new(Cell::new(false));
    let on_up = {
        let grip = Rc::clone(&grip);
        let rail_ref = rail_ref.clone();
        let held = held;
        let checked = checked;
        let on_change = on_change;
        let pointer_handled = Rc::clone(&pointer_handled);
        move |ev: PointerEvent| {
            let g = grip.borrow_mut().take();
            if let Some(el) = rail_ref.get() {
                let _ = el.release_pointer_capture(ev.pointer_id());
            }
            let Some((_, _, moved)) = g else { return };
            pointer_handled.set(true);
            // Zero-displacement press toggles like a standard click.
            if !moved {
                on_change(!checked.get_untracked());
            }
            held.set(false);
        }
    };
    let on_click = {
        let pointer_handled = Rc::clone(&pointer_handled);
        let checked = checked;
        let on_change = on_change;
        move |_ev: leptos::ev::MouseEvent| {
            if pointer_handled.replace(false) {
                return;
            }
            on_change(!checked.get_untracked());
        }
    };
    let on_key = {
        let checked = checked;
        let on_change = on_change;
        move |ev: leptos::ev::KeyboardEvent| {
            if ev.key() != " " && ev.key() != "Enter" {
                return;
            }
            ev.prevent_default();
            on_change(!checked.get_untracked());
        }
    };

    // FrameLoop closure lives for the page lifetime: Leptos `on_cleanup` requires
    // `Send`, which `wasm_bindgen::Closure` is not. Once settled the loop halts
    // cleanly, leaving only a small idle `Rc` ring (~100 B per remount).

    view! {
        <div class="liq-well">
            <button
                type="button"
                class="lq-sw"
                node_ref=rail_ref
                data-testid=testid
                data-on=move || checked.get().to_string()
                role="switch"
                aria-checked=move || checked.get().to_string()
                aria-label=label
                on:pointerdown=on_down
                on:pointermove=on_move
                on:pointerup=on_up.clone()
                on:pointercancel=on_up.clone()
                on:click=on_click
                on:pointerenter=move |_| hot.set(true)
                on:pointerleave=move |_| hot.set(false)
                on:keydown=on_key
            >
                <span class="lq-blobs" aria-hidden="true">
                    <span class="lq-thumb" node_ref=thumb_ref style="--liq-thumb:18px" />
                </span>
            </button>
        </div>
    }
}


/// Single wake bar — separate component to give `class:lit` an explicit `Send + Sync` boundary.
#[component]
fn WakeBar(bar_ref: NodeRef<Span>, lit: impl Fn() -> bool + Send + Sync + 'static) -> impl IntoView {
    view! { <span class="wks-bar" node_ref=bar_ref class:lit=lit /> }
}
