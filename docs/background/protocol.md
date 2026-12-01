# 协议参考手册 (背景同步)

> paceghost 全部对外/对内接口的事实标准登记。Rust 重写若选择"兼容"即以本文为准;
> 若选择"全新"也必须理解本文再偏离。引用为 `reference/` 快照的 `文件:行号`。
> ⚠ 与 00-seed-briefing 的差异: status 的 `state` 枚举还含 **completed**
> (playback.py:250), briefing §4 漏列; 本文以源码为准。

## 1. RS HTTP API (Route Studio, 每实例 :876x)

服务边界: 仅监听 `127.0.0.1` (web.py:118-120); Host 头必须 localhost/127.0.0.1 (web.py:33-35);
POST 校验 Origin 未给时放行、给了必须等于 `http://<Host>` (web.py:80-82) —
即 curl/脚本无 Origin 可直接调; 浏览器跨源被拒。强制 `Content-Type: application/json` (web.py:83-84),
body 1B~2.5MB (web.py:85-87)。错误统一 `{"error": "<消息>"}`: POST 失败 400 (web.py:110-111), GET 失败 500 (web.py:70-71)。

### 1.1 GET /api/status (playback.py:83-94 → web.py:55-57)

```json
{
  "state": "idle|connecting|ready|playing|paused|completed|error",
  "connected": true, "udid": "ANDROID_DEV_001", "platform": "android",
  "diagnostics": {              // AndroidDevice.diagnostics() (android.py:129-132); 未连接为 null
    "horizontal_accuracy": true, "sensors": false, "raw_gnss": false, "mock": true,
    "mode": "testprovider|settings",
    "options": {"provider":"gps","gps_accuracy":5.0,"network_accuracy":50.0,"network_interval":5.0},
    "injections": {"gps": {"lat":..,"lng":..,"accuracy_m":..}}
  },
  "devices": [{"udid":"..","platform":"android","type":"ADB / device"}],   // 每3s发现结果 (playback.py:258-275)
  "discovery_error": null,
  "error": null,                          // 最近一次动作错误; ValueError 不置 error 态
  "route": {"name":"校园循环01","points":[{"lat":..,"lng":..}]},
  "real_current": null, "wda_error": null, // iOS 专属 (Android 恒 null, android.py:249-250)
  "settings": {7字段, 见 §1.4},
  "current": {"lat":..,"lng":..},          // 最后成功下发的模拟坐标 (非 GPS 回读, playback.py:100-101)
  "speed_kmh": 13.33,
  "distance_m": 351.2, "elapsed_s": 120,   // Motion 计量 (motion.py:74-77)
  "total_m": 351.2, "laps": 0
}
```

### 1.2 状态机 (playback.py:112-227, 229-256)

```
idle ──route──▶ idle/ready ──connect──▶ connecting ──ok──▶ ready ──start──▶ playing
                                     └─fail─▶ error      │                 ├─pause─▶ paused ──pause──▶ playing
playing ──motion.advance done──▶ completed               │                 └─stop──▶ ready
playing/paused ──stop──▶ ready ──disconnect──▶ idle
任意动作抛非 ValueError ──▶ error (playback.py:222-226); connect 失败也 error (playback.py:163-168)
```

- **connect 幂等陷阱**: 已有 device 时 connect 不重连, 只向旧绑定重发路线首点 (playback.py:150-157) —
  实例绑着已拔设备时必须重启实例 (systemd) 才能换设备 → WebUI/rs-restart 与卡片自愈的由来
- **tick**: 20ms 醒; `pending_time` 累积到 interval 才步进; 单次步进 `dt = min(pending, interval*2)`
  防挂起后爆发补射 (playback.py:231-244); 发送超时 8s (playback.py:96-99)
- **错误路径**: 发送失败 → state=error + `_close_device` (playback.py:251-256) — 坑 #9 拆 provider 时整链死于此

### 1.3 POST 端点 (全部 `{"error":...}` 400 on 失败)

| 端点 | 请求 | 语义/锁定 (引用) |
|---|---|---|
| `/api/route` | `{points:[{lat,lng}...], name}` | playing/paused → 400 "Stop playback before replacing the route" (playback.py:117-126); 校验见 §6 |
| `/api/clear-route` | `{}` | 先向设备 clear 注入再清路线 (playback.py:127-138) |
| `/api/settings` | 7 字段整对象 | **整对象替换**, 缺字段回落默认; playing → 400 "Pause before changing parameters" (playback.py:139-145, motion.py:33-49) |
| `/api/connect` | `{platform:"android", udid}` 或 `{platform:"android", address:"ip:5555"}`; 可带 `android_options` | playing/paused → 400 "Stop before changing the device" (playback.py:150-181); 连接期间探测注入模式 (android.py:139-174); timeout 40s 由 call() 兜底 |
| `/api/pair` | `{address, code(6位)}` | adb pair, 已连接时拒绝 (playback.py:146-149, android.py:106-109) |
| `/api/start` | `{}` | 需已连接+有路线; 从 ready 新建 Motion, 从 paused 续跑 (playback.py:182-191) |
| `/api/pause` | `{}` | playing→paused, speed 清零 (playback.py:202-205) |
| `/api/stop` | `{}` | state→ready; **调用 device.clear()** (playback.py:206-212) — settings 模式即清 jrgps_feed/jrpos (android.py:212-226) |
| `/api/disconnect` | `{}` | state→idle, close 设备 (clear + 还原 appops, android.py:242-247) |
| `/api/position` | `{lat,lng}` | 手动定点; playing → 400; 范围 ±85/±180 (playback.py:192-201) |
| `/api/import` | `{gpx:<文本>, name}` | ≤2MB; 禁 `<!DOCTYPE`/`<!ENTITY` (大小写不敏感); trkpt 优先, 无则 rtept (web.py:18-29, 92-93) |
| `/api/search` | `{query}` | 代理 Nominatim, limit 5 (web.py:94-105) |
| `/api/health` | GET | `{"app":"ios-location-controller","version":"2.0"}` (web.py:58-60) |

### 1.4 settings 7 字段与校验 (motion.py:22-49)

| 字段 | 默认 | 范围 |
|---|---|---|
| speed_kmh | 5.0 | 0.1..300 |
| interval | 1.0 | 0.1..10 |
| speed_variation_pct | 10.0 | 0..80 |
| lateral_variation_m | 1.0 | 0..20 |
| variation_period | 12.0 | 2..120 |
| loop | false | bool |
| random_seed | 42 | int 0..2147483647 |

未知字段/类型不符一律 ValueError (motion.py:33-35)。整包替换语义 + 前端 7 字段强制
(WebUI main.py:442-448 "settings 必须为完整 7 字段对象")。

**生产参数** (RUNBOOK §3 / scripts 固化): speed_kmh 13.33, variation_pct 3, lateral 1.5,
period 10, loop true, seed 14 (joyrun_switch.sh:71-73)。

### 1.5 android_options (connect 可选, android.py:15-45)

`{provider: gps|network|both, gps_accuracy:0.1..10000, network_accuracy:0.1..10000, network_interval:0.1..60}`
; 仅 testprovider 模式消费; network provider 有独立节流 (android.py:196-199)。

## 2. 注入通道协议 (adb 命令精确序列)

### 2.1 模式探测 (connect 时, android.py:150-164)

```bash
adb -s <udid> get-state                      # 必须 "device"
adb -s <udid> shell cmd location help        # 输出含 "set-test-provider-location"?
#   含 → mode=testprovider
#   否则 → _connect_via_app(): 补丁包在位检查 (pm list packages 含 com.joyrunworld.app)
#          appops set com.joyrunworld.app android:mock_location allow
#          settings put global jrgps_feed 1     ← feed=1 只在此处设置 (android.py:166-174)
```
已知怪癖: 部分设备 `cmd location help` 退出码 -1/255 但输出正常, RS 按"无 stderr + 有
'Location service commands:' 头"特判放行 (android.py:80-91)。

### 2.2 testprovider 通道 (android.py:192-210)

```bash
adb shell appops set com.android.shell android:mock_location allow   # connect 一次 (android.py:160)
adb shell cmd location providers add-test-provider gps \
    --requiresSatellite --supportsAltitude --supportsSpeed --supportsBearing   # 首次 (android.py:201)
adb shell cmd location providers set-test-provider-enabled gps true            # 首次 (android.py:203)
adb shell cmd location providers set-test-provider-location gps \
    --location "<lat:.8f>,<lng:.8f>" --accuracy 5.0                             # 每点 (android.py:205-206)
# 清理: remove-test-provider gps (逐个已注册 provider, android.py:231-238)
# close: 还原 appops 原值 (connect 时记录, android.py:244-245)
```
options.provider=both 时 gps+network 双发; network 受 network_interval 节流不回补 (android.py:196-199)。

### 2.3 settings 通道 (android.py:185-191, 212-226)

```bash
# 注入 (每点):
adb shell settings put global jrpos "<lat:.8f>,<lng:.8f>,<accuracy>"   # 精确 8 位小数
# 清理 (clear()):
adb shell settings put global jrgps_feed 0
adb shell settings delete global jrpos
```
执行端在手机内 GpsFeed 线程 (GpsFeed.java): 200ms 轮询 (63-68); 读 `jrgps_feed`(0/1) 与
`jrpos`; **坐标串未变时仍需每 ≥1000ms 重发一次 Location** 防 app 判 GPS 过期 (96-99);
`parse`: ≥2 段, lat∈[-90,90], lon∈[-180,180], 第 3 段 accuracy 缺省 5.0 (129-142);
inject 时合成 speed = 相邻两次位置距离/dt (0.2s<dt<30s 才算, 165-170); altitude 固定 10m
(171-173); gps provider accuracy 原值, network provider accuracy=max(acc,50) (175-184);
**feed=0 时释放 mock provider** (removeTestProvider gps/network, 84-90, 111-127)。

### 2.4 jrgps_feed 生命周期不变量 (重写必须结构性保证)

1. `jrgps_feed=1` **只在** `_connect_via_app()` (settings 模式 connect) 设置 (android.py:172)
2. 任何 `device.clear()` (stop/clear-route/disconnect/close/错误关闭) 置 0 并删 jrpos
   (android.py:212-226, playback.py:130, 211)
3. **`/api/start` 不会重新置 1** (playback.py:182-191 无该逻辑) → stop→换路线→start 后注入死亡
   (226-11-18 22:07 实证 bug; briefing §3)
4. `jrgps_feed`/`jrpos` 是设备级全局: 双实例绑同一台手机时一方 clear 掐断另一方 (8765/8766 抢
   huawei 实证)
5. 预置 `preset()` 无条件清 jrgps_feed/jrpos (adbtools.py:106-107) → 对 playing 设备执行预置 =
   掐断注入; WebUI prepare 以"该 serial 是否在任一端口 playing/paused"做冲突检查 (main.py:195-202)

## 3. Settings.Global 键位表 (PC ↔ 模块的 ABI, 冻结)

| 键 | 值/格式 | 写方 | 读方 | 默认 |
|---|---|---|---|---|
| `jrpos` | `"<lat>,<lng>[,<acc>]"` 8 位小数 | RS set_point / jrpos 桥 / gpsbridge.py | GpsFeed 200ms | — |
| `jrgps_feed` | 0/1 | RS connect/clear、preset、桥不写 | GpsFeed | 0 (GpsFeed.java:77) |
| `jrstep_cadence` | 步/分 int | preset/step-cadence API/stride_sync | StepHook 每秒热读 | 118 (StepHook.java:40,197) |
| `jrstep_on` | 0/1 | preset/step-cadence | StepHook | 1 (StepHook.java:41) |
| `jrstep_real` | 0/1 (放行真实传感器) | 人工 | StepHook | 0 (StepHook.java:42) |
| `jrstep_base` | 累计步初值 int | 人工 | StepHook | 0=自动 (1000+时间戳%3000, StepHook.java:145-146) |
| `jrface_on` | 0/1 | preset/人工 | FaceHook | 1 (FaceHook.java:255-259) |
| `jrface_src` | 源图绝对路径 | 人工 (face_set.sh 会删) | FaceHook 最高优先 | — (FaceHook.java:203-219) |
| `jrdevice` | 16 hex ANDROID_ID 覆盖 | preset opt-in (绝不覆盖已有值) | DeviceHook | — |
| `jrdevice_rand` | 0/1 每启动随机 | preset 归 0 | DeviceHook 启动线程 | 0 (DeviceHook.java:89-117) |
| `jrdiag` | 1 → 导出 shared_prefs 至 diag.txt | 人工 | Diag | 0 |
| `secure location_mode` | 3=高精度 | preset (仅 settings 模式机型) | 系统服务 | — (adbtools.py:97-99) |

合成步数引擎 (StepHook.java:144-189): 100ms tick; 步频 = cadence×(1±3% 慢漂 ±1% 抖动);
每步向 `step_detection` sink 发 1, 每 1s 向 `step_count` 发累计值; 真实传感器事件只在
合成未运行/无订阅/jrstep_real=1 时放行 (112-127)。

人脸顶替 (FaceHook.java): hook `ImageCaptureProxyApi.takePicture` — 自建临时文件写入
resolveSource() 结果, 直接回调 onImageSaved(null), 相机不开 (57-102); 源图顺序:
`jrface_src` → app 外部私有目录 `face_use.jpg` → 内部 files → `/sdcard/Download/` → 模块
APK 内置 `assets/face.jpg` (203-219)。备用路径 hook imagepicker takeImageWithCamera (108-139)。

Mock 放行 (MainHook.java:42-111): `setMockEnable(true)` / `isMockEnable→true` /
`isFromMockProvider→false` / `isMock→false` / `AppOps.checkOp(含 mock_location)→MODE_IGNORED(1)`。

设备标识 (DeviceHook.java): hook `Settings.Secure.getString` 的 `android_id` 读取 →
`jrdevice`(16hex) 或 `jrdevice_rand` 随机值; **ANDROD_ID 按 签名+用户+设备 派生, shell 视角与
app 进程内视角不同值** (DeviceHook.java:13-19 注释, 坑 #11 根因)。

## 4. GPX 与路线校验

- `/api/import` (web.py:18-29): 文本 ≤2MB; 拒绝 DOCTYPE/ENTITY (XXE 防护, 大小写不敏感子串);
  `trkpt` 优先, 空则 `rtept`; 点经 route_points() 校验
- `route_points` (motion.py:8-19): 列表 2..10000 点; lat∈[-85,85], lng∈[-180,180] (注意比 GPX
  标准的 ±90 紧); 全线总长 ≥0.1m
- CLI `load_points` (gpx.py:55-69) 另一套: 只认 trkpt, 支持 `<time>`, lat ±90 — 与 web 路径不一致
- GPX 输出: RS 前端导出 (app.js), creator "Route Studio"; 仓库样例见 reference/config/*.gpx
- 播放点计算 (motion.py:70-107): 速度波 `speed = base × (1 + pct/100 × sin(2π·elapsed/period + 相位))`;
  相位由 random_seed 决定 (motion.py:78); 横向摆动 _LateralNoise 平滑随机游走 + 节点处
  sin(π·fraction) 收敛保证角点不出路线 (52-67, 100-105)

## 5. WebUI HTTP API (:8800, reference/webui/main.py)

安全: Host 校验同 RS (249-251); Origin 白名单 `^https?://(127.0.0.1|localhost)(:\d+)?$` 仅对
`/api/face|step-cadence|prepare|rs-restart` 放行跨源 (RS 卡片跨源调) (327-340, 349-353);
Content-Type json; body ≤30MB (357-359)。

| 端点 | 方法 | 语义 (引用) |
|---|---|---|
| `/api/overview` | GET | 聚合: devices 卡片 (通道/RS status/守卫/桥/流水线/busy) + 未登记设备 (main.py:35-92); 并发 8 线程拉各实例 status (73-74) |
| `/api/adb-list` | GET | `adb devices -l` 解析 `{serial,state,model,usb,transport_id}` (adbtools.py:25-46) |
| `/api/events` | GET | 最近 120 条事件 (main.py:293-296) |
| `/api/registry` | GET/POST | devices.json 读/整存 (POST 先备份) (store.py:75-87) |
| `/api/device-log?alias=` | GET | 设备 jrpatch.log tail 40 (main.py:300-314) |
| `/api/face` | POST | `{alias|serial, filename, data_b64}` → 落盘 work/face → magick 1080x1920 → adb push face_use.jpg → 更新 registry (main.py:95-136) |
| `/api/step-cadence` | POST | `{serial, cadence 80..220}` → 写 jrstep_cadence+jrstep_on=1, 同步 registry (main.py:139-169) |
| `/api/prepare` | POST | `{serial, requester_port?}` 设备预置; playing/paused 冲突检查; 未登记设备用默认参数 (main.py:172-218); preset 步骤表见 adbtools.py:84-110 |
| `/api/rs-restart` | POST | `{alias}` systemctl --user restart route-studio@alias; **playing 拒绝** (main.py:221-239) |
| `/api/devices/<别名>/run` | POST | 一键开跑流水线; playing/error 需 `{"confirm":true}` (runner.py:125-207) |
| `/api/devices/<别名>/stop` | POST | 停守卫+停桥+pause+stop(+disconnect); playing/error 需 confirm; error 态只 disconnect (runner.py:210-267) |
| `/api/devices/<别名>/guard-start|guard-stop|bridge-start|bridge-stop` | POST | 托管子进程控制 (main.py:402-423, procs.py:160-184) |
| `/api/devices/<别名>/connect|disconnect|start|pause|stop` | POST | RS 透传, connect 自动选通道 (main.py:425-441) |
| `/api/devices/<别名>/settings` | POST | RS 透传, 强制 7 字段 (main.py:442-448) |

一键开跑的 settings 默认包 (runner.py:182-185): speed_kmh 取 registry, 其余 interval 1.0 /
pct 3.0 / lateral 1.5 / period 10.0 / loop true / seed 14。

## 6. 业务侧约束 (服务端, 不可改)

- 时间窗 **06:00-23:00** 服务端校验; 日额度 **4.0km/账号/天**; 单跑步服务端限一个
  (RUNBOOK §0.6, §8; briefing §5)
- 围栏判定只在定位初始化评一次, 进栏后锁存 (RUNBOOK §8)
- 上报核心端点 (`/sch/run/start|finish|faceDetect|checkUnFinish|checkRunUpperLimit|asyncDetection` 等 40+)
  见 reference/docs/HANDOFF.md:50-58; app Dart 层不走系统代理, mitm 抓不到 (compatibility.md:77)
- 有效配速实证: 4'53"/km 无效, 5'11" 及更慢有效 (RUNBOOK §8)

## 7. 子进程与脚本接口

- face_watch.py: `--serial X --interval 1.5 [--once|--no-tap]`; 每 interval 秒 uiautomator dump →
  解析 bounds 中心 → 「本人验证」存在且「确定」可见时 tap 最下方的确定按钮 (face_watch.py:48-78, 108-132)
- jrpos_bridge_local.py: `python3 jrpos_bridge_local.py <rs端口> <serial>`; 0.45s 轮询 RS status
  的 current, 坐标变化才写 jrpos, accuracy 固定 5.0 (jrpos_bridge_local.py:10-46)
- gpsbridge.py: 独立无 RS 注入器 (probe/point/serve/off 四子命令), 0.5s 步进插值
  (gpsbridge.py:95-138) — RS 之外的替代路径, 诊断用
- mock_gps.py: 最早期的 cmd location 实验 (probe/arm/feed/route/disarm/dance), 含
  "remove-test-provider 清 lastKnown → 探测返回 false" 的规避技巧 (mock_gps.py:1-20)
- stride_sync.py: `cadence = speed_kmh×1000/60 / (stride_cm/100)` (stride_sync.py:53);
  pg_sensor.js 卡片在同式上叠加 `×(1 + lateral_variation_m/50)` 摆动增益 (pg_sensor.js:39-47)

## 8. M2 多设备 API (runst 扩展, 2026-11-19 实现)

> RS 无此层 — 这是 runst 单守护进程多设备的扩展面。M1 的 RS 兼容端点保留,
> 绑定 `fleet.active_key()` (最近一次成功连接的会话; 无则 400 `{"error":"no active device"}`)。

- `GET /api/fleet` → `{active, sessions:[{key, status(RS DTO)}], discovered:[{udid,platform,type}], registry:[条目], guards:{key:report}}`
- `POST /api/fleet/connect {platform:"android", udid?|address?, android_options?}` → `{key, status}`;
  同 key 或同物理设备 (通道实际 serial) 的第二个会话 400 `already has an active session`
- `POST /api/fleet/{key}/disconnect` → `{ok:true}` (幂等, 同时停守卫)
- `POST /api/fleet/{key}/{start|pause|stop|position|route}` → **直接返回该会话 status DTO**
  (RS finish 语义; 与 connect 的 {key,status} 包装不同 — 前端只需成功后刷新 fleet)
- `POST /api/fleet/{key}/import {gpx,name?}` → `{points:[{lat,lng}],name}`
- `POST /api/fleet/{key}/face {filename,data_b64}` → `{ok,detail}`; body 上限 30MB
  (WebUI main.py:357-359; RS 端点仍 2.5MB), 解码后 1KB~20MB 校验
- `POST /api/fleet/{key}/step-cadence {cadence 80..220}` → 写 jrstep_cadence+jrstep_on=1
- `POST /api/fleet/{key}/guard-start|guard-stop` → `{ok, report}` (uiautomator 守卫任务)
- `POST /api/fleet/prepare {serial}` → playing/paused 冲突 409 → `{steps:[{step,ok,detail}]}`
- `POST /api/fleet/onboard {serial}` → 10 步接入状态机 `{steps, done, manual}`;
  人工节点: 授权弹窗 / 华为指纹装包 / 登录 (jrdiag) / (可选) 选图
- `GET|POST /api/registry` → devices.json (jr-registry 校验 + 备份轮换)
- `GET /api/fleet` 的 `wifi: [{name, kind, address}]` — `adb mdns services` 无线调试服务
  (kind: `pairing` 待配对 / `connect` 已配对可连 / `legacy` tcpip 广播), 每 3s 刷新
- `POST /api/fleet/pair {address, code}` → `adb pair` (6 位码校验; 码不落日志)

看门狗 (D8-A): 每会话 error 态自动重连+续跑, 退避 2/5/10s, 预算 3 次后停手等人工。

## 9. M3 一键流水线 / 设备运维 / 地点搜索 (runst 扩展, 2026-11-20 实现)

> 行为基准: `reference/webui/runner.py` (run/stop_pipeline 的 confirm 语义与步骤顺序)
> 与 `reference/mockrunning/.../web.py:94-105` (地点搜索代理)。

- `POST /api/fleet/{key}/run {confirm?:bool}` → `{ok, steps:[{step,ok,detail}]}`;
  顺序与 runner.py:125-207 等价: (confirm 时) stop 并轮询 ≤8s → 预置 (逐子步骤) → 人脸
  (registry 非空才推) → **connect** (error 态重建通道, ready 态幂等; 失败即终止) →
  settings 整包 → 守卫 (1.5s, 已在跑则复用) → start → 终态。playing/error 未确认 → 409
  `{error, confirm_required:true}`; 只有 start 失败使整体 `ok=false` (connect 失败提前终止)。
  同一设备的 run/stop-pipeline 互斥 (第二个并发请求 400 `该设备的流水线正在执行中`)。
- `POST /api/fleet/{key}/stop-pipeline {confirm?:bool}` → `{ok, steps}`; 守卫总是先停并置
  台账 false; playing/paused/error 未确认 → 409; error+confirm 仅 disconnect; 正常态
  pause → stop → sleep 1s → 复查 (仍在 playing 则跳过 disconnect 防误伤) → disconnect。
- `GET /api/fleet/{key}/device-log?lines=40` → `{log, channel}`; `lines` 夹取 1..=10000,
  读设备端 `jrpatch.log` tail; adb 失败 → 400 `{error}`。
- `POST /api/fleet/wifi-enable {serial}` → `{ok, address}`; `tcpip 5555` → 等 adbd 恢复
  (`wait-for-device`) → 重试读 wlan0 首个 inet IPv4 (~10s 窗口) → `adb connect ip:5555` →
  registry 条目 `wifi` 回写; 任一步失败 → 400 `{error, detail}` (serial 必须已登记)。
- `POST /api/fleet/{key}/settings` → 该会话应用 7 字段整包 (RS `/api/settings` 语义),
  成功返回该会话 status DTO; playing 时 400 `Pause before changing parameters`。
- 人脸直传成功后 registry `face` 指向落盘源图; 步频写入成功后 registry `cadence` 同步
  (WebUI main.py:134/165 语义)。
- `POST /api/search {query}` → `{results:[{name,lat,lng}]}` — RS web.py:94-105 等价:
  query 去空白后 1..=200 字符否则 400 `请输入有效地点`; 上游 Nominatim
  (`q/format=jsonv2/limit=5/addressdetails=1`, 固定 UA `RouteStudio/2.0 ...`, 10s 超时),
  name 截 300 字符, 上游 `lon` → 响应 `lng`。偏差: 非字符串 query 按无效拒绝
  (RS 的 `str()` 会宽松转换数字等)。
- 启动恢复: `<state_dir>/fleet.json` (`{sessions:[{key,target,guard,playing}]}`) 在
  `AppState::new` 时由后台任务逐条 `connect`; 上次 `playing=true` → 自动续跑, 否则立即
  Stop 清掉 connect 时 arm 的残留注入; 上次守卫在跑则重拉 1.5s 守卫 (best-effort,
  失败仅 warn)。Fleet 每 2s 做一次去重快照, 保证播放状态能进台账。
  guard-start/guard-stop 与两处 disconnect 会维护该台账。
- 前端地图编辑器草稿: localStorage `runst-draft-v1:<key>` (`{points,name}`), 载入时校验
  ≤10000 点 / 坐标范围; 地点搜索只平移地图或 `position` 切定位, 不改路线 (RS 同款)。


## 7. runst 增量: 防检测 v10.1 + 运行期拟真 (2026-11-27, 与上文 RS 基线的偏差)

RS 基线条目 (§1.4/§2.2/§2.3/§5 的固定 accuracy 5.0、seed 14 等) 仍由对应代码
在 factor=1.0/手工 settings 下保持字节兼容 (argv_lock 测试锁死); 生产路径的偏差:

- **InjectChannel::set_point 增 `accuracy_factor`**: 两通道精度 = 基准 × 漂移因子
  (0.7~1.9, 目标每 10~25s 换一次、smoothstep 插值, 钳 ≥3m)。命令格式不变
  (testprovider `--accuracy` 仍是单个 float; jrpos 仍是 3 段)。
- **减速带**: 播放经过 180~420s 后偶发 25~60s sin² 带 (中心降至 0.45~0.75×),
  间隔 240~660s; 通过缩放基准配速实现, UI 读数与注入数据同步。
- **一键流水线 random_seed 每跑随机** (pipeline::run_seed, 替代 §5 固定 seed 14):
  横向抖动/配速相位/精度游走/减速带位置天天不同, 同路线轨迹不再逐日重合。
  `/api/settings` 手工路径语义不变 (seed 由请求体决定)。
- **海拔由设备端合成 (jrpatch v10.1)**: 真机实测 vivo `cmd location` 不支持
  `--altitude`, 故海拔不进注入协议 — GpsFeed 注入 `terrainM(lat,lon,t)`
  (坐标地形, 同址同高 + 分钟级垂直噪声), 且 app 进程内 hook `Location.getAltitude`
  仅对无海拔 (NaN) 点兜底同一函数。取证: 首次合成打
  `getAltitude synth first=…` 到 logcat (XposedBridge 通道)。
