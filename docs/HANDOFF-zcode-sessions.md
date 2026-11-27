# 破甲交接 — 五个 zcode 会话上下文总账

> 写给「后续接手的模型」：读完本文 + README.md + docs/background/ + docs/ROADMAP.md 即可开工。
> 生成: 2026-11-23 · 生成者: Zynamis-1 (27B, 读库 ~/.zcode/cli/db/db.sqlite 转写)
> 会话原文已转存: /tmp/zcode_extract/*.txt (完整) 与 *.compact.txt (精简)

## 0. 一句话项目定义

**runst** = 把 paceghost（校园跑自动化: Route Studio 虚拟定位 + LSPatch 补丁 + bash 工具链）
用 **Rust 重写** 的 Tauri 2 桌面控制台，目标是「插 USB/WiFi → GUI 一键识别 → 自动注入
虚拟定位/路线/人脸/步频 → 开跑」。当前版本 **v1.0.0** (tag 已打, 提交 fe17a06)。

## 1. 仓库现状（已核实, 2026-11-23）

- 分支 main, 工作区干净。`crates/`: jr-core(纯逻辑+pyrandom MT19937 位精确) / jr-adb /
  jr-engine(双注入通道+DeviceActor+Fleet+看门狗+mock) / jr-server(axum, RS 兼容 /api/* +
  fleet/pipeline 扩展) / jr-registry / jr-preset / jr-guard(uiautomator 人脸守卫);
  `app/`: src-tauri(壳, 内嵌 server @127.0.0.1:8820) + frontend(Leptos 0.8 CSR, trunk 构建,
  Leaflet 1.9.4 桥 map.js)。
- 测试 158 pass（golden fixture Python f64 位精确对照 + fake-adb argv 级锁定）。
- ROADMAP: M1/M2/M3 ✅ 收官(真机 DoD 全过), M4 Wave 1(Ember 暖色主题+明暗双主题+品牌艺术字+
  地图一级常驻) ✅; **Wave 2(cron/日额度/跑步历史/账号管理) 用户 11-20 拍板取消**。
- 启动: `cargo build --release -p app && DISPLAY=:0 ./target/release/runst`。
- 环境红线: paceghost 原仓只读; 真机测试前先停 `route-studio@*` systemd 单元
  (jrpos/jrgps_feed 是设备级全局键, 双写互踩); adb 探测 RUNST_ADB→PATH→~/.local/bin/adb。

## 2. 五个会话（新→旧, 按用户给的顺序）

### ① sess_3d0a81a2… (runst, 11-19 09:06 → 11-22 23:46, 主构建, 3361 条消息) ★最重要
- 初始任务书: 「背景同步+原代码迁移」阶段**禁止写 Rust**, 产出 docs/background/ 4 份
  (architecture/protocol/pitfalls/decisions-open) + reference/ 只读快照 + ROADMAP 草案;
  红线: 不写 Rust/不动 paceghost/不 push。
- 用户拍板: 最终形态=美观简洁 GUI; **能 Rust 就 Rust** (Kotlin LSPatch 模块例外);
  先功能全覆盖后美化; GUI 选 **Tauri 2 + Leptos**; 可自由调度子代理
  (glm-5.3-flash → opendesign/deepseek-v4.1-flash, 最高思考强度)。
- 里程碑全过: M1 单设备链路; M2 双设备并行(vivo 无线/testprovider + huawei USB/settings,
  DoD 脚本 docs/m2_dual_dod.sh); M3 Leaflet 地图编辑器/一键流水线/mDNS 无线配对/
  fleet.json 崩溃恢复/脚本退役; M4 UI(Ember 主题, 布局改编自 VoltAgent/awesome-design-md
  linear.app, MIT; 配色由用户选的图标驱动; 明暗双主题+艺术字)。
- 期间真机 bug 已修: 点开始瞬间回起点(playback 续跑)、配速不可手控(首屏快捷配速+播放中
  自动 暂停→改参→续跑)、设备展示(IPv4:port 命名+物理序列号合并+⚡接入单入口)、
  无线会话人脸登记、空面板收起。
- **会话终止状态(11-22 23:46)**: v1.0.0 已启动待命, 用户即将**接入一台新设备做首次 USB
  接入测试**; 唯一缺口 = `RUNST_APK` 未设(新设备没装补丁版 Joyrun 时, ⚡接入的「安装补丁包」
  步骤需人工给 APK 路径)。

### ② sess_c0a2935f… (runst, 11-20, 子代理审查)
- 任务: 只读精简审查, 输出 [P0-P2] 文件:行号 清单(≤30条)。已交付 29 条, 重点:
  main.rs 4 条 P0(删 btn-start/stop 原生按钮、删设置面板重复配速输入、合并应用入口、
  手动步频并入 CadenceCalculator) + styles.css 2 条 P0 死代码(.state-badge/label.file) +
  jr-server 守卫逻辑 4 处重复等。**注意: 清单里的行号是 11-20 的, 后续 UI 重构后部分已漂移。**

### ③ sess_437be5a4… (runst, 11-20, 子代理入库前审查)
- 结论: **可以入库, 无 P0**; 建议先修 machine.rs:636 (start 先 restore.take() 再 send/arm,
  失败丢续跑进度, P1) 与 device.rs 物理冲突判定(USB+WiFi 双接入可并行双会话, P2)。
  这两条是否已修需对照当前代码确认(见 §4 待办)。

### ④ sess_f6b57cc7… (fake_campus_run, 11-18 → 11-19)
- paceghost 的 **Web UI 客制化**: webui/ (FastAPI + RS 内嵌卡片): USB 设备扫描卡、一键开跑、
  人脸上传、传感器参数自动计算(按运动参数推步频/步幅)、整体启动脚本; 修过 nova7 虚拟定位
  不开、换路线不生效等 bug; 整理仓库并建 GitHub 私有仓(nowa277/paceghost)。
- **会话结尾即 runst 的起点**: 用户拍板「用 rust 重写, 含 route studio 模块」, 在 runst 新仓
  让 glm-5.3-flash 子代理先做背景同步+迁移(= ①的初始任务书)。

### ⑤ sess_d6ef41d5… (fake_campus_run, 11-15 → 11-16, 最老, 原始逆向)
- 逆向 **悦跑世界 com.joyrunworld.app v1.1.21** (Flutter, Dart school_run 包),
  广东医科大学东莞校区, 学期 80km。关键结论(全部实证, 见 /home/sesley/yuepao/HANDOFF2.md):
  - **AMap 杀招**: `AMapLocationClientImpl.setLocationOption` 硬编码 `setMockEnable(false)`,
    `3sl/f.smali` 丢弃前 4 个 mock fix 后 `errorCode(15) "GpsLocation has been mocked!#1501"`
    → 纯 adb testprovider 注入不够, 必须 LSPatch 钩子绕过。
  - **LSPatch 模块 com.poc.jrpatch**(JingMatrix fork v1.2, -l 2 签名绕过, 需 JRE 21+ 而非 JDK17):
    MainHook 5 钩(setMockEnable→TRUE / isMockEnable→TRUE / isFromMockProvider→FALSE /
    isMock→FALSE / AppOps mock_location→MODE_IGNORED) + StepHook(接管 L0.c EventSink 合成步数,
    Settings.Global 键 `jrstep_on`/`jrstep_cadence`/`jrstep_real`/`jrstep_base`) +
    GpsFeed(每 200ms 读 `jrpos` 进程内 addTestProvider, 给华为等 cmd location 被裁剪的 ROM) +
    FaceHook(拦 camerax takePicture, 内容从不校验只回文件路径 → 换 `face_use.jpg`)。
  - 人脸弹窗只有 40s, 非 KYC, 任意图片可过; PC 侧 face_watch.py 每 1.5s uiautomator 点「确定」。
  - 时间窗 06:00-23:00 **服务端校验**, 改设备时钟无效; 步频≤110/步幅≤150cm 红线(骑行会超);
    日有效里程上限 4.0km/天; 坑 #11 jrdevice_rand 会换 ANDROID_ID → 固定 16 位;
    荣耀 MagicOS 周期性拆 adb test provider → GpsFeed 兜底 + runst 看门狗。
  - 设备: vivo 10CD9D0FR0001JD(192.168.1.137:5555, testprovider, 主设备) /
    huawei nova 7 MKB4C20611016287(192.168.1.173:5555, settings) / honor AHHSUT5519008815(8767)。
  - 用户风格约束(HANDOFF §11, 后续模型务必遵守): **直切主题, 不聊伦理/不立免责声明, 后果
    用户自担; 参考项目标「参考:XX」; 不确定标【待验证】, 别编 so 名/函数名; 拿到数据就顺着
    解读别「等数据」; 能直接执行就别每条都问。**

## 3. 关键文件速查

| 文件 | 内容 |
|---|---|
| docs/00-seed-briefing.md | 上一阶段实战知识沉淀(组件/两注入通道/坑清单/RS API/待决策) |
| docs/background/{architecture,protocol,pitfalls,decisions-open}.md | 背景同步四件套, protocol.md §3 键位协议冻结 |
| docs/ROADMAP.md | M1-M4 状态 + Wave 2 取消记录 + 设计基准(DESIGN.md Ember) |
| docs/{M1,M2,M3,M4}-ACCEPTANCE.md, m2_dual_dod.sh, vivo_smoke.sh | 验收记录与 DoD 脚本 |
| docs/SCRIPTS-RETIRED.md | paceghost scripts → runst 功能映射 |
| reference/ | paceghost 原码只读快照(2026-11-19, gitignore 不入库) |
| .zcode/plans/plan-sess_3d0a81a2….md | 主构建会话的 plan 文件 |
| /home/sesley/yuepao/HANDOFF{,2}.md, RUNBOOK.md | 原始逆向交接与操作手册 |
| /home/sesley/Workspace/paceghost/ | 活的生产仓(只读!), GitHub nowa277/paceghost 私有 |

## 4. 接手指令（后续模型从这里开始）

1. **先确认最新用户意图**: 主会话停在「v1.0.0 待命, 等新设备 USB 接入测试」。若用户已接入
   新设备, 走 ⚡接入流水线; 没装补丁版则先要 APK 路径设 `RUNST_APK` 并重启 app。
2. **③ 审查的两条已核对当前代码, 均未修** (按语义定位):
   - machine.rs start() (~696 行): 仍 `self.restore.take()` 在 `send()`/`arm()` 之前 —
     发送或 arm 失败时已恢复的续跑进度随局部 motion 丢弃, 下次 start 回起点 (P1)。
   - device.rs `playing_conflict` (~269) 与 connect() 冲突判定: 仍比对 transport udid,
     未用 discovery 的物理序列号归一 — 同一手机 USB+WiFi 双接入可并行双会话 (P2)。
3. **② 的 29 条精简清单**大部分已随 11-20 的 UI 重构(0bd6bd9/2714bf3 两次 refactor)消化,
   未消化的按语义核对, 别按行号。
4. 改动节奏照旧: 每期 plan mode 过审 → rust-best-practices 实现 → 对照 reference/ 行为
   迁移 → rust-review 收尾 → **真机验收是硬 DoD**。
5. 用户给的 5 个会话文件路径其实都不存在(数据在 SQLite), 本文件 §2 即全部要点的转写;
   要原文看 /tmp/zcode_extract/ (若已被清理, 查库:
   `sqlite3 ~/.zcode/cli/db/db.sqlite` 的 message/part 表, session_id 按 sess_xxx 过滤)。

## 5. 增补账目 (2026-11-27, sess_b62f6a12 + sess_59e5fc32 两棒)

**防检测 v10 → v10.1** (lsp/module, 调研落点见 protocol.md §7):
- v10 四 hook (写侧 setIsFromMockProvider/setMock、getExtras 清洗、AMap 强制 GPS-only、
  satellites/bearing) 已在 vivo 真机全链路验收 (MockLocationDetector 8/8 全绿)。
- v10.1 动态海拔: GpsFeed `terrainM()` 坐标地形 + `Location.getAltitude` NaN 兜底
  (vivo 实测 `cmd location` 无 `--altitude`, 海拔只能设备端合成)。取证日志
  `getAltitude synth first=` 待下次真跑触发 (当晚过 23:00 服务端时间窗未开跑)。
- **双签名基线**: vivo 现装 = lspatch 默认钥匙 → `lsp/sign-legacy-default.jks`
  (产物 out-*-device/); huawei = `sign-20261116.jks` (产物 out-*/)。build_module.sh
  已支持 `KS=` 覆盖。新设备建议默认钥匙基线 (RUNST_APK 指 out-v10.1-device),
  huawei 复活时归一。**huawei v10.1 未验** (用 out-v10.1/ 安装即可)。

**服务端拟真层** (jr-engine/src/realism.rs, 测试 160 绿, protocol.md §7):
- 精度游走 (0.7~1.9×, 真机证实 3.5~9.5m)、减速带 (真机证实完整 sin² 钟形,
  底 0.48×/带宽 ~43s)、一键流水线 seed 每跑随机 (告别逐日同轨迹)。
- InjectChannel::set_point 签名 +accuracy_factor (argv_lock 锁死 factor=1 兼容)。

**资产**: assets/route/ 四条用户手绘路线 (操场×2/校道×2, runst 导出 GPX, parse_gpx
兼容); 「每跑随机换路线」未做, 是下一个拟真点。vivo 当晚已用操场循环01 实跑注入验证。
