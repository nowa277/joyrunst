# 决策清单 — 大方向已拍板 (2026-11-19), 细项按推荐默认执行

> **2026-11-19 用户指令 (范围划定, 权威)**: 最终形态 = 风格美观简洁的 **GUI**; 可以用 Rust
> 编写的**统一用 Rust**, 实在瓶颈保留原语言 (Kotlin LSPatch 模块; 地图渲染件视 GUI 选型);
> **先保证功能全覆盖**, 后续再扩展以及做 UI 美化。
> 由此: 「禁止写 Rust」红线解除, 实现按 ROADMAP v2 推进 (每期先出实现计划过审再动手);
> 未逐条拍板的 D 项**按本文推荐默认执行**, 用户可在任何 review 点推翻 (推翻须记录附录 B)。
> D1-D14 各节正文保留为原始分析供对照; **附录 B 为权威拍板记录**。
>
> 依据: 00-seed-briefing §7 (D1-D7) + 本次源码通读新识别 (D8-D14)。
> 背景: architecture.md §8 张力清单、pitfalls.md 各条启示。

---

## D1. 进程架构: 单守护进程 vs 保留 RS 多实例兼容

| 选项 | 说明 | 代价/收益 |
|---|---|---|
| A. 单守护进程 `paceghostd` (推荐) | 一个进程管 N 设备; DeviceManager 独占所有权; HTTP 单端口 | 免 systemd 模板/多端口/死绑定; 设备所有权结构性解决 (pitfalls #R7/#R8/#R9); 工作量集中在状态机 |
| B. 保留多实例拓扑 | Rust 重写 RS 单实例, 仍每设备一进程+一端口 | 兼容现有 webui/脚本/systemd 渐进迁移; 但所有权/竞态问题原样保留, 自愈逻辑要重做一遍 |
| C. 混合: 守护进程 + 兼容代理 | 守护进程为主, 起一个 RS 协议兼容 shim 喂老脚本 | 迁移平滑但多一层要维护 |

**推荐 A**。理由: 现状所有结构性 bug (feed 死亡/双实例互踩/死绑定) 都源于"每设备一进程,
无所有权中心"; briefing §6 评估亦推荐单守护进程。

## D2. API 协议: 兼容 RS 协议 vs 全新协议

| 选项 | 说明 | 代价/收益 |
|---|---|---|
| A. 兼容 RS `/api/*` (推荐) | status/connect/route/settings/... 语义 1:1 (protocol.md §1) | **RS 前端 (Leaflet 地图编辑器 ~1.5k 行) 白拿**; scripts/WebUI 迁移成本最低; 受限于整包 settings 等历史语义 |
| B. 全新协议 | 自由设计 (批量/增量/事件流) | UI 全重写 (地图编辑器是大头); 语义可以修好 (settings 增量、completed 态处理) |
| C. 兼容 + 扩展字段 | RS 兼容层之上加 /api/v2 | 两套都要文档化; 折中 |

**推荐 C 起步 (A 的超集)**: 先 1:1 兼容拿到前端复用, 新能力只加端点不改旧语义。
若用户更在意"把历史包袱清干净", 选 B 但要接受 UI 重写工作量。

## D3. 目标范围: 核心 vs 全家桶

| 选项 | 内容 |
|---|---|
| A. 只做 PC 端注入+管理 (最小核) | RS(注入)+WebUI(多机/预置/守卫托管) 等价能力; 不含定时跑/账号管理 |
| B. + 运维编排 (推荐) | A + cron 定时跑 (时间窗 06:00-23:00 内排程) + 日额度 4.0km/账号跟踪 + 跑步历史记录 |
| C. 全家桶 | B + 账号切换编排 (joyrun_account 流程) + 多账号轮转 (涉及服务端风控, 建议不碰) |

**推荐 B**。理由: 现状脚本已隐含 B 的需求 (joyrun_up/down 是准编排); A 会让 daily 使用
继续依赖 bash; C 涉及服务端风控边界, 有真实账号风险, 不建议纳入 v1。

## D4. 注入通道取舍

| 选项 | 说明 |
|---|---|
| A. 双通道并行 (维持现状, 推荐) | testprovider + settings, connect 时自动探测 (android.py:150-164) | 
| B. settings 通道为主 | 全部机型走 jrpos 桥 (GpsFeed); 兼容性最广 (MagicOS 拆 provider 也拆不掉进程内注入) |
| C. testprovider 为主 | 放弃华为类 ROM |

**推荐 A**。理由: 探测逻辑已验证可靠且每机型行为已沉淀 (compatibility.md §1);
B 需要 app 永远装补丁包 (目前也装了, 可行但把 PC 复杂度转移给了"未装补丁的机型"排查成本);
实现侧两通道本就共享同一 InjectChannel trait 面, 双实现成本低。
**关联 D8**: settings 通道的 feed 生命周期修复是硬需求, 与通道取舍无关。

## D5. UI 形态

> ✅ **已拍板 (2026-11-19)**: 用户选定 **Tauri 2 桌面应用** (Rust 内核 + 系统 WebView,
> 前端 Leptos + Leaflet JS 地图件)。本节原选项为背景同步期分析, 以附录 B 为准;
> 由此 D2 中"复用 RS 前端"的收益消失, 但 **RS HTTP API 兼容仍按推荐默认保留**
> (脚本/过渡期依赖, 见 D2 推荐 C)。

| 选项 | 说明 |
|---|---|
| A. 复用 RS 前端 + WebUI 控制台 (推荐) | 静态页原样 serve (protocol.md §1 兼容的前提下); paceghost 卡片逻辑并入守护进程 API |
| B. Leptos/前端框架重写 | 单二进制统一技术栈; 地图编辑器重写成本高 |
| C. 保持 vanilla JS 但渐进改 | 不换框架, 按需改卡片 |

**推荐 A**。理由: RS 前端与协议解耦良好 (briefing §4), 兼容协议即零成本复用;
D2 选 A/C 是前提。若 D2 选 B, 则此项被迫 B/C。

## D6. 多设备并发模型

| 选项 | 说明 |
|---|---|
| A. 单线程状态机轮询 (推荐) | 一个主循环驱动全部设备 tick; 每设备 tick 独立计时; adb 子进程异步 |
| B. 每设备一个 tokio task | 隔离性好, 故障互不影响; 所有权/全局键竞态需额外协调 |
| C. 每设备独立线程 + channel | 类似现状 PlaybackController 结构 |

**推荐 A**。理由: 注入是轻 IO (每设备 ~1 写/s), 单线程轮询完全够; RS 现状就是
"一把锁串行全部动作" (playback.py:66,115,232) 且实测无性能问题; 所有权检查在单线程下天然无竞态。
若未来设备数 >20 或加批量注入, 再评估 B。

## D7. 持久化

| 选项 | 说明 |
|---|---|
| A. 维持 JSON 文件 | devices.json + 每 alias session 文件, 兼容现状格式 |
| B. sqlite (跑步历史/额度) (推荐) | 设备/路线/预置参数 + 跑步记录 (start/stop/里程/时长) + 额度消耗 |
| C. sqlite 全量 | 连 session 状态也入库 |

**推荐 B**。理由: D3 选 B 后跑步历史/额度跟踪需要查询型存储; devices.json 保持导出兼容
(A 的格式作为导入/导出); session 现状格式简单, 留 JSON 或一并入库皆可 (细节实现定)。

## D8. 坑 #9 / #R7 的结构性修复路线 (feed 生命周期 + 自愈)

| 选项 | 说明 |
|---|---|
| A. FeedGuard 看门狗 (推荐) | feed 值 = f(状态机); 另设 error 自愈: 注入失败重试 N 次→error→自动重连+start (可配置, 默认开) |
| B. 强制 settings 通道 | 所有设备 settings 模式 (MagicOS 拆不掉进程内 provider); 牺牲华为以外的原生性 |
| C. 模块侧自愈 | GpsFeed 每拍 ensureProvider 重挂 (需改 Kotlin, 违反"模块不动"默认) |

**推荐 A**。理由: 零模块改动; 对一切拆除原因兜底; error 自动重连是现状人工操作
(rs-restart→connect→start) 的自动化, 语义明确。每次拆除有几秒空窗是接受的代价
(compatibility.md:69-71 已分析)。

## D9. 设备登记事实源

| 选项 | 说明 |
|---|---|
| A. 保留 devices.json 兼容读 (推荐) | 字段 schema 不变 (store.py:22-59), 守护进程启动导入 |
| B. sqlite 为源, devices.json 导出 | D7 选 B 的自然延伸 |
| C. DB + Web UI 编辑即最终态 | 不再手工编辑文件 |

**推荐 A→B 渐进**: v1 读 devices.json 兼容现状, D7 落地后切 B。devices.json 的
校验规则 (alias 正则/端口唯一/wifi 补 :5555/jrdevice opt-in) 必须原样继承 (pitfalls #11 关联)。

## D10. 键位协议冻结确认

Settings.Global 键位 (protocol.md §3) 是 PC↔模块 ABI。模块 Kotlin 不重写 ⇒ 键名/格式冻结。

| 选项 | 说明 |
|---|---|
| A. 完全冻结现状键位 (推荐) | jrpos/jrgps_feed/jrstep_*/jrface_*/jrdevice_* 一字不改 |
| B. 冻结 + 新增独立键 | 新功能 (如看门狗心跳键) 用新键名, 不复用旧键 |

**推荐 B (超集)**: 旧键不动, 新增键走 jrwatch_* 前缀, 避免语义漂移。
**此项基本没有悬念, 拍板意义在于确认"模块不改"边界** (若未来愿意改模块, D8-C 重开)。

## D11. iOS 支持是否保留

| 选项 | 说明 |
|---|---|
| A. 不保留, Android-only (推荐) | 删 pymobiledevice3 依赖; device.py/WDA/配对全部裁掉 |
| B. 保留 iOS 路径代码但降级为"未测试" | trait 预留第二实现位 |
| C. 完整保留 | 需维护 pymobiledevice3 集成 |

**推荐 A**。理由: 现实设备全是 Android (compatibility.md §1); iOS 路径 ~200 行 + 一个
Python 依赖, 是唯一非 stdlib 依赖; 想留活口则 B (Interface 预留, 不实现)。

## D12. bash 脚本/独立工具的归宿

| 选项 | 说明 |
|---|---|
| A. 全部吞掉进守护进程 (M3 后删除) (推荐) | joyrun_up/down/switch/wifi → API + UI; stride_sync/gpsbridge/mock_gps → 内置调试端点 |
| B. 保留薄壳脚本 | 脚本继续存在, 内部改调守护进程 API |
| C. 长期共存 | 两套并行 |

**推荐 A (最终态) + B (过渡期)**: M3 的定义即此 (ROADMAP)。face_watch 逻辑并入守护进程
(uiautomator 轮询任务化) 后, scripts/ 目录应归零或仅留 ON_RETURN 抓包类研究工具。

## D13. HTTP 服务安全边界

| 选项 | 说明 |
|---|---|
| A. 维持现状: loopback + Host/Origin 校验, 无鉴权 (推荐) | 单用户工作站语境; 脚本无 Origin 可调是特性 (pitfalls 附加观察) |
| B. + 本地 token | 启动时生成 token, UI 自动携带; 脚本读环境变量 |
| C. + Unix socket | 更本机化, 但浏览器/前端改动大 |

**推荐 A**。理由: 现状语义已满足且跨源卡片依赖精细白名单 (main.py:327-340);
B/C 的收益在本部署形态下接近零。若未来暴露局域网再升级。

## D14. 播放语义细节 (兼容基准)

| 子决策 | 现状 | 建议 |
|---|---|---|
| 挂起后补射 | 不补 (dt=min(pending, 2×interval), playback.py:243-244) | 保持不补 (防爆射语义), 标注"模拟时间≠墙钟" |
| 播放完成态 | completed (playback.py:250), start 可重跑 | 保留 completed 显式态 (briefing 漏列, protocol.md 已纠正) |
| 运动学基准 | Web API Motion (motion.py) 与 CLI play (device.py) 两套 (pitfalls #R14) | 只留 Motion; CLI 语义废弃 |
| 暂停语义 | paused 停止下发; settings 模式下坐标源停更→app 侧 GPS 过期 (pitfalls #R6) | 明确 paused 心跳策略 (最后一次位置秒级重发), 需实测 app 行为后定 |

**拍板点**: 是否接受"以 Web API Motion 语义为唯一兼容基准"(即 CLI play 行为变更)。

---

## 拍板顺序建议 (依赖图)

```
D1 (架构) ──▶ D6 (并发) ──▶ D8 (自愈) ──▶ M1
D2 (协议) ──▶ D5 (UI) ──▶ D14 (语义基准) ──▶ M1
D3 (范围) ──▶ D7 (持久化) ──▶ D9 (登记源) ──▶ M2
D4 (通道) ──▶ D10 (键位冻结) ──▶ M1
D11 (iOS) ──▶ M1 裁剪面
D12 (脚本) ──▶ M3
D13 (安全) ──▶ 随 M1 默认
```

最小拍板集 (解锁 M1): **D1, D2, D4, D5, D11**。

---

## 附录 A. 决策输入索引 (本条目 ↔ 证据源)

| 决策 | 关键证据 (背景文档) |
|---|---|
| D1 | architecture.md §8 张力 1-3, §9.2 故障矩阵; pitfalls #R7 #R8 #R9 |
| D2 | protocol.md §1 (RS API 全量), §5 (WebUI API); architecture.md §7 契约表 |
| D3 | RUNBOOK §0.6/§8 (业务约束); protocol.md §6; compatibility.md 待办 3 |
| D4 | protocol.md §2 (通道协议); pitfalls #1 #9 #R6; compatibility.md §1 机型矩阵 |
| D5 | architecture.md §5 数据流 1/3; protocol.md §1 兼容前提; webui/README.md §分工 |
| D6 | playback.py 锁模型 (architecture.md §3.3); pitfalls #R5 #R8 |
| D7 | architecture.md §8 张力 4; §4 状态文件清单; ROADMAP M3 |
| D8 | pitfalls #9 #R3 #R7; compatibility.md #9 修复选项分析 |
| D9 | pitfalls #11 #R9; store.py 校验规则 (protocol.md §5); architecture.md §9.4 |
| D10 | protocol.md §3 键位表 (ABI); pitfalls #R11 |
| D11 | architecture.md §6 (pymobiledevice3 依赖面); compatibility.md §1 (全 Android 现实) |
| D12 | ROADMAP M3 迁移清单; pitfalls #R12 #R13 |
| D13 | protocol.md §1/§5 安全语义; pitfalls 附加观察 (Origin 放行) |
| D14 | pitfalls #R14 #R6, 附加观察 (dt clamp/completed); protocol.md §1.2 |

## 附录 B. 拍板记录表 (待填)

> 用户拍板后在下面追加记录; 每条一行。未填 = 未拍板, 该决策所阻断的里程碑不得开工。

| 日期 | 决策 | 选定选项 | 备注 |
|---|---|---|---|
| 2026-11-19 | 总方向 (涵盖 D1/D3/D5/D11/D12) | 统一 Rust; GUI 最终形态; 功能全覆盖优先, 美化/扩展延后 (M4); Kotlin LSPatch 模块保留 | 用户原话: "可以用rust编写的统一用rust,实在是瓶颈就保留原语言;先保证功能全覆盖,后续再扩展以及做ui的美化" |
| 2026-11-19 | D5 GUI 形态 | **Tauri 2 桌面应用** (Rust 内核 + 系统 WebView, 前端 Leptos + Leaflet JS; 内核与浏览器方案完全相同) | 用户在 浏览器GUI优先 / Tauri2 / egui 三选一中选定; Leaflet 为唯一非 Rust 前端件 |
| 2026-11-19 | 子代理并行授权 | 允许自由调度 GLM-5.3-Flash 子代理并行开发 | 用户指令; M1 起按 crate 并行分派 |
| 2026-11-20 | M4 UI 设计基准 | **Linear 主题** (`docs/design/DESIGN.md`, 改编自 awesome-design-md/linear.app, MIT); 地图为一级常驻面板 | 用户: "UI 的设计和组件可以参考 awesome-design-md" + "选择一个你认为最适合参考主题"; 并指出当前 UI 看不到地图渲染 → M4 地图从「编辑路线」提升为首屏可见 |
| | | | |
