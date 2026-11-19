# 坑清单完整版 (背景同步)

> 来源: `reference/docs/compatibility.md` §2 (会话实测矩阵) ∪ `docs/00-seed-briefing.md` §5
> ∪ 本次源码通读新发现 (标注〔源码〕, 引用 `reference/` 文件:行号)。
> 每条四段: **现象 / 根因 / 修复(现状) / Rust 重写启示**。
> 状态标注沿用 compatibility.md: 已修复=脚本固化; 已固化=规范; 待修复=确认未修。

## 目录
- 基础设施坑: #1 #2 #3 #4 #5 〔源码〕#R1 #R2
- 注入链路坑: #9 〔源码〕#R3 #R4 #R5 #R6
- 设备/状态坑: 〔源码〕#R7 #R8 #R9 #R10
- app/业务坑: #6 #7 #8 #10 #11 #12 〔源码〕#R11
- 工程债: 〔源码〕#R12 #R13 #R14

---

## #1 vivo 类 ROM: WiFi adb 重连后定位总开关被重置 — 已修复
- **现象**: vivo 断开重连 WiFi adb 后, testprovider 注入失效, 定位总开关被关。
- **根因**: Funtouch OS 在 WiFi adb 会话重建时重置 `cmd location` 的定位使能 (机型特异性, 无公开资料佐证)。
- **修复**: 预置段无条件幂等补开 `cmd location set-location-enabled true`, `|| true` 吞掉华为
  "cmd 被裁剪"的非零退出 (reference/scripts/joyrun_switch.sh:45-46, joyrun_new_device.sh:53-54, webui/adbtools.py:93-95)。
- **Rust 启示**: 预置 (prepare) 是一等公民流程, 不是"装完一次性动作"; 每步必须幂等 + 按机型分支;
  分支依据 = 模式探测结果而非机型硬编码 (android.py:150-164 已有探测)。

## #2 UI 自动化坐标 ≠ 截图像素 — 已固化
- **现象**: 按截图坐标 `input tap` 点错位置。
- **根因**: 截图是缩放渲染图, input tap 用物理像素。
- **修复**: 只信 `uiautomator dump` 的 bounds (face_watch.py:48-78); 已知锚点 vivo 开始卡片
  bbox 96 924 496 1380 (compatibility.md:36)。
- **Rust 启示**: 任何 UI 自动化 (人脸守卫等) 走 uiautomator XML 解析, 不做像素 OCR/模板匹配。

## #3 adb server 陈旧句柄 / tcpip 杀 USB transport — 部分已修复
- **现象**: `no permissions` / `device not found` 假死; `adb tcpip 5555` 后 USB 通道消失。
- **根因**: adb server 长会话句柄陈旧; tcpip 切换天然重置 transport (compatibility.md:38-40)。
- **修复**: joyrun_up.sh 检测 "no permissions" 自动 kill-server+start-server 自愈
  (joyrun_up.sh:28-31); tcpip 场景靠"手机重启后插 USB 重跑"人工规避。
- **Rust 启示**: adb 交互层要内建健康检查 (get-state 探活) + 自愈 (kill-server) + 重试预算;
  命令失败要区分"设备没了"与"server 病了"。

## #4 LSPatch 签名冲突 INSTALL_FAILED_UPDATE_INCOMPATIBLE — 已固化
- **现象**: 补丁包 `install -r` 失败。
- **根因**: 同包名不同签名 (stock vs patched) 不允许覆盖安装。
- **修复**: 先 `uninstall` (丢登录态!), 装完校验 `dumpsys package` signatures
  (compatibility.md:42-45; joyrun_account.sh 走 uninstall→install 流程)。
- **Rust 启示**: 模块部署流程固化为一等操作; "重装丢登录态"要显式提示用户 (登录检查联动坑 #10)。

## #5 run-as 在非 debuggable 包上失败 — 已固化
- **现象**: 看不到 app 私有目录。
- **修复**: 用模块 v8 Diag: `settings put global jrdiag 1` + 重启 app →
  `/sdcard/Android/data/com.joyrunworld.app/files/diag.txt` (compatibility.md:46-47)。
- **Rust 启示**: 设备取证走模块日志/导出通道, 不依赖 shell 特权。

---

## #9 MagicOS 周期性拆 adb test provider — 待修复 (决策项)
- **现象**: honor 上 provider 加入后 17s / 168s 两次被系统拆除; RS 循环遇
  "gps provider is not a test provider" → state=error → `_close_device` 整链死 (compatibility.md:64-72)。
- **根因**: 系统侧 (com.hihonor.lbs) 拆除, 触发条件与"app 进入新的定位场景"相关, 非固定周期;
  mockrunning 注入循环无容错, 一次异常即断链 (playback.py:251-256)。
- **修复(现状)**: UI 提供两种兜底: ① PC 看门狗人工重连 (未自动化); ② 手动起 jrpos 桥
  (进程内注入拆不掉, jrpos_bridge_local.py) (webui/README.md:88-89)。
- **Rust 启示**: 注入通道要有自愈/看门狗; 发送失败重试 N 次再进 error, 而不是一击即死;
  FeedGuard (briefing §6) 的设计直接源于此坑。二选一的修复路线见 decisions-open.md D8。

## 〔源码〕#R3 RS 死绑定: connect 不重连, 只向旧设备重发坐标 — 已有外围自愈
- **现象**: 实例绑着已拔设备后, 对新设备 connect "成功" 但坐标仍发向死设备。
- **根因**: connect 动作在 `self.device` 非空时跳过建连, 仅重发路线首点
  (reference/mockrunning/src/ios_location_controller/playback.py:150-157, 179-181)。
- **修复(现状)**: pg_scan 卡片/WebUI/joyrun_up.sh 三处各自实现 "绑着旧设备 → systemctl
  restart 实例 → 重连" 自愈 (static/pg_scan.js:161-189; main.py:221-239; joyrun_up.sh:109-117)。
- **Rust 启示**: 单守护进程内 DeviceManager 持有所有权后此坑自然消失; "connect 语义"
  必须定义为幂等重绑而非"若无设备才连"。

## 〔源码〕#R4 adb 错误识别靠输出文本嗅探 — 脆弱
- **现象**: adb 命令成败判断混合三种依据: 退出码 + 输出含 "error:/exception/failed/cannot
  connect/unknown command" (小写化匹配) + `cmd location help` 退出码 -1/255 特判
  (android.py:80-96)。
- **根因**: adb shell 命令退出码不可靠 (help 怪癖); 文本嗅探可能误伤含关键词的正常输出。
- **修复(现状)**: 特判白名单; WebUI 侧只用退出码 (adbtools.py:11-22) — 两套标准并存。
- **Rust 启示**: 统一 adb 封装层: 结构化探测 (如逐命令试错 + 明确的成功断言) 取代全文嗅探;
  对 shell 输出断言用精确锚点串。

## 〔源码〕#R5 双写 jrpos 竞态 — 潜在
- **现象**: RS (settings 模式, interval 1s) 与 jrpos 桥 (0.45s) 同时写 jrpos 时互相覆盖。
- **根因**: jrpos 无写者协调; 桥的用途场景 (RS 已 error) 与 "RS 还活着" 并不互斥,
  bridge-start 是纯人工判断 (main.py:413-423)。
- **修复(现状)**: 靠运维纪律。
- **Rust 启示**: 每设备一个注入写入者; 桥/看门狗合并进状态机, 写者切换是状态转移的一部分。

## 〔源码〕#R6 GpsFeed 参数未变也需秒级重注入 — 易漏
- **现象**: 只写一次 jrpos 后 app 判 GPS 过期停更。
- **根因**: app 校验 fix 时间戳; GpsFeed 对未变化的 raw 仍按 ≥1s 周期重发
  (reference/lsp-module/com/poc/jrpatch/GpsFeed.java:96-99)。
- **修复(现状)**: 模块内已处理。
- **Rust 启示**: 若 PC 侧直发 testprovider, 停止播放前 provider 保持; 若做 "暂停" (paused),
  settings 模式下坐标源停更 → app 侧 GPS 会过期, 语义上暂停≠冻结, 需保持最后一次位置的时间戳心跳。

---

## 〔源码〕#R7 stop→start 后 jrgps_feed=0, 注入死亡 — bug 依旧 (briefing 实证)
- **现象**: settings 模式下 stop → 换路线 → start, 蓝点不动。
- **根因**: feed=1 只在 connect 设 (android.py:172); stop/clear-route/disconnect 全部走
  clear() 置 0 删 jrpos (android.py:212-226, playback.py:127-138, 206-212); **start 无重新置 1
  逻辑** (playback.py:182-191)。
- **修复(现状)**: 无结构性修复; 只能重新 connect。
- **Rust 启示**: feed 开关必须是播放状态机的**衍生量** (playing 且 mode=settings ⇒ feed=1,
  离开 playing ⇒ 收尾清理), 在状态机转移表里单点定义, 不散落在动作处理器。

## 〔源码〕#R8 双实例抢同一台手机 (设备级全局键互踩) — 靠外围兜底
- **现象**: 8765/8766 同时绑 huawei, 一方 stop/clear 掐断另一方注入。
- **根因**: jrgps_feed/jrpos 是设备级 Settings.Global, RS 无设备所有权概念;
  RS connect 也不检查其他实例是否占用 (playback.py:150-157)。
- **修复(现状)**: WebUI prepare 冲突检查 — 任一端口该 serial 处于 playing/paused 即拒绝预置
  (main.py:195-202); 双绑定本身无检查。
- **Rust 启示**: 设备独占所有权必须进状态机 (briefing §6 DeviceManager); 全局键写入前
  校验所有权, 或干脆每设备独立键命名空间 (需与模块协议协商, 模块不改则键名冻结)。

## 〔源码〕#R9 预置会清 feed/jrpos — 已有冲突检查
- **现象**: 对 playing 设备执行 prepare 直接掐断进行中的注入。
- **根因**: preset 无条件 `settings put global jrgps_feed 0` + `settings delete global jrpos`
  (reference/webui/adbtools.py:106-107)。
- **修复(现状)**: prepare 冲突检查 (main.py:195-202)。
- **Rust 启示**: 同 #R8; 任何"清残留"操作都要先做占用判定, 原子地"查占+清"。

## 〔源码〕#R10 状态文件不含 platform → 空闲实例 status 显示 platform=ios — 已固化无害
- **现象**: route-studio@honor 空闲态 status 返回 platform=ios, connect 后自纠。
- **根因**: PlaybackController 默认 platform="ios" (playback.py:33), session json 只存
  name/points/settings (playback.py:57-58), platform 不落盘。
- **Rust 启示**: 状态持久化要覆盖会改变行为展示的字段; 或 platform 推导为连接的衍生量。

---

## #6 荣耀 DNP-AN00 / Android 16 实测四项 — 已固化
- TLSv1 告警无害 (系统 Conscrypt 行为); 「系统繁忙」是服务端原样 msg (坑 #10 相关);
  校园网异网段 WiFi adb 不可达 (devices.json wifi 字段场景化); 「定位中」灰按钮是
  jrpos/jrgps_feed 均为 null 的预期态 (compatibility.md:49-55)。
- 附加: MagicOS 省电策略停后台定位, 需关电池优化/多任务加锁 (compatibility.md:55)。
- **Rust 启示**: 健康判定要区分"未配置"与"故障"; 换网段是 WiFi adb 通道的现实约束,
  通道解析 (USB 优先→WiFi→connect 唤醒, runner.py:76-92) 要保留。

## #7 app 接口清单 (只读事实) — 已固化
- base `https://apiapp.joyrunworld.cn`; 40+ 端点见 reference/docs/HANDOFF.md:50-58
  (含服务端反作弊回查 /sch/run/asyncDetection)。
- **Rust 启示**: 不与 app 协议对接 (app 在手机上自己上报), 但改动上报链路行为前要看这张表。

## #8 app 本地持久化近乎为空 — 已固化
- shared_prefs 仅 65B 空表 + 广告 SDK prefs; 数据全在服务端 (compatibility.md:61-63)。
- **Rust 启示**: 无本地状态可篡改路径; 一切业务事实以服务端返回为准。

## #10 新机装补丁 ≠ 有登录态 — 已固化 (onboarding 检查项)
- **现象**: 未登录 app 全页"加载失败+系统繁忙", 与时间窗无关。
- **取证**: jrdiag 法查 FlutterSharedPreferences/FlutterSecureStorage 是否生成
  (compatibility.md:74-78)。
- **待办**: joyrun_new_device.sh 加登录校验 (compatibility.md:93)。
- **Rust 启示**: 新设备接入流程必须有"登录检查"步骤; 预置完成 ≠ 可开跑。

## #11 jrdevice_rand=1 → 服务端不认设备 — 已固化
- **现象**: 随机 ANDROID_ID 后登录报"系统繁忙/设备过多"。
- **根因**: ANDROID_ID 按 签名+用户+设备 派生, 是服务端 deviceId 依据; shell 视角与 app
  进程内视角不同值 (DeviceHook.java:13-19 注释; RUNBOOK §6)。
- **修复**: `jrdevice` 固定值 + `jrdevice_rand=0`; **已值绝不覆盖** — preset 的 device_identity
  只在设备当前值为空且 registry 配置了才写 (reference/webui/adbtools.py:113-128)。
- **Rust 启示**: "绝不覆盖已有身份"是不可违反的写策略, 预置逻辑里要显式表达。

## #12 跑步未正常结束留"未结束跑步" — 已固化
- **现象**: 再次开始报繁忙。
- **根因**: 服务端 checkUnFinish; PC 侧 stop 只停注入, app 侧流程没走完 (RUNBOOK §5 真跑流程)。
- **修复**: 停止流程按 app 侧协议走完 (app 点停止→结束→确认上传)。
- **Rust 启示**: "停止"语义有两层: 注入停止 (PC) 与跑步结束 (app) — Rust 版要么把 app 侧
  交互纳入流程提示, 要么至少在停止时提示未走完的 app 侧步骤。

## 〔源码〕#R11 模块默认值与预置值不一致 — 已固化
- **现象**: 未跑过预置的新设备步频 118 (模块默认, StepHook.java:40,197), 预置后 131
  (adbtools.py:100)。
- **Rust 启示**: 配置默认值集中在一份 schema; 预置写值与模块默认值要同源。

---

## 工程债 (源码通读新发现)

## 〔源码〕#R12 adb 路径三处配置源不统一
- RS: `ADB_PATH` env 或 PATH (android.py:64); WebUI: `WEBUI_ADB` 或硬编码
  `~/.local/bin/adb` (webui/adbtools.py:6); scripts: `ADB` env 或同一硬编码 (joyrun_up.sh:12)。
- **Rust 启示**: 单一配置层 (config 文件 > env > 默认探测), 一处声明。

## 〔源码〕#R13 WebUI 运行时状态全在内存
- 事件流 500 条环形、流水线记录、托管子进程句柄均不落盘 (main.py:21-32, runner.py:16,
  procs.py:16); WebUI 重启靠 /proc 扫描收养孤儿, cmdline 字符串匹配脆弱
  (procs.py:118-157, bridge 参数取 toks[1])。
- **Rust 启示**: 守护进程若管子进程, 需要持久的进程台账 (pidfile + 启动时间戳校验), 而非
  cmdline 嗅探; 台账与设备所有权同源。

## 〔源码〕#R14 运动学有两套并存 + 校验不一致
- CLI `play` (device.py:148-179) 用每段随机速度/每段固定横向偏移; Web API 用 Motion 类
  (正弦速度波 + 平滑横向噪声, motion.py:70-107) — 同一参数两种轨迹。GPX: web 路径 ±85/±180
  且需 ≥0.1m 总长 (motion.py:8-19), CLI load_points ±90/±180 (gpx.py:62-63)。
- **Rust 启示**: 重写只保留一套运动学引擎 (Motion 语义), 明确"以哪套为兼容基准"是决策项
  (见 decisions-open.md D2 关联); 坐标校验统一。

## 附加观察 (不成坑, 记录在案)
- RS `/api/status` 每次返回完整 route.points (最多 1 万点) — loopback 上无碍, Rust 版若
  前端轮询频繁可考虑增量/瘦身字段。
- tick 的 `dt = min(pending, interval*2)` (playback.py:243-244): PC 挂起后**不补射**,
  模拟耗时落后墙钟 — 这是防爆射的设计特性, 重写时保留语义或显式改成"追时"需决策。
- Origin 校验"无 Origin 放行" (web.py:80-82, main.py:352): 本机 curl/脚本可用, 但也意味着
  任何本机进程可调 API — 单用户工作站语境下接受; Rust 版若加鉴权是决策项。
- joyrun_switch.sh 会停**所有**实例播放 (joyrun_switch.sh:37-41), WebUI 流水线只动目标端口
  (runner.py:1-2) — 有意差异, 多机时代以 WebUI 语义为准。
