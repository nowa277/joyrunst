# paceghost 现状架构全景 (背景同步)

> 本文描述 paceghost 当前**实际运行**的架构, 供 Rust 重写 (runst) 对照。
> 所有引用均为 runst 仓库内只读快照 `reference/` 的 `文件:行号` (与源仓库 /home/sesley/Workspace/paceghost
> 2026-11-19 快照逐字节一致); 提到 RS 时指 Route Studio (mockrunning 上游)。
> 冲突裁决顺序: 本文档 < reference/ 源码 < docs/00-seed-briefing.md 的会话实证。

## 1. 分层总览

```
┌─────────────────────────────────────────────────────────────────────┐
│  浏览器 (127.0.0.1)                                                  │
│  ├─ WebUI 控制台 :8800/static/        ← 多机总览/一键开跑/登记/日志   │
│  └─ RS 页面 :876x/static/             ← 单机地图编辑 + paceghost 卡片 │
└──────────────┬──────────────────────────────────┬───────────────────┘
               │ HTTP (loopback)                  │ HTTP (loopback)
┌──────────────▼──────────────────┐   ┌───────────▼──────────────────┐
│  paceghost WebUI (webui/main.py)│   │  RS 实例 ×N (每设备一个)      │
│  ThreadingHTTPServer :8800      │   │  systemd user template        │
│  ├─ overview 聚合 (线程池 8)     │──▶│  route-studio@<别名>.service  │
│  ├─ runner.py 一键流水线         │   │  → scripts/rs_instance.sh %i  │
│  ├─ procs.py 托管子进程          │   │  → python -m ios_location_    │
│  │   ├─ guard: face_watch.py     │   │    controller map --port N    │
│  │   └─ bridge: jrpos_bridge_   │   │  PlaybackController:          │
│  │       local.py               │   │   自有事件循环线程 + tick      │
│  └─ store.py devices.json 读写   │   │   ThreadingHTTPServer         │
└──────┬───────────────────────────┘   └───────────┬──────────────────┘
       │ subprocess (参数列表调用)                  │ subprocess (asyncio)
┌──────▼────────────────────────────────────────────▼──────────────────┐
│                        adb (二进制, ~/.local/bin/adb)                 │
│   USB (serial) / WiFi adb (ip:5555, tcpip 5555 开通)                  │
└──────┬────────────────────────────────────────────┬──────────────────┘
       │ testprovider 通道                           │ settings 通道
┌──────▼───────────────────────┐   ┌────────────────▼──────────────────┐
│  cmd location providers       │   │  Settings.Global:                 │
│   add/set-test-provider-*     │   │   jrpos="lat,lng,acc"             │
│  + appops shell mock_location │   │   jrgps_feed=1                    │
│  (vivo / honor / 原生 ROM)     │   │  (华为 EMUI 等 cmd 被裁剪的 ROM)   │
└──────┬───────────────────────┘   └────────────────┬──────────────────┘
       │                                            │ 每 200ms 读取
┌──────▼────────────────────────────────────────────▼──────────────────┐
│  手机: 悦跑世界 com.joyrunworld.app (LSPatch 补丁版, 模块 v9)          │
│   MainHook: mock 放行 (isFromMockProvider/isMock→false, setMockEnable │
│             →true, AppOps.checkOp(mock)→IGNORED)                      │
│   GpsFeed:  读 jrpos → LocationManager.addTestProvider("gps"/"network")│
│             进程内注入 (settings 通道的执行端)                          │
│   StepHook: 合成步数 (EventSink 接管, jrstep_* 调参)                   │
│   FaceHook: takePicture 顶替预置 jpg (jrface_on/jrface_src)            │
│   DeviceHook/Diag: ANDROID_ID 覆盖 (jrdevice/jrdevice_rand) / 诊断导出 │
└───────────────────────────────────────────────────────────────────────┘
        │ app 正常上报成绩 → apiapp.joyrunworld.cn (Flutter Dart 层, 不走系统代理)
```

分层职责一句话:
- **RS** = 单设备的路线编辑/播放状态机/定位注入 (Python asyncio, mockrunning 上游零改动)
- **WebUI** = RS 之上的多机管理层 + 设备预置 + 守卫/桥子进程托管 (纯 stdlib)
- **scripts** = 日常运维入口 (一键启停/切机/新机接入/WiFi adb 自愈)
- **LSPatch 模块** = 手机侧 hook (Kotlin/Xposed, **不可 Rust 化**)

## 2. 组件清单

| 组件 | 快照路径 | 语言/依赖 | 进程形态 | 职责 |
|---|---|---|---|---|
| RS 核心 | `reference/mockrunning/src/ios_location_controller/` | Python stdlib + pymobiledevice3 (仅 iOS 路径) | systemd user service ×N | 状态机/播放/GPX/注入 |
| RS 前端 | `reference/mockrunning/src/ios_location_controller/static/` | vanilla JS + Leaflet (本地打包) | 静态文件 | 地图编辑/控制/参数表单 |
| paceghost 卡片 | `reference/mockrunning/.../static/pg_scan.js`, `pg_sensor.js` (部署副本 `reference/webui/rs_overlay/`) | vanilla JS | 随 RS 页加载 | USB 扫描卡/传感器卡 (跨源调 WebUI) |
| WebUI | `reference/webui/main.py` 等 | Python 纯 stdlib | `python3 -m webui.main --port 8800` (常驻) | 多机聚合/流水线/托管子进程 |
| 人脸守卫 | `reference/scripts/face_watch.py` | Python stdlib | WebUI 托管子进程 (start_new_session) | uiautomator 轮询人脸弹窗 → tap 确定 |
| jrpos 桥 | `reference/webui/jrpos_bridge_local.py` | Python stdlib | WebUI 托管子进程 | 坑 #9 兜底: RS status → jrpos 写入 |
| 运维脚本 | `reference/scripts/*.sh`, `gpsbridge.py`, `mock_gps.py`, `stride_sync.py` | bash / Python | 一次性 | 一键启停/切机/新机/调试 |
| LSPatch 模块 | `reference/lsp-module/com/poc/jrpatch/` | Kotlin (Xposed API) | 手机 app 进程内线程 | GPS/步数/人脸/设备标识 |
| 登记表 | `reference/config/devices.json` | JSON (PC 侧文件) | — | 别名→serial/wifi/port/mode/cadence/speed/face/jrdevice |

## 3. 进程模型与端口

### 3.1 systemd 模板单元 (每设备一实例)

`systemd/route-studio@.service` (源仓库 `paceghost/systemd/`, 未迁入快照, 全文):

```ini
[Unit]
Description=Route Studio instance %i (per-device)
After=network-online.target

[Service]
ExecStart=/home/sesley/Workspace/paceghost/scripts/rs_instance.sh %i
WorkingDirectory=/home/sesley/Workspace/paceghost/refs/mockrunning
Restart=on-failure
RestartSec=3

[Install]
WantedBy=default.target
```

`rs_instance.sh` (reference/scripts/rs_instance.sh:10-14) 是关键粘合点:
- `export ADB_PATH=/home/sesley/.local/bin/adb` — RS 的 adb() 从这里解析 (reference/mockrunning/src/ios_location_controller/android.py:64)
- `export IOS_LOCATION_STATE=~/.ios-location-controller/session-<别名>.json` — 每实例独立状态文件
- 端口从 `devices.json` 读
- `exec ... python -m ios_location_controller map --port $PORT` — web 服务入口 (reference/mockrunning/src/ios_location_controller/web.py:118-135)

### 3.2 端口表

| 端口 | 归属 | 监听 | 说明 |
|---|---|---|---|
| 8765 | route-studio@vivo | 127.0.0.1 | RS 实例 (web.py:119-120 强制 loopback) |
| 8766 | route-studio@huawei | 127.0.0.1 | RS 实例 |
| 8767 | route-studio@honor | 127.0.0.1 | RS 实例 |
| 8800 | webui.main | 127.0.0.1 | WebUI 控制台 (reference/webui/main.py:465) |
| 8100 | pymobiledevice3 usbmux forward | 127.0.0.1 | iOS WDA 真机 GPS 回读 (device.py:86-93), Android 不用 |
| 5555 | adb tcpip | 设备侧 | WiFi adb 通道 (scripts/joyrun_wifi.sh) |
| 8080 | mitmdump | 127.0.0.1 | 仅抓包会话 (scripts/ON_RETURN.sh), 非运行时组件 |

端口分配规则: 新设备端口 = max(已用)+1, 起始 8765 (reference/webui/store.py:104-109);
重复端口在 devices.json 校验层直接拒绝 (store.py:56-58)。

### 3.3 RS 实例内部线程模型 (playback.py)

RS 单实例是「一个 HTTP 服务 + 一个有状态控制器」:

- `PlaybackController.__init__` 自建 **专属 asyncio 事件循环并放入后台线程** (reference/mockrunning/src/ios_location_controller/playback.py:38-40);
  HTTP 线程通过 `call()` → `run_coroutine_threadsafe` 提交动作, 超时 40s (playback.py:72-78)
- 两个常驻协程:
  - `_tick`: 每 20ms 醒一次, playing 态按 settings.interval 步进播放 (playback.py:229-256)
  - `_discover`: 每 3s 扫 iOS usbmux + `adb devices -l`, 结果只进 status 的 devices 字段, 不断连 (playback.py:258-275)
- 一把 `asyncio.Lock` 串行化所有动作与 tick (playback.py:66, 115, 232) — RS 内部无并发竞态
- HTTP 层是 `ThreadingHTTPServer` (web.py:121), 每请求一线程, 只做协议适配

WebUI 侧进程关系:
- WebUI 主进程持有 guard/bridge 子进程句柄 (reference/webui/procs.py:28-43, `start_new_session=True` 独立进程组)
- WebUI 重启时扫 `/proc/*/cmdline` **收养**上一轮孤儿, 防双守卫 (procs.py:118-157)
- 退出时 `stop_all()` 只杀自己起/收养的孩子, 不碰 RS/systemd (procs.py:197-204)

## 4. 状态文件与落盘位置

| 文件 | 写入方 | 内容 |
|---|---|---|
| `~/.ios-location-controller/session-<别名>.json` | RS `_save()` (playback.py:54-59, 原子写: .tmp→replace) | `{name, points:[{lat,lng}...], settings(7字段)}`; 启动时 `_load()` 恢复 (playback.py:42-52)。环境变量 `IOS_LOCATION_STATE` 定路径 (web.py:122) |
| `<repo>/devices.json` | WebUI store.py (整文件重写, 先备份) | 设备登记事实源; alias 正则 `^[a-z][a-z0-9_]*$`, wifi 自动补 `:5555`, `_` 前缀键为元数据 (store.py:14-59) |
| `<repo>/backups/devices.json.bak-<ts>` | store.save (最多留 10 份) (store.py:79-85) | devices.json 历史备份 |
| `<repo>/work/face/*.png|jpg` | WebUI /api/face (main.py:118-122) | 人脸源图 (上传归档), 经 magick 裁 1080x1920 后推设备 |
| `<repo>/webui/logs/*.log` | guard/bridge 子进程 stdout (procs.py:34-40) | 守卫/桥日志 |
| 内存 (WebUI) | `log_event` 环形 500 条 / `_last_pipeline` | 事件流与流水线结果, 重启即清 (main.py:21-32, runner.py:16) |
| 设备端 `/sdcard/Android/data/com.joyrunworld.app/files/jrpatch.log` | 模块 JrLog (256KB 滚动) | hook 运行日志, WebUI `/api/device-log` tail 读取 (adbtools.py:131-134) |
| 设备端 Settings.Global | adb / 模块 | 见 protocol.md §键位表 |

## 5. 关键数据流 (逐条)

1. **画路线**: 浏览器 Leaflet 编辑 → `POST /api/route {points,name}` → playback 校验+落盘+向已连设备发首点 (playback.py:117-126) → state=idle/ready
2. **播放**: `POST /api/start` → `_tick` 每 interval 秒 `motion.advance(dt)` 得下一个点 → `set_point` 经 adb 发到设备 (playback.py:229-256; android.py:179-210)
3. **一键开跑** (WebUI runner.run_pipeline, reference/webui/runner.py:125-207):
   通道解析(USB 优先) → RS status 预检(playing/error 需 confirm) → `adbtools.preset` 设备预置 → magick 推人脸 → RS `/api/connect` → RS `/api/settings` 7 字段整包 → 起 guard → RS `/api/start`
4. **settings 通道注入**: RS set_point 写 `jrpos` (android.py:185-191) → 模块 GpsFeed 线程每 200ms 读 → addTestProvider + setTestProviderLocation (reference/lsp-module/com/poc/jrpatch/GpsFeed.java:63-107, 144-194)
5. **人脸守卫**: face_watch.py 每 1.5s `uiautomator dump` → 找「本人验证」+「确定」→ input tap (reference/scripts/face_watch.py:108-132) → 模块 FaceHook 用预置 jpg 应答, 相机不开 (FaceHook.java:57-102)
6. **坑 #9 兜底**: MagicOS 拆 adb test provider → RS 报错 state=error → (人工) WebUI `bridge-start` 起 jrpos 桥: 轮询 RS `/api/status` 取 `current` → 每 0.45s 写 `jrpos` (jrpos_bridge_local.py:33-46)

## 6. 依赖关系

### PC 侧
- **Python 3.11+** stdlib (RS/webui/guard/bridge 均零第三方依赖; pymobiledevice3 仅 iOS 路径用,
  装在 `tools/mr-venv`)
- **adb 二进制**: RS 走 `ADB_PATH` 环境变量 (rs_instance.sh:10) / PATH (android.py:64);
  WebUI 走 `WEBUI_ADB` 或硬编码 `~/.local/bin/adb` (reference/webui/adbtools.py:6);
  scripts 走 `ADB` 环境变量或默认同路径 (joyrun_up.sh:12)。三处配置源不统一, 是 Rust 重写需收敛的点
- **magick** (ImageMagick): 人脸图裁剪 (runner.py:105-107, face_set.sh:15-17)
- **systemd user + linger**: RS 常驻与开机自启 (joyrun_new_device.sh:101-106)
- **curl**: scripts 调 RS/WebUI API

### 手机侧 (不可 Rust 化)
- **LSPatch 补丁 APK**: `base-<vc>-lspatched.apk` (重装必须先 uninstall, 见 pitfalls.md #4)
- 模块运行需 `appops set com.joyrunworld.app android:mock_location allow`
- 权限: CAMERA / ACTIVITY_RECOGNITION / ACCESS_FINE|COARSE_LOCATION (joyrun_new_device.sh:48-52)

### 外部服务
- RS `/api/search` 代理 **nominatim.openstreetmap.org** (web.py:98-102) — 地点搜索, 非核心
- app 上报 `apiapp.joyrunworld.cn` — 服务端校验时间窗/额度/围栏 (RUNBOOK §8)

## 7. 组件间契约 (重写必须保持的接口面)

| 契约 | 双方 | 性质 |
|---|---|---|
| RS HTTP API (`/api/*`) | RS ↔ RS 前端 / WebUI / scripts | **事实标准**, protocol.md §1 全量登记 |
| WebUI HTTP API (`/api/*`) | WebUI ↔ 控制台前端 / RS 卡片 | 事实标准, protocol.md §5 |
| Settings.Global 键位 | PC (adb 写) ↔ 模块 (读) | **必须冻结** — 模块不重写, 键位即 ABI |
| jrpos 格式 `lat,lng[,acc]` (8 位小数) | RS/桥 ↔ GpsFeed.parse | 冻结 (android.py:186-187, GpsFeed.java:129-142) |
| jrpatch.log 行格式 | 模块 ↔ face_watch/运维 grep | 弱契约 (人类可读日志) |
| devices.json schema | store.py ↔ 全部脚本 | 强校验 (store.py:22-59), Rust 版若替代需兼容读 |

## 8. 现状的规模与已知张力 (供决策参考)

- 代码量: RS 核心 ~1.4k 行 Python + 前端 ~1.5k 行 JS; WebUI ~1.2k 行 Python + ~0.8k JS;
  scripts ~1.3k 行; Kotlin 模块 1,254 行 (wc -l 实测)
- 张力 1: **三套 adb 路径配置 + 两种错误处理风格** (RS 文本嗅探 vs WebUI 退出码) → 收敛点
- 张力 2: **设备所有权分散** — RS 实例、WebUI prepare、脚本各自判断设备归属, 双实例抢设备
  靠人工纪律与 WebUI 冲突检查兜底 (main.py:195-202), 没有结构保证
- 张力 3: **jrgps_feed 生命周期靠调用顺序约定** — start 不重新置 1 的 bug 依旧存在
  (结构性问题, 见 pitfalls.md #R7)
- 张力 4: 零持久化 — 跑步历史/额度只在 app 服务端; PC 侧仅 devices.json + RS session json

## 9. 启动顺序与故障恢复路径 (现状全景)

### 9.1 冷启动 (PC 开机后)
```
systemd user + linger
  → route-studio@<别名> ×N (Restart=on-failure)   # RS 实例自动起, state=idle, session 恢复
  → WebUI 需人工跑 joyrun_up.sh 或手起
      → adopt_orphans: /proc 扫描收养守卫/桥孤儿   (procs.py:118-157)
```
- RS 启动即恢复路线/参数 (`_load`, playback.py:42-52) 但**不自动重连设备** — connect 需人工/API
- WebUI 启动只收养子进程, 不触碰 RS 状态

### 9.2 故障矩阵 (症状 → 现状的恢复路径 → 谁负责)

| 故障 | 现状恢复路径 | 负责层 |
|---|---|---|
| USB 掉线重插 | pg_scan 卡"连接"按钮: 预置→connect→(死绑定则 rs-restart) 重试 (pg_scan.js:128-204) | 人 + RS 卡片 |
| WiFi adb 断 | joyrun_wifi.sh 重连 (IP 不变) / USB 自愈 (tcpip 复位时) (joyrun_wifi.sh:37-55) | 人 + 脚本 |
| MagicOS 拆 provider | RS state=error 死链; 人工 rs-restart 或起 jrpos 桥 (pitfalls #9) | 人 (无自动) |
| adb server 病了 | joyrun_up.sh 入口 kill-server 自愈 (joyrun_up.sh:28-31); 运行中无自愈 | 脚本 (仅启动时) |
| RS 实例崩溃 | systemd Restart=on-failure 拉起; session 恢复但设备需重连 (systemd 单元) | systemd |
| WebUI 重启 | 收养孤儿守卫/桥; 事件/流水线记录清零 (main.py:461-463, README.md:92-94) | WebUI |
| 换新手机 | joyrun_new_device.sh 全流程 (装包→权限→人脸→tcpip→登记→实例→连接) (joyrun_new_device.sh) | 人 + 脚本 |

### 9.3 一键开跑流水线时序 (runner.run_pipeline, reference/webui/runner.py:125-207)

```
[0] alias 锁获取 (非阻塞, busy 拒绝)         runner.py:127-131
[1] 通道解析: USB get-state → WiFi get-state → adb connect 唤醒  runner.py:140
[2] RS status 预检: playing/error → 需 confirm (confirm=true 则先 stop+轮询等待)  runner.py:146-161
[3] adbtools.preset: appops/定位开关/jrstep/jrface/清 feed 残留/jrdevice opt-in  runner.py:163
[4] push_face: magick 1080x1920 → adb push face_use.jpg (失败不阻断)  runner.py:166-169
[5] RS /api/connect (40s 超时)               runner.py:171-179
[6] RS /api/settings 7 字段整包              runner.py:182-187
[7] guard_start: face_watch.py --interval 1.5 (托管子进程)  runner.py:189-190
[8] RS /api/start (若 start=True)            runner.py:192-196
[9] 最终 status 快照 → _record 记录流水线     runner.py:198-201
每步结果进 steps[]; 任何一步失败即短路返回, 记录到 _last_pipeline[alias]
```
对称的 stop 流程 (runner.py:210-267): guard_stop → bridge_stop → (playing/error 需 confirm)
→ error 态只 disconnect / 正常态 pause→stop→(复查非 playing 后) disconnect。

### 9.4 数据一致性现状

- devices.json 是**唯一事实源**, 但只有 WebUI 写它带锁+备份; 脚本直接 json.dump 无锁
  (joyrun_new_device.sh:85-96, joyrun_wifi.sh:19-24) — 并发写会互相覆盖, 现状靠"一次只跑一个脚本"纪律
- RS session 文件每实例独占, 原子写 (.tmp→replace, playback.py:56-59), 无此问题
- 设备侧 Settings.Global 键是共享写面, 写者协调问题见 pitfalls #R5/#R8/#R9
