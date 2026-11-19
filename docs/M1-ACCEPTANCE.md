# M1 真机验收指引 (DoD 执行手册)

> 对应 ROADMAP v2 M1 验收标准 1-8。执行前提见 §0。
> 协议行为对照基准: `docs/background/protocol.md` §1-§2; 结果逐条打勾记录到文末表格。
>
> **2026-11-19 调整: 单设备路径 (huawei only)** — 用户决定仅用当前 USB 连接的 huawei
> 做本阶段真机调试。§2 (vivo/testprovider) 顺延为后补项; testprovider 的 adb 命令序列
> 已由 `crates/jr-engine/tests/argv_lock.rs` 逐字节锁定 (假 adb 记录 argv 对照
> android.py), 无真机也能保证序列等价。

## 0. 前提与安全边界

1. **系统依赖已装** (Rust 构建 Tauri 壳需要):
   ```bash
   sudo apt install -y libwebkit2gtk-4.1-dev libayatana-appindicator3-dev \
     librsvg2-dev libxdo-dev libssl-dev build-essential pkg-config
   ```
2. **⚠ 每台被测设备必须先停掉对应的 paceghost RS 实例** — `jrgps_feed`/`jrpos` 是设备级
   全局键, 双写者互踩 (pitfalls #R8):
   ```bash
   systemctl --user stop route-studio@vivo   # 或 huawei / honor, 按被测设备
   ```
3. adb 可用 (`~/.local/bin/adb` 或 `RUNST_ADB`); 测试人账号已登录、在跑步窗口 06:00-23:00 内。
4. runst 启动: 开发态 `cargo run -p app` (Tauri 窗口 + 127.0.0.1:8820), 或直接
   `cargo run -p app` 后浏览器/`curl` 亦可 (GUI 与脚本同 API)。

## 1. 无真机的协议验收 (先行, 可 CI)

```bash
cargo test --workspace          # 单元 + golden + server mock 全链路
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --check
```
通过后, 用 mock 走一遍 API 序列 (无设备): 见 `crates/jr-server/tests/` 的集成测试 —
等价于本节 §2 步骤 1-6 的 HTTP 层断言。

## 2. vivo (testprovider 通道) — 后补 (设备暂不在位)

> 序列等价由 argv_lock 测试锁定; 真机步骤保留在表内, 拿到 vivo 时照跑即可。

| # | 步骤 | 期望 | 命令/观察点 |
|---|---|---|---|
| 1 | 导入路线 | 200, route.name/points 正确 | GUI 导入 GPX 或 `curl -XPOST :8820/api/import -d '{"gpx":"<gpx文本>","name":"校园循环01"}'` |
| 2 | connect | state=ready, diagnostics.mode="testprovider", injections 有 gps | `curl :8820/api/status` |
| 3 | settings 整包 | 200, settings 7 字段生效 | 13.33/1.0/3/1.5/10/true/14 |
| 4 | start | state=playing, current 每秒变化 | 连续两次 `curl :8820/api/status` 比较 current |
| 5 | 设备侧 | app 蓝点绕操场圈; `dumpsys location` 见 test provider 在更新 | `adb shell dumpsys location` |
| 6 | app 侧 | 开始跑步 → 有效记录 | 手机操作 (窗口内) |
| 7 | pause | state=paused, 坐标停更 | status |
| 8 | stop | state=ready; appops 还原为 connect 前记录值 | `adb shell appops get com.android.shell android:mock_location` |
| 9 | 锁定语义 | playing 时 route/settings/connect → 400 且错误文本与 RS 一致 | `curl -XPOST :8820/api/route ...` |
| 10 | disconnect | state=idle, connected=false | status |

## 3. huawei (settings 通道) — 本阶段主验收路径

| # | 步骤 | 期望 |
|---|---|---|
| 1 | connect | mode="settings"; `adb shell settings get global jrgps_feed` == 1 |
| 2 | start | `settings get global jrpos` 每秒变化, **lat/lng 恰 8 位小数**, accuracy 第 3 段 |
| 3 | app 侧 | 蓝点动, 开始跑步, 记录有效 |
| 4 | stop→start (**pitfalls #R7 修复验证**) | stop 后 `jrgps_feed=0` 且 `jrpos` 被删; **再 start 后 feed 恢复 1 且 jrpos 恢复变化** (RS 旧版此处注入死亡) |
| 5 | stop | `jrgps_feed=0`, `jrpos` 空 |
| 6 | disconnect | 同上 + connected=false |

## 4. GUI 骨架 (验收 #8)

- Tauri 窗口打开; 状态徽章实时刷新 (1s 轮询)
- 设备列表出现 adb 在线设备, 点连接走 预置之外的裸 connect (预置是 M2)
- 导入 GPX 后路线名/点数/总里程更新
- 7 参数表单可改并整包下发; playing 时后端 400, 前端显示错误
- 不要求美观 (M4)

## 5. 记录表 (执行时填写)

| 项 | vivo 结果 | huawei 结果 | 备注 |
|---|---|---|---|
| §2.1-§2.10 / §3.1-§3.6 | **✅ 2026-11-19 通关** (connect mode=testprovider 实证 + GUI 全程可控, 用户确认"测试通关"; 脚本 step1 后的误报为脚本自身 null 检查 bug, 已修 faf22ad 后续) | **✅ 2026-11-19 全过** (状态机/锁定语义/stop→start 注入复活) | vivo connect 响应实证: mode=testprovider, 注入点=路线首点, session 路线跨重启恢复 (97 点 3280.7m) |
| GUI §4 | ✅ "gui 上完全可控" | ✅ | 人脸推送属 M2 (设备侧旧图继续生效); UI 美化 M4 |
| cargo test/clippy/fmt | ✅ | ✅ | 88 测试 0 失败 |
