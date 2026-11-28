//! runst widgets — Bencho 交互组件的 Leptos 0.8 CSR 移植 (MIT, bencho.dev/licence)。
//!
//! 原版为 React + framer-motion; 此处按行为 1:1 移植, spring 数学取自
//! RollingCounter 随附的 lab/spring (帧化 dt: 阻尼按 `d^dt` 衰减, 掉帧等价)。
//! 尺寸从 Bencho 的 46px 基准缩到 runst 32px 控件体系, 缩放比在常量处注明。
//! Bencho 设计 token 一律映射 runst 既有 token (styles.css `--ink/--surface-*`
//! 等), 组件自身不定义全局变量。rAF 循环: 状态在 Rc/RefCell, 帧闭包存于组件级
//! slot 并自续帧, 需要继续才续 — 与原版"安定即停车"一致; on_cleanup 丢弃闭包
//! 斩断 Loop→Closure→Loop 的 Rc 环。
//!
//! - [`RollingCounter`] — 里程计数字: 列进位/错峰/长按加速/竖拖惯性。
//!   列规格自由: 整数 ([`int_cols`])、一位小数 ([`decimal_cols`])、配速 m:ss
//!   (60 秒进位的非十进制列, [`pace_cols`])。
//! - [`WakeSlider`] — 无拇指条形滑条: 拖快了扫过的条带弹起回落 (速度尾迹)。
//! - [`LiquidToggle`] — 液滴开关: 单体沿运动方向拉伸 (面积守恒) + hover 鼓起;
//!   受控模式 (`checked` + `on_change`), 不需要 goo filter (原 RECONSTRUCTED 版)。

use std::cell::Cell;
use std::cell::RefCell;
use std::rc::Rc;

use leptos::ev::PointerEvent;
use leptos::html::{Button, Div, Span};
use leptos::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;

// ---------- 共享: spring 与 rAF ----------

/// 读一次的偏好, 不是实时输入 — 与 Bencho 的 wheel/pill nav 同款。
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

/* ── 一只 spring, 供一切会安定的东西 ─────────────────────────
   数学在这只 bench 上被手工誊过两次 (湿度轮、亮度列), 五份就是
   政策问题, 所以抽出来。帧数而非毫秒: `dt` 以 1/60 秒计, 阻尼用
   `d` 的 `dt` 次幂而非相乘 — 掉一帧和掉两帧衰减同样的能量, 这是
   忙页面上最难看见的那类 bug。值安定后循环自停车。 */
/* 0..100 拆成 spring 真正用的两个数: 50 是原版 Humidity/Brightness
   的调音点。两端都可用: 0 = 慢重仍到达, 100 = 快且可见过冲。 */
/// 返回 (stiffness: 被拉向目标多硬, decay: 每帧速度存活多少)。
const fn spring_of(tune: f64) -> (f64, f64) {
    (0.08 + (tune / 100.0) * 0.16, 0.62 + (tune / 100.0) * 0.2)
}

/// 计数器手感 (Bencho 默认): bounce=45 / stagger=45ms / blur=50。
const COUNTER_BOUNCE: f64 = 45.0;
const COUNTER_STAGGER_MS: f64 = 45.0;
const COUNTER_BLUR: f64 = 50.0;

/// 组件级 rAF 循环。`drive` 投递步进函数, 返回 false 自停车; 已在跑时只
/// 替换步进函数 (下一帧生效), 防双循环。`stop` 丢闭包停车, 同时斩断
/// Loop→Closure→Loop 的 Rc 环 (组件销毁时调用)。
struct FrameLoop {
    inner: Rc<LoopInner>,
}

struct LoopInner {
    running: Cell<bool>,
    last_now: Cell<Option<f64>>,
    step: RefCell<Option<Box<dyn FnMut(f64) -> bool>>>,
    /* drive 的挂起替换: 帧回调持有 step 借锁期间, 事件回调里的 drive
       (bump/拖动) 若直接 borrow_mut 会 RefCell 已借 panic → 整个 wasm 崩。
       所以 drive 只写 pending + 置换标志, 帧回调开头先落锁再跑步进。 */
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
            /* rAF 回调入参 now 是 DOMHighResTimeStamp (ms), 必须换算成帧间隔 dt (s),
               并夹在 [1ms, 50ms] 防切后台回来 dt 爆炸或同时间戳为 0。 */
            let dt = match inner.last_now.get() {
                Some(prev) => ((now - prev) / 1000.0).clamp(0.001, 0.05),
                None => 1.0 / 60.0,
            };
            inner.last_now.set(Some(now));
            /* 先落挂起的替换 — 见 LoopInner.pending 注释 */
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

/// 列定义: 目标 = `value / divisor` (累计计数), 显示 `计 % base` 位的数字。
/// 十进制列 base=10; 配速秒十位 base=6 (0..5 循环), 分钟十位 base=7 (0..6)。
#[derive(Clone, Copy)]
pub struct ColSpec {
    pub divisor: u64,
    pub base: u64,
}

/// 整数 `places` 位 (最高位在前)。
pub fn int_cols(places: usize) -> Vec<ColSpec> {
    (0..places)
        .rev()
        .map(|p| ColSpec {
            divisor: 10u64.pow(p as u32),
            base: 10,
        })
        .collect()
}

/// 一位小数 (内部计数 = 十分之一单位): `int_places` 位整数 + 末位十分位。
/// 整数列 divisor = 10^(p+1) — 内部计数带 ×10 偏移 (v=10 ⇒ "1.0")。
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

/// 配速 m:ss (值 = 秒/公里): 分十 (0..6) / 分个 / 秒十 (0..5) / 秒个。
/// 秒十位 60 秒一循环所以是六进制列 — 累计计数语义下 4:59→5:00 仍是
/// "各列各再进一步", 永远不会有一条带倒退穿过八个数字去归零。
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

/// 按列规格格式化 (aria 读数): 例 270 秒 + [`pace_cols`] + ":" → "04:30",
/// 10 + [`decimal_cols(2)`] + "." → "1.0", 30 + [`int_cols(3)`] → "30"。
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

/* ══ Rolling counter ══════════════════════════════════════
   一条减号—数字—加号。每位数字是一条 0..9 的带子隔着窗看,
   数字变化时带子像里程计一样滚到新数字。

   ── 每列计数, 不是显示 ────────────────────────────────
   一列的目标不是它的数字而是值里含多少整十整百: 1284 的个位
   列目标 1284, 十位 128, 百位 12。所以 9→10 是个位列向前再进
   一步 (9→0) 同时十位前进一步 — 不会有一条带子倒退穿过八个
   数字去归零。带子是 0..9 再补一个 0, 位置取模十。

   ── 每列一只 spring, 依次出发 ─────────────────────────
   变化先到个位, 左边各列晚一点 (Stagger) — 进位读起来像进位,
   沿数字向上传递, 而不是整行同时跳。

   ── 三种改法 ─────────────────────────────────────────
   按按钮走一步; 按住则重复, 越按越快步子越大。或直接抓着数字
   竖拖, 每几像素一步; 松手时还在动就保持滚动并慢慢耗尽。 */
#[component]
pub fn RollingCounter(
    /// 受控值 (内部计数单位: 配速=秒, 一位小数=十分之一, 整数=自身)。
    value: RwSignal<u64>,
    min: u64,
    max: u64,
    cols: Vec<ColSpec>,
    /// 列间分隔符, 插在第 `sep_at` 列前 ("" = 无分隔)。
    #[prop(default = "")] sep: &'static str,
    #[prop(default = 0)] sep_at: usize,
    /// 一次点击的步进 (内部单位); 按住 1.5s 后换 `hold_step`。
    #[prop(default = 1)] step: u64,
    #[prop(default = 10)] hold_step: u64,
    /// 数字窗高 (px): 配速 32 / 参数行 24 (Bencho 原值 46 → ×0.70 / ×0.52)。
    #[prop(default = 24)] cell: u32,
    /// 数字字号 (px)。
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

    /* 列 spring 状态: due/next 是错峰队列, pos/vel 是弹簧内部量。 */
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

    /* ── 绘制: transform + 运动模糊直写 style, 不经响应式 ── */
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
    /* 甩手惯性用独立循环: fling 每帧调 steps → bump → 驱动 spring loop_,
       若共用同一只 FrameLoop 会被 bump 的 spring 步进顶掉。 */
    let fling_loop = Rc::new(FrameLoop::new());

    /* ── bump: 唯一改数入口。due/next 错峰排队, still 时直达 ── */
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
                        /* 各列自个位向左错峰出发 — 进位读起来像进位 */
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
                    /* 帧化: dt 以 1/60s 计, 阻尼取幂 — 掉帧等价 */
                    let frame = dt * 60.0;
                    let now_ms = performance_now();
                    let mut busy = false;
                    {
                        let mut cols_state = state.borrow_mut();
                        for (p, col) in cols_state.iter_mut().enumerate() {
                            /* 等到轮次的错峰目标 */
                            while col.due.first().is_some_and(|due| *due <= now_ms) {
                                col.due.remove(0);
                                col.target = col.next.remove(0);
                            }
                            if !col.due.is_empty() {
                                busy = true;
                            }
                            /* 离家太远的列先整 base 跳大半程 — 观感相同, 一甩
                               不会让个位空转一秒钟 (配速秒十位 base=6 保持同相位) */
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

    /* 外部 set → 动画过去 (初值来自会话 settings 时也走这里)。
       bump 内部先更新 val 再 set(value), 因此内部改动到此处 target==val 直接跳过。 */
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

    /* ── 按住重复: 世代号作废制 — release 只 +1 世代, 已排定的
       回调醒来发现世代不符即静默退出, 无需持有定时器句柄 ── */
    let hold_gen = Rc::new(Cell::new(0_u64));
    let hold_since = Rc::new(Cell::new(0.0_f64));
    let release: Rc<dyn Fn()> = {
        let hold_gen = Rc::clone(&hold_gen);
        Rc::new(move || hold_gen.set(hold_gen.get() + 1))
    };

    /* 重复调度: 每次都新的一次性闭包, 首延 380ms, 之后 90→55ms 加速,
       1.5s 后步子从 1 换 hold_step — 与原版语义一致。 */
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
                return; // 已松手 — 世代作废
            }
            let held = performance_now() - hs.get();
            /* 个位先行, 一秒半后换大步 */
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

    /* 竖拖: 每几像素一步; 松手带惯性, 0.94/帧衰减直到慢于阈值。 */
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
            /* 向上为加 */
            let dy = g.y - f64::from(ev.client_y());
            g.y = f64::from(ev.client_y());
            let dt = (now - g.t).max(1.0);
            g.t = now;
            /* 平滑: 一帧抖动伪造不出甩动 */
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
            /* 松手前已停的手什么都没抛 */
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

    /* 键盘: spinbutton 语义, 上下箭头 ±step。 */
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

    /* 首绘 — 推一帧执行: Effect 同步跑时 view 还没挂载, NodeRef 未连接,
       直接 paint 会空转, 里程计停在全 0。 */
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
    /* 列是静态 JSX (React 原版同款): 值变化只更新 data-on 类, 不重建 DOM —
       否则 strip 的 transform 每次被抹掉, 里程计永远停在带首。 */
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
                {/* Minus (无 npm/lucide — 内联 SVG, lucide minus 同形) */}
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

const WAKE_BAR_H: f64 = 14.0; // Bencho H=20 → ×0.70
const WAKE_GAP: f64 = 4.0;
const WAKE_BAR_W: f64 = 3.0;

/* ══ Wake slider ══════════════════════════════════════════
   没有拇指的滑条: 一排细条, 值之前是实色、之后是淡色, 读数在
   旁边。沿条任意位置拖。慢拖条只是被点亮; 拖快了值扫过的每根
   条都弹起, 越快越高, 然后回落 — 手留下的尾迹。

   ── 每根条存一点能量 ─────────────────────────────────
   值越过一根条时, 它从拖速里取能量。每帧所有能量同率衰减, 所
   以越早被扫过的条落得越低: 最高的永远在手边, 身后一路衰减。
   那道衰减本身就是尾迹; 什么都不必画。

   ── 写, 而不是渲染 ───────────────────────────────────
   高度每帧都变, 所以直接写每根条的 transform。值变化时才渲染 —
   读数与颜色需要它 — 而循环只在还有条带着能量时运行。 */
#[component]
pub fn WakeSlider(
    /// 受控值 (真实单位, 如波动 %)。
    value: RwSignal<u64>,
    min: u64,
    max: u64,
    /// 轨道条数 (12..64)。
    #[prop(default = 28)] bars: u32,
    /// 尾迹高度 0..100。
    #[prop(default = 60)] wake: u32,
    /// 读数单位后缀 (如 "%")。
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
        at: f64, // 值的分数形式, 不让响应式碍事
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
                    /* 旋钮顶点处最高 2.6 倍 */
                    let _ = std::ops::Deref::deref(&bar).style().set_property(
                        "transform",
                        &format!("scaleY({:.3})", 1.0 + f64::from(*e) * 1.6),
                    );
                }
            }
        }
    };

    /* ── 移到分数位置, 扫过的条带进尾迹 ── */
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
                /* 力度: 拖速 (px/s) 过饱和曲线, 再乘旋钮 */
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
                /* px/s; 平滑让一帧抖动伪造不出甩动 */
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
            /* 按键是一次小而快的步: 留一点尾迹 (原版 600 px/s) */
            to(f, 600.0);
        }
    };

    /* 循环闭包泄漏到页面生命周期 (与 init_map_when_ready 的 map 回调同款):
       on_cleanup 要求 Send, 而 web_sys 闭包不是; 自停车后 slot 空置,
       每次组件重建只余 ~百字节的 Rc 环, 可接受。 */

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

/* ══ 液滴开关 (RECONSTRUCTED 版, 无 goo) ════════════════════
   单一液滴: 拉伸沿运动方向、垂直方向变薄, 面积守恒 — 弹性在运
   动物体的形状里, 身后什么都不留。hover 鼓起写进同一个
   transform (CSS `scale` 属性先于 transform 应用, 会挤坐标系让
   液滴漂移 — 原版注释的教训)。
   尺寸: 92×46 → 52×26 (thumb 36→18, pad 5→4), 缩放比 ≈ 0.565。 */
const LIQ_TRACK: f64 = 52.0;
const LIQ_THUMB: f64 = 18.0;
const LIQ_PAD: f64 = (LIQ_TRACK / 2.0 - LIQ_THUMB) / 2.0; // 4 — 两端与上下同一道空隙
const LIQ_SHUT_X: f64 = LIQ_PAD;
const LIQ_OPEN_X: f64 = LIQ_TRACK - LIQ_THUMB - LIQ_PAD;
const LIQ_MID_X: f64 = (LIQ_SHUT_X + LIQ_OPEN_X) / 2.0;
/* 拉伸调音: 原 600 (56px 行程, 峰速 ~150px/s → 峰值 1.09@stretch36);
   26px 行程手动拖速常见 200..800 px/s, 除数 700 同观感, 上限 0.4。 */
const LIQ_STRETCH_DIV: f64 = 700.0;
const LIQ_STRETCH_CAP: f64 = 0.4;
/* settle spring: 原 framer 170/21.5/mass .9 (zeta≈0.87, 到位带一点让,
   无硬停)。映射到帧化 spring: k=0.10 / d=0.78。 */
const LIQ_K: f64 = 0.10;
const LIQ_D: f64 = 0.78;

/// 受控液滴开关: 状态归父级 (`checked`/`on_change`), 组件只管手感。
/// 拖动中过中线即翻转 (轨道在指下作答), 未位移的按压是点击翻转;
/// 键盘空格/回车等同点击。`prefers-reduced-motion` 时瞬移不弹。
#[component]
pub fn LiquidToggle(
    checked: Signal<bool>,
    /// 翻转回调 (点击/拖过中线/键盘)。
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

    /* (pointer id, 抓取偏移, 是否位移过) */
    let grip: Rc<RefCell<Option<(i32, Option<f64>, bool)>>> = Rc::new(RefCell::new(None));

    /* ── 涂抹: 一个 transform 同时承载位置/拉伸/鼓起 ── */
    let paint = {
        let thumb_ref = thumb_ref.clone();
        let x = Rc::clone(&x);
        let vel = Rc::clone(&vel);
        let swell = Rc::clone(&swell);
        move || {
            let Some(el) = thumb_ref.get() else { return };
            /* 面积守恒: scaleY = 1/scaleX (鼓起作为乘子在外) */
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

    /* ── settle: 位置听 `checked` 的, 但只在没被手指持有的时候 ── */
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
                /* 首绘推一帧 — 同 counter, Effect 同步跑时 DOM 未挂 */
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
                    /* 位置弹簧追 checked; held 时弹簧让位, 手指拥有拇指 */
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

    /* 拖动坐标 → 轨道本地 x (组件被缩放时的补偿, 同原版 local()) */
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
            /* 偏移在第一次 MOVE 才取 — 按下即取会让非拇指按压"瞬移"
               整个行程 (原版注释: 测得两帧间 46px)。 */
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
                    /* 偏移取自液滴当前所在 — 第一个 move 因此位移为零,
                       拖动永远从液滴实际位置出发 */
                    *grab = Some(at - x.get());
                }
                let next = (at - grab.unwrap_or(0.0)).clamp(LIQ_SHUT_X, LIQ_OPEN_X);
                if (next - x.get()).abs() > 0.4 {
                    *moved = true;
                }
                /* 速度取真实位移 (写 x 之前的差), 供拉伸用 */
                vel.set(next - x.get());
                x.set(next);
                /* 过中线即翻转, 不等松手 — 轨道在指下作答 */
                let past = next > LIQ_MID_X;
                past != checked.get_untracked()
            };
            if flip {
                on_change(!checked.get_untracked());
            }
        }
    };
    /* 区分直接点按开关 (pointerup 已处理) 与点击外层 <label> 触发的合成 click */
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
            /* 没有位移的按压是 CLICK — 开关必须仍是开关 */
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

    /* 循环闭包泄漏到页面生命周期 (与 init_map_when_ready 的 map 回调同款):
       on_cleanup 要求 Send, 而 web_sys 闭包不是; 自停车后 slot 空置,
       每次组件重建只余 ~百字节的 Rc 环, 可接受。 */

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


/// 单根尾迹条 — 独立组件形态, 让 class:lit 闭包的 Send/Sync 边界显式化。
#[component]
fn WakeBar(bar_ref: NodeRef<Span>, lit: impl Fn() -> bool + Send + Sync + 'static) -> impl IntoView {
    view! { <span class="wks-bar" node_ref=bar_ref class:lit=lit /> }
}
