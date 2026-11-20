# ROADMAP — v2 (2026-11-19 用户指令修订)

> **方向已定** (权威记录: decisions-open.md 附录 B): 最终形态 = **风格美观简洁的 GUI**;
> 可以用 Rust 编写的**统一用 Rust**, 实在瓶颈保留原语言 (Kotlin LSPatch 模块不可 Rust 化;
> 地图渲染件视 GUI 选型); **先保证功能全覆盖**, UI 美化与功能扩展延后 (M4)。
> v1 草案 (M1/M2/M3 骨架) 存档于 git 历史 (`7507357`)。

## 语言策略 (用户指令落地)

| 部件 | 语言 | 说明 |
|---|---|---|
| 内核 (状态机/注入/预置/守卫/看门狗/HTTP API) | **Rust** | 全部重写 |
| GUI 前端 | **Rust 优先** | 框架选型 = D5 (2026-11-19 问询中); 若选 Web 栈, 地图组件 (Leaflet) 是唯一保留的 JS 件 |
| LSPatch 模块 (GpsFeed/StepHook/FaceHook/DeviceHook) | **Kotlin 保留** | 手机内 Xposed 环境, Rust 不可达; 键位协议冻结 (protocol.md §3) |
| 旧 Python/JS/bash | **退役** | M3 完成功能对等后退役; 迁移期 paceghost 原页面继续兜底生产 |

## 总览

| 期 | 主题 | 出口判据 |
|---|---|---|
| M1 | Rust 内核单设备链路 + 最小 GUI 骨架 | 一台真机端到端: 导入→connect→settings→start→playing→stop 干净收尾; GUI 能看状态/控单设备 |
| M2 | 多设备状态机 (所有权+冲突) + 预置/守卫/看门狗 | ≥2 台真机并行; pitfalls #R7/#R8/#R9 结构性消失; 一键开跑/停止流水线等价 |
| M3 | 全功能 GUI + 脚本退役 | 功能对等全覆盖: RS 页 + 控制台全部能力进 GUI; scripts/ 退役; 日常零 bash |
| M4 | (延后) UI 美化 + 功能扩展 | 用户验收美观度; cron 定时跑 / 额度跟踪 / 跑步历史 |

工作方式: 每期开工前 plan mode 出实现计划过审; 实现按 rust-best-practices, 行为迁移对照
reference/ 快照 (rust-port 流程), 每期收尾 rust-review; **真机验收是硬 DoD**。

---

## M1 — Rust 内核单设备链路 + 最小 GUI 骨架

**目标**: Rust 复刻 RS 单实例注入链路 (运动学以 Motion 为唯一基准, pitfalls #R14 裁决),
同时立起 GUI 外壳让"看状态/控制"可用 (不美观不扣分, 美化在 M4)。

**涉及模块** (crate 布局在 plan mode 细化):
- `kernel/inject` — InjectChannel trait + TestProvider / Settings 两实现 (protocol.md §2)
- `kernel/adb` — 子进程封装: 参数列表调用/超时/健康检查/错误归类 (统一 pitfalls #R4 两套标准)
- `kernel/motion` — haversine/interpolate/offset/bearing (gpx.py) + Motion + _LateralNoise + route_points
- `kernel/gpx` — 解析与防护 (web.py:18-29 等价: 2MB/DOCTYPE/ENTITY)
- `kernel/state` — 单设备状态机 (idle→connecting→ready→playing→paused→completed→error, 1:1;
  **jrgps_feed 是状态机衍生量**, 修 pitfalls #R7)
- `api` — HTTP API (RS `/api/*` 语义 1:1, D2 推荐默认; GUI 与脚本共用)
- `gui` — 最小骨架: 设备状态卡 + 路线导入 + connect/settings/start/pause/stop

**验收标准** (真机: vivo testprovider 与 huawei settings 各一遍):
1. 导入 reference/config/*.gpx → route 校验行为与 RS 一致 (含 400 语义)
2. connect 探测 mode 正确; diagnostics.mode/injections 字段对齐
3. settings 模式: `settings get global jrpos` 每秒变化且 8 位小数格式精确一致
4. testprovider 模式: dumpsys location 可见 test provider 与坐标更新
5. app 侧蓝点绕圈、开始跑步按钮可用、窗口内跑步记录有效
6. stop → `jrgps_feed=0` + `jrpos` 删除; testprovider 拆 provider + 还原 appops
7. pause/start/stop/error 各转移与 RS 逐条对照 (含 playing 时 route/settings 400)
8. GUI 骨架可用: 状态/控制可达, 不要求美观

**依赖决策**: D1 (单守护进程 — 由"统一 Rust"指令推导), D4 (双通道并行 — 推荐默认),
D10 (键位冻结), D14 (Motion 基准 — 推荐默认)。

## M2 — 多设备状态机 + 预置/守卫/看门狗 + 接入状态机

> **状态**: ✅ **已关闭 (2026-11-20)** — 实现完成 (141 测试全绿) + vivo 真机 DoD 全过
> (接入状态机 10 步/看门狗自愈实测/人脸管线/409 冲突/手机侧虚拟定位与路线适配确认)。
> 双设备并行项待 huawei 空闲时补测 (vivo 单设备路径已覆盖全部核心机制)。
> 真机记录: `docs/M2-ACCEPTANCE.md`。

**目标**: DeviceManager 独占所有权; 预置/守卫/桥/看门狗任务化进内核;
**设备接入状态机** — 用户 2026-11-19 明确的最终期望: "不同设备开启调试后, 连接 USB
就自动识别 app 状态, 判断是否需要重装, 如果不用, 自动注入虚拟定位/路线/人脸"。

**涉及模块**: `kernel/device` (DeviceManager), `kernel/preset` (jrdevice opt-in 写策略,
adbtools.py:113-128 等价), `kernel/registry` (devices.json 兼容读, D9 默认),
`kernel/guard` (face_watch 任务化: uiautomator 轮询→tap), `kernel/watchdog`
(FeedGuard + error 自愈, D8 默认 A), **`kernel/onboard` (接入状态机, 见下)**;
GUI 增多设备视图。

### 接入状态机 (M2 新增核心, 需求源自用户指令)

```
USB 插入 (adb devices 出现新 serial)
├─ unauthorized?  → GUI 提示手机上点授权 (唯一人工步骤之一)
├─ ROM 探测       → mode = testprovider|settings (复用 M1 探测)
├─ app 状态检查    → pm path / dumpsys version / 签名比对 (坑 #4)
│   ├─ 未装补丁包   → install lspatched APK (华为: 需按指纹 → GUI 弹指引, 人工步骤)
│   └─ 已装 stock 签名 → 提示重装 (丢登录态, 显式确认)
├─ 权限/开关       → pm grant ×4 / appops mock_location / 定位总开关 (按 ROM 幂等)
├─ 注入参数        → jrstep_cadence/jrstep_on/jrface_on (幂等)
├─ 人脸图          → 未配置推默认图 / 已配置校验设备侧文件 (face_set.sh 等价)
├─ 设备标识        → jrdevice opt-in (已值绝不覆盖, 坑 #11) / jrdevice_rand=0
├─ 登录检查        → jrdiag 法查 Flutter prefs (坑 #10) — 未登录 → GUI 提示登录 (人工)
└─ connect → mode 确认 → ready (GUI 每步显示状态)
```
**不可自动化的环节** (硬件/账号性质, 状态机显式停在对应节点等用户): 手机授权弹窗、
华为按指纹装包、app 登录、人脸图选图。其余全自动; 每步幂等可重入 (重插重跑无害)。

**验收标准** (≥2 台真机并行):
1. 同一 serial 第二个会话结构性拒绝 (双实例坑消失)
2. playing 设备的 prepare 被冲突检查拒绝 (main.py:195-202 语义)
3. 一键开跑流水线 9 步等价 runner.run_pipeline, 含 confirm 语义 (playing/error)
4. 一键停止等价 runner.stop_pipeline (error 态只 disconnect)
5. 模拟 MagicOS 拆 provider → error → 自愈恢复注入 (D8 方案生效, 空窗可观测)
6. devices.json 备份/校验行为等价 (bak 时间戳/留 10 份)
7. GUI 多设备卡可见流水线步骤结果
8. **接入状态机**: 一台"从没见过"的设备插 USB → 状态机自动走完上述链 → 可注入;
   中途拔线重插 → 从中断节点幂等续走
9. 登录检查能区分"未登录"与"已登录" (jrdiag 取证法, 坑 #10 固化)

**依赖决策**: D6 (默认单线程轮询), D8 (默认 A), D9 (默认 devices.json 兼容读)。

## M3 — 全功能 GUI + 脚本退役

> **状态 (2026-11-20)**: ✅ **已关闭** — 实现完成; 华为真机 API/流水线 20 项 + GUI 13 项
> 全过 (修复 per-key settings/face+cadence registry 同步/wifi adbd 重试/崩溃续跑 +
> 步频提示/导出名 后回归全绿)。验收记录: `docs/M3-ACCEPTANCE.md` §4;
> 脚本退役映射: `docs/SCRIPTS-RETIRED.md`。

**目标**: GUI 覆盖 RS 页 (地图编辑/参数表单/导入导出) + 控制台 (总览/流水线/事件流/
registry 编辑/设备日志/人脸/步频) 全部能力; WebUI API 等价; scripts 退役。

**涉及模块**: `api` WebUI 端点等价 (protocol.md §5); `gui` 地图编辑器 (选型定了才排期);
新设备接入向导 (含坑 #10 登录检查, compatibility.md:93); magick → Rust 图像裁剪决策点
(基准 1080x1920 center-crop JPEG q92)。

**验收标准**:
1. WebUI 现有全部端点行为等价 (reference/webui/README.md §API 清单逐条)
2. GUI 覆盖率核对表: RS 页每功能/控制台每卡片逐项打勾 (含 pg_sensor 步频推导公式)
3. 一周日常使用零 bash (开机→连接→开跑→人脸→停止→换设备→新设备接入)
4. scripts/ 退役 (仅研究类 ON_RETURN 保留), paceghost 原页面停用为兜底
5. 守护进程崩溃重启不丢状态: 会话/守卫台账恢复 (pitfalls #R13 持久台账)

**依赖决策**: D5 (本次问询), D2 (兼容层范围), D12 (退役清单), D13 (安全默认维持)。

## M4 — UI 美化 + 地图一级可见 (✅ 收官)

> **状态 (2026-11-20 晚)**: ✅ **收官**。主题/地图 (Wave 1) 完成验收; 同日两轮
> 真机反馈修复 (手动配速/重启续跑/控件去重/设备合并/字号对齐) 也已落地
> (记录见 `docs/M4-ACCEPTANCE.md`)。
> **Wave 2 (cron/日额度/跑步历史/账号管理) 经用户 2026-11-20 拍板取消** —
> 现有手动控制已满足使用, 不再排期。

**设计基准 (2026-11-20 用户拍板)**: `docs/design/DESIGN.md` — **Ember 暖色主题**
(布局结构改编自 VoltAgent/awesome-design-md 的 linear.app DESIGN.md, MIT; 配色由
用户选定的应用图标驱动): 暖黑画布/四级表面/发丝线/橙红强调/米白文字/Inter 排版/
4px 网格; 明暗双主题 + 品牌艺术字。**不引入新前端框架**, Leaflet 桥保持。

**最终形态**:
- UI: App Shell/设备卡/会话卡/按钮/输入/徽章/流水线 steps/日志/登记表统一 token;
  字号六级 `--fs-xs..xl`, 控件统一 32px 高; NoteOk/ErrNote/StepList 共用组件。
- **地图一级可见**: 打开应用即可见 (无会话显示空状态/未绑定草稿); 会话切换驱动
  路线/播放点; 深色 OSM 反色滤镜 + 浅色原色; 断网提示; 只读优先显示会话路线。
- 设备卡: 同一物理设备 (IP/mDNS/USB) 按 `get-serialno` 物理序列号合并,
  显示名 = 局域网 IPv4:port, 唯一入口 ⚡接入。
- 会话卡: 首屏快捷配速 (播放中自动暂停续跑) + 运行参数面板 + 步频计算器;
  重启从已跑位置续跑 (playback 秒级快照)。

**验收**: 真机 (vivo testprovider / huawei settings) 全流程 + GUI 17 项回归
(16 PASS/1 SKIP) + Tauri 截图; 用户主观验收通过。

---

## 风险与未决 (随进度消解)

- **GUI 框架未定** (本次问询中) — 影响前端技术栈与 M3 排期, 不阻塞 M1 (GUI 骨架先行占位)
- Leaflet/DOM id 隐性耦合 (pg_sensor 读 RS 表单) → M3 GUI 化时改 API 驱动
- 真机验收依赖真人账号与时间窗 — 每期 DoD 手工执行, 不做假绿
- status.route 全量点回传 (≤1万点) — GUI 化时评估增量/瘦身字段

## 拍板 → 里程碑映射 (v2)

```
2026-11-19 指令 (统一Rust/GUI/覆盖优先) + D5 GUI 选型 ──▶ M1 开工 (plan 过审)
M1 验收 ──▶ D6/D8/D9 默认生效即可 ──▶ M2 开工
M2 验收 ──▶ D2/D12/D13 复核 ──▶ M3 开工
M3 验收 ──▶ M4 按用户节奏启动
```
