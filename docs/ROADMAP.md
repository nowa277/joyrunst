# 🚧 ROADMAP 草案 — 方向未定, 全部内容待用户拍板后修订 🚧

> **方向未定 — 本文档全部内容为草案, 等用户拍板 (docs/background/decisions-open.md) 后修订。**
> 在 D1/D2/D4/D5/D11 最小拍板集完成之前, 不启动 M1, 不写任何 Rust 代码。
> 骨架来自 00-seed-briefing §6 的 M1/M2/M3 分期结论, 本文仅展开为目标/模块/验收/依赖。

---

## 总览

| 期 | 主题 | 出口判据 |
|---|---|---|
| M1 | 单设备链路跑通 (API 兼容 + 注入) | 一台真机端到端: 导入路线→connect→settings→start→playing→stop 干净收尾 |
| M2 | 多设备状态机 (所有权 + 冲突) | ≥2 台真机并行, 双实例竞态坑 (#R7/#R8/#R9) 结构性消失 |
| M3 | 吞掉 WebUI 与 bash 脚本 | scripts/ 目录退役, WebUI 全功能等价, 日常使用零 bash |

预估量级 (briefing §6): 2-4k 行 Rust; 有 agent 协作数天到一周。前提: rust-best-practices
工作流 + 真机测试纪律 (每期验收都有真机步骤)。

---

## M1 — 单设备链路跑通

**目标**: 用 Rust 复刻 RS 单实例的注入链路, 端到端等价于今天的一台 RS 实例。
坐标插值数学照抄 motion.py 语义 (Motion 类, pitfalls #R14 裁决为唯一基准)。

**涉及模块** (代号, 结构以 D1 拍板为准):
- `inject/` — InjectChannel trait + TestProvider / Settings 两实现
  (adb 命令序列: protocol.md §2.2/§2.3; 模式探测 §2.1)
- `adb/` — 子进程封装: 参数列表调用、超时、健康检查、错误归类 (pitfalls #R4 统一两套标准)
- `motion/` — haversine/interpolate/offset/bearing (gpx.py) + Motion 引擎 + _LateralNoise (motion.py)
  + route_points 校验
- `gpx/` — 解析 (trkpt/rtept, 2MB/DOCTYPE 防护, web.py:18-29)
- `api/` — HTTP 服务 (兼容面以 D2 为准; /api/status 契约 protocol.md §1.1)
- `state/` — 单设备状态机 (idle→connecting→ready→playing→paused→completed→error,
  playback.py:112-227 语义 1:1; **completed 态保留**)

**验收标准** (真机, vivo testprovider 与 huawei settings 各过一遍):
1. 导入 reference/config/*.gpx 三条路线 → route 校验行为与 RS 一致 (含 400 语义)
2. connect 探测 mode 正确; diagnostics.mode/ injections 字段值与 RS 对齐
3. settings 模式: `settings get global jrpos` 每秒变化且 8 位小数格式精确一致
4. testprovider 模式: dumpsys location 可见 test provider 与坐标更新
5. app 侧蓝点绕圈、开始跑步按钮可用、跑步记录有效 (窗口内)
6. stop → `jrgps_feed=0` + `jrpos` 删除; testprovider 拆 provider + 还原 appops
7. pause/start/stop/error 各转移与 RS 行为逐条对照 (含 playing 时 route/settings 400)

**依赖的待决策项**: D1 (进程形态), D2 (协议面), D4 (通道), D5 (UI 复用), D11 (iOS 裁剪),
D14 (语义基准); D8 的 feed 衍生逻辑在 M1 就应按状态机衍生实现 (不留旧 bug)。

**明确不做**: 多设备、WebUI、脚本、cron、历史记录。

---

## M2 — 多设备状态机

**目标**: 单守护进程内管理 N 设备, 所有权/冲突/预置成为结构性保证。

**涉及模块**:
- `device/` — DeviceManager: 独占所有权 (一 serial 至多一个活动会话), 连接/断开全经它
- `preset/` — 设备预置流水线 (adbtools.preset 等价, 含 jrdevice opt-in 写策略 adbtools.py:113-128,
  playing 冲突检查 main.py:195-202)
- `registry/` — devices.json 读 + 校验 (store.py 语义; D9 拍板形态)
- `guard/` — face_watch 逻辑任务化 (uiautomator 轮询 → tap; face_watch.py:108-132)
- `watchdog/` — FeedGuard + error 自愈 (D8 拍板方案): 注入失败重试预算 → error → 自动重连
- `face/` — 人脸图 magick 裁剪推送 (runner.push_face 等价) 或换纯 Rust 图像裁剪 (决策点, 待定)

**验收标准** (≥2 台真机并行):
1. 双"实例"绑定同一设备在结构上不可能 (同一 serial 第二个会话直接拒绝)
2. playing 设备的 prepare 请求被冲突检查拒绝, 响应语义同 main.py:200-202
3. 一键开跑流水线 9 步 (通道解析→预检→预置→人脸→connect→settings→守卫→start→最终状态)
   与 runner.run_pipeline 等价, 含 confirm 语义 (playing/error 需确认, runner.py:147-161)
4. 一键停止等价 runner.stop_pipeline (error 态只 disconnect, runner.py:242-245)
5. 模拟 MagicOS 拆 provider → error → 自愈恢复注入 (D8 方案生效, 空窗可观测)
6. devices.json 备份/校验行为等价 (bak 时间戳/留 10 份, store.py:79-85)

**依赖的待决策项**: D3 (范围, 决定是否已含编排), D6 (并发模型), D8, D9, D13 (安全默认)。

---

## M3 — 吞掉 WebUI 与 bash 脚本

**目标**: 日常使用入口只剩「浏览器 + 守护进程」; scripts/ 退役。

**涉及模块**:
- `webui-api/` — WebUI 全端点等价 (protocol.md §5): overview 聚合/registry/face/step-cadence/
  prepare/rs-restart/events/device-log/devices/<alias>/<action>
- `frontend/` — 控制台静态页 (D5 拍板: 复用或重写) + RS 卡片能力并入
  (pg_scan 预置→连接→自愈三步, pg_sensor 步频推导公式 pg_sensor.js:39-47)
- `orchestrate/` — (若 D3=B) cron 定时跑: 窗口 06:00-23:00 排程、日额度 4km/账号跟踪、
  跑步历史 (D7=B sqlite)
- 迁移清单: joyrun_up/down → API; joyrun_switch → devices/<alias>/run; joyrun_wifi →
  adb 通道自愈内置; joyrun_new_device → 新设备接入向导 (含坑 #10 登录检查,
  compatibility.md:93 待办); stride_sync/gpsbridge/mock_gps → 内置调试端点;
  ON_RETURN* (mitm 抓包) 保留在研究工具区, 不产品化

**验收标准**:
1. WebUI 现有全部端点行为等价 (对照 reference/webui/README.md §API 清单)
2. 一周日常使用不打开 bash (覆盖: 开机自启→连接→开跑→人脸→停止→换设备→新设备接入)
3. scripts/ 目录内容归零或仅剩研究工具, README 标注各自替代入口
4. 跑步历史/额度在 UI 可查 (若 D3=D7 选 B)
5. 守护进程崩溃重启不丢状态: 设备会话/守卫台账恢复 (pitfalls #R13 的持久台账)

**依赖的待决策项**: D3 (范围上限), D5, D7, D12 (脚本归宿), D13。

---

## 风险与未决 (拍板后进 M1 计划)

- 前端复用的隐性耦合: pg_scan/pg_sensor 对 RS DOM id 的依赖 (pg_sensor.js:24-28 读 RS 表单),
  并入守护进程 API 后需改造为 API 驱动
- app 侧行为回归依赖真人账号与时间窗, 自动化测试只能覆盖 PC 侧协议面;
  真机验收步骤要写进每期 DoD, 不靠 CI 假绿
- magick 依赖: 人脸裁剪是否换 Rust 图像库 (image crate) 待 M2 时定, 行为基准 1080x1920
  center-crop JPEG q92 (face_set.sh:15-17)
- 若 D1 选 B (多实例拓扑), M2 的"结构性消失"承诺不成立, 需重排

## 里程碑与决策的绑定关系

```
拍板 D1/D2/D4/D5/D11 (最小集) ──▶ M1 开工
   M1 验收 ──▶ 拍板 D3/D6/D7/D8/D9 ──▶ M2 开工
   M2 验收 ──▶ 拍板 D12/D13 收尾项 ──▶ M3 开工
   M3 验收 ──▶ 修订本 ROADMAP 为"已完成事实"
```
