# 种子简报 — paceghost → runst Rust 重写 (背景同步输入)

> 本文档由上一阶段会话(2026-11-18~19)撰写, 是只有那个会话知道的实战知识沉淀。
> 你(子代理)的任务是基于它 + 原始代码, 产出完整的背景同步文档和原代码迁移。
> **本阶段禁止写任何 Rust 实现代码** — 大方向未定, 见 §7 待决策清单。

## 1. 项目一句话

paceghost = 校园跑(悦跑世界 app, 包名 com.joyrunworld.app)自动化工具链。
PC 侧注入假 GPS + 手机内 LSPatch 模块合成步数/顶替人脸验证, 让 app 在不动的情况下
"正常跑步"并上报成绩。已有 Rust 重写评估结论: 可行, 建议单守护进程架构, 详见 §6。

## 2. 组件清单与角色

| 组件 | 位置 | 语言 | 职责 |
|---|---|---|---|
| Route Studio (RS) | `paceghost/refs/mockrunning/src/ios_location_controller/` | Python stdlib | 核心: 路线管理/GPX/地图编辑/播放状态机/定位注入。每设备一实例 (systemd template `route-studio@<别名>`, 端口 8765/8766/8767), 状态文件 `~/.ios-location-controller/session-<别名>.json` |
| webui 管理台 | `paceghost/webui/` | Python stdlib + vanilla JS | RS 之上的多机管理层: 总览/一键开跑/停止/人脸换图/设备登记/日志。端口 8800 |
| RS 页内嵌卡片 | `paceghost/webui/rs_overlay/` (部署副本) | JS | RS 页面注入: USB 扫描卡/传感器配置卡/锁定提示。部署到 `refs/mockrunning/src/ios_location_controller/static/` |
| LSPatch 模块 | `paceghost/lsp/module/src/` | Kotlin (Android JVM) | 手机侧 hook: FaceHook(人脸验证顶替), GpsFeed(读 jrpos→addTestProvider), StepHook(合成步数)。**不可 Rust 化** |
| scripts | `paceghost/scripts/` | bash/python | joyrun_up/down(一键启停), face_set/face_watch, stride_sync, rs_instance.sh(systemd 启动器) 等 |
| devices.json | `paceghost/devices.json` | json | 设备登记事实源: serial/wifi/port/mode/cadence/speed_kmh/face/jrdevice |

## 3. 数据流与两种注入通道

```
RS playing 循环 (每 interval≈1s)
├─ testprovider 模式 (vivo/honor): adb cmd location providers
│    add-test-provider / set-test-provider-location --location lat,lng
└─ settings 模式 (huawei EMUI, cmd location 被裁剪):
     adb settings put global jrpos "lat,lng,accuracy"  (8位小数)
     + jrgps_feed=1 (开关)
     → 手机内 LSPatch 模块 GpsFeed 每 200ms 读 jrpos
       → LocationManager.addTestProvider("gps") 进程内注入
```

**生命周期不变量 (2026-11-18 实证, 必须在 Rust 里结构性保证):**
- `jrgps_feed=1` **只在** connect → `_connect_via_app()` 设置 (android.py:172)
- `clear()` (stop/disconnect/出错关闭) 会置 `jrgps_feed=0` 并删 jrpos (android.py:215)
- **`start` 不会重新置 1** → `stop → 换路线 → start` 后注入死亡 (bug, 22:07 实证,
  修复: PC 侧看门狗检测 playing+settings 模式时强制 feed=1)
- `jrgps_feed`/`jrpos` 是**设备级全局 settings**: 双实例绑定同一台手机时,
  一方的 clear 会掐断另一方的注入 (今天 8765/8766 抢 huawei 实证)
- RS `state=playing/paused` 时: route 替换 400 ("Stop playback before replacing the route"),
  settings 修改 400 ("Pause before changing parameters"); 前端按钮 disabled

## 4. RS HTTP API 协议 (Rust 重写需兼容的事实标准)

- `GET /api/status` → `{state: idle|ready|playing|paused|error|connecting, connected, udid,
  platform, error, diagnostics:{mode: testprovider|settings, options, injections},
  route:{name, points[]}, settings:{7字段}, current:{lat,lng}, distance_m, elapsed_s,
  total_m, laps, real_current, devices, discovery_error}`
- `POST /api/connect` `{platform:"android", udid}` 或 `{platform:"android", address:"ip:5555"}` → 探测注入模式
- `POST /api/route` `{points:[{lat,lng}...], name}` — playing/paused 时 400
- `POST /api/settings` — **整对象替换 7 字段**: speed_kmh, interval, speed_variation_pct,
  lateral_variation_m, variation_period, loop, random_seed — playing 时 400
- `POST /api/start|pause|stop|clear-route|disconnect|position{lat,lng}`
- `POST /api/import` `{gpx, name}` → 解析 GPX (trkpt/rtept, ≤2MB, 禁 DOCTYPE/ENTITY)
- 仅监听 127.0.0.1; Host/Origin 校验
- 前端 vanilla JS 与此协议解耦 → **复用 RS 前端 = 地图编辑器不用重写**

## 5. 已知坑清单 (docs/compatibility.md 有完整版, 这里是与 Rust 重写相关的)

| # | 坑 | 对 Rust 的启示 |
|---|---|---|
| 1 | vivo WiFi adb 重连后定位总开关重置 → 预置须无条件 `cmd location set-location-enabled true` (华为无此命令, 吞错+改 `settings put secure location_mode 3`) | 预置步骤必须幂等、按机型分支 |
| 2 | 截图坐标 ≠ 物理像素, input tap 用 uiautomator bounds | UI 自动化只信 dump |
| 3 | adb server 陈旧句柄: no permissions / device not found → kill-server+start-server 自愈 | adb 交互层需要健康检查与自愈 |
| 4 | LSPatch 签名冲突: 重装必须先 uninstall (丢登录态) | 模块部署流程固化 |
| 9 | MagicOS 周期性拆 adb test provider → 需 GpsFeed 进程内注入兜底 (jrpos 桥) | 注入通道要有自愈/看门狗 |
| 10 | app 未登录 → 全页"加载失败+系统繁忙" | 预置后需登录检查 |
| 11 | `jrdevice_rand=1` 每次换 ANDROID_ID → 服务端不认设备 ("系统繁忙") | `jrdevice` 固定值 + `jrdevice_rand=0`; **已值绝不覆盖** |
| 12 | 跑步未正常结束留"未结束跑步" → 再次开始报繁忙 | 停止流程要按 app 侧协议走完 |
| — | 日额度 4.0km/账号/天; 时间窗 06:00-23:00 服务端校验 | 业务约束 |
| — | **双实例抢同一台手机** (8765/8766 同时绑定, 一方 clear 掐断另一方) | 设备独占所有权必须进状态机 |
| — | **stop→start 后 jrgps_feed=0 注入死亡** | feed 开关必须是播放状态机的衍生 |
| — | **预置缺失** (换机后没跑 appops/定位开关/jrstep/jrface) → 无法开始跑步 | 预置是一等公民流程 |
| — | **预置/停止会清 feed**: 任何实例对同设备的 stop/prepare 都会清 jrgps_feed | prepare 需冲突检测 (已实现于 webui) |

## 6. 已有的 Rust 重写评估结论 (2026-11-18, 见会话记录)

- **rust-anything 工具不适配本项目**: ① 无性能热点 (纯 IO 胶水, bench 必然判"别移植");
  ② 行为录制在有状态+时序+真机依赖的服务器上产生大量通配符, 等价性检查形同虚设;
  ③ 不支持 bash / Android JVM 模块 / 前端 JS (JS 是源不是目标)
- **推荐架构**: 单守护进程 `paceghostd`:
  - DeviceManager: N 设备状态机 (独占所有权, 杜绝双实例)
  - InjectChannel trait: TestProvider / Settings 两实现
  - FeedGuard: 内置看门狗 (jrgps_feed 生命周期变成结构保证)
  - HTTP API: 兼容 RS 协议 + WebUI 协议
  - 静态页复用 RS 前端 → 地图编辑器不重写
  - LSPatch 模块 Kotlin 不动
- **分期**: M1 API 兼容 + 单设备注入跑通 (adb 子进程封装 + 坐标插值数学, 照抄 motion.py)
  → M2 多设备状态机 + 冲突检测内置 → M3 吞掉 webui/bash 脚本
- **工作量**: 2-4k 行 Rust; 有 agent 帮忙几天到一周

## 7. 待决策清单 (大方向未定 — 这就是本阶段不写实现的原因)

1. **单守护进程 vs 保留 RS 多实例兼容**: Rust 版是替代整个 RS 还是代理/共存?
2. **RS API 协议兼容 vs 全新协议**: 兼容 → 复用 RS 前端 (地图编辑器白拿); 全新 → 自由但 UI 重写
3. **目标范围**: 只做 PC 端注入+管理? 是否包含 cron 定时跑/账号管理/额度跟踪?
4. **注入通道取舍**: settings 模式为主 (兼容华为) 还是两通道并行像现在?
5. **UI**: RS 前端复用 / Leptos 重写 / 保持 vanilla JS
6. **多设备并发模型**: 单线程状态机轮询 vs 每设备 tokio task
7. **数据库**: 现在零持久化 (json 文件), 要不要引入 sqlite 记录跑步历史?

## 8. 本阶段 (子代理) 的产出边界

✅ 允许: 背景同步文档 / 原代码迁移进 reference/ / 仓库骨架 / ROADMAP 草案(标注未定)
❌ 禁止: 任何 Rust 实现代码 / 修改 paceghost 仓库 / push 到 GitHub / 替用户做大方向决策
