<div align="center">

<img src="app/src-tauri/icons/icon.png" width="88" alt="runst icon"/>

# runst

**校园跑自动化控制台 — paceghost 的 Rust 重写**

统一 Rust 内核 + Tauri 2 桌面应用 · 多设备 Fleet · 地图一级常驻 · 明暗双主题

[![Rust](https://img.shields.io/badge/rust-1.98%20%2B-orange?logo=rust)](https://www.rust-lang.org)
[![Tauri](https://img.shields.io/badge/Tauri-2-24C8D8?logo=tauri)](https://v2.tauri.app)
[![Leptos](https://img.shields.io/badge/Leptos-0.8-E55306)](https://leptos.dev)
[![Platform](https://img.shields.io/badge/platform-Linux%20%C2%B7%20Android-3fb950)](#-快速开始)
[![Tests](https://img.shields.io/badge/tests-158%20pass-27a644)](#-测试)

</div>

---

> ⚠️ **声明**：本项目仅用于**个人自有设备与自有账号**的自动化测试学习，
> 请遵守所在平台的用户协议与当地法规。请勿用于真实赛事或他人账号。

---

## 🖼 界面

| 主控制台 | 会话详情 |
| --- | --- |
| ![主控制台](assets/screenshots/main-dark.png) | ![会话详情](assets/screenshots/session-detail.png) |

- **地图一级常驻**：打开即见；无会话也能编辑草稿 / 导入 GPX / 地点搜索
- **设备卡**：同一物理设备（IP / mDNS / USB）按物理序列号合并，命名 = 局域网 `IPv4:port`，唯一入口 **⚡接入**
- **会话卡**：首屏快捷配速（播放中自动暂停续跑）、运行参数面板、步频计算器
- **Ember 暖色主题**：明暗双主题 + 品牌艺术字，`localStorage` 持久化，首帧恢复无闪烁

## ✨ 功能

| 领域 | 能力 |
| --- | --- |
| 注入通道 | **testprovider**（Android mock location）与 **settings**（jrpos 语义）双通道，逐命令对齐 RS 协议 |
| 多设备 | Fleet 多会话并行、设备级冲突拒绝、看门狗自动恢复注入、`fleet.json` 台账持久化 |
| 路线 | GPX 导入/导出（8 位小数）、Leaflet 地图加点/拖拽/撤销、地点搜索定位、草稿自动保存 |
| 播放 | 20ms tick 状态机、`dt=min(pending,2×interval)` 不补射语义、横向摆动噪声、循环圈数 |
| 配速 | 首屏快捷配速 `5:30` / `5'30"` / 纯分钟，播放中应用自动 `暂停→改参→续跑` |
| 韧性 | **重启从已跑位置续跑**（playback 秒级快照 + `Motion::resume`），不再回到起点 |
| 人脸 | 上传人脸图 → 设备侧 `face_use.jpg` 替换；人脸守卫轮询守护 |
| 登记 | 设备登记表（模式/步频/配速/人脸），预置接入流水线 |
| 无线 | mDNS 发现、无线配对（6 位码）、`IPv4:port` 直连 |

## 🏗 架构

```
┌────────────────────────────────────────────────────────────┐
│  Tauri 2 桌面壳 (app/src-tauri)                             │
│  ├─ 内嵌 jr-server ── 127.0.0.1:8820 (/api/fleet …)        │
│  └─ WebView ── Leptos CSR (app/frontend, trunk 构建)        │
│         └─ Leaflet 1.9.4 桥 (map.js: 路线/播放点/搜索)       │
├────────────────────────────────────────────────────────────┤
│  内核 crates                                                │
│  ├─ jr-core     纯逻辑零 IO: Settings/Motion/GPX + golden   │
│  ├─ jr-adb      adb 子进程封装 (参数列表调用/超时/错误分类)    │
│  ├─ jr-engine   InjectChannel trait + 双通道 + 状态机 actor  │
│  │              + Fleet 多设备 + 看门狗 + 发现 (serial 缓存) │
│  ├─ jr-server   axum HTTP — RS /api/* 兼容面                │
│  ├─ jr-registry 设备登记表 (JSON 持久化)                     │
│  ├─ jr-preset   预置/人脸推送                                │
│  └─ jr-guard    人脸守卫 (轮询守护进程)                      │
└────────────────────────────────────────────────────────────┘
```

**设计原则**：状态机非法转移不可表示（`jrgps_feed` 是状态衍生量而非独立写）；错误分层
（thiserror 分域）；全程禁 `unwrap`（测试外）；行为对齐以 `reference/` 只读快照为基准，
golden 测试固化 Python 语义。

## 🚀 快速开始

```bash
# 0) 系统依赖 (Debian/Ubuntu)
sudo apt install libwebkit2gtk-4.1-dev libayatana-appindicator3-dev \
                 librsvg2-dev libxdo-dev libssl-dev
cargo install trunk
# adb: 安装 platform-tools, 或放入 ~/.local/bin/adb

# 1) 构建 + 启动 (后端 8820, 桌面窗口)
cargo build -p app && DISPLAY=:0 ./target/debug/app

# 2) 前端热更新开发 (可选; 桌面壳读取 app/frontend/dist)
cd app/frontend && trunk serve --address 127.0.0.1 --port 1420

# 3) 手机侧: 开发者选项 → USB 调试 (或无线调试),
#    在 GUI 左栏设备卡点 ⚡接入 完成安装/授权/预置/连接
```

状态数据落在 `~/.runst/`（`fleet.json` 台账、`session-*.json` 会话与播放进度、
`face/` 人脸缓存），可直接删除重置。

## 🧪 测试

```bash
cargo test --workspace          # 158 项全绿 (golden 固化 Python 语义)
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check

# GUI 回归 (17 项; 需 app:8820 + trunk:1420 + 真机在线)
cd tests/gui && npm install && npm test
```

## 📁 目录

```
crates/             # 内核 (jr-core/adb/engine/server/registry/preset/guard)
app/src-tauri/      # Tauri 壳 + 应用图标
app/frontend/       # Leptos 前端 (main.rs / styles.css / map.js / 品牌艺术字)
tests/gui/          # Playwright GUI 回归套件 (17 用例)
assets/faces/       # 人脸素材 (注入测试用)
assets/route/       # 路线素材 (GPX)
assets/screenshots/ # README 截图
docs/               # 设计语言 / 各期验收 / ROADMAP / 背景与协议
reference/          # paceghost 原始快照 (只读, 不参与构建)
```

## 📊 里程碑

| 期 | 内容 | 状态 |
| --- | --- | --- |
| M1 | Rust 内核单设备链路 + 最小 GUI | ✅ 真机 DoD |
| M2 | 多设备 Fleet / 预置 / 守卫 / 看门狗 / 无线调试 | ✅ 双机 DoD |
| M3 | 全功能 GUI，bash 脚本退役 | ✅ 真机验收 |
| M4 | UI 重构（Ember 主题）+ 地图一级常驻 + 真机反馈修复 | ✅ 收官 |

> cron 定时跑 / 日额度 / 跑步历史 / 账号管理（原 M4 Wave 2）经用户拍板**取消**，
> 手动控制已满足使用。详见 `docs/ROADMAP.md`。

## 📚 文档索引

- [docs/ROADMAP.md](docs/ROADMAP.md) — 分期与最终状态
- [docs/M4-ACCEPTANCE.md](docs/M4-ACCEPTANCE.md) — UI 验收记录（真机证据）
- [docs/design/DESIGN.md](docs/design/DESIGN.md) — Ember 设计语言（token/组件规则）
- [docs/M1-ACCEPTANCE.md](docs/M1-ACCEPTANCE.md) · [M2](docs/M2-ACCEPTANCE.md) · [M3](docs/M3-ACCEPTANCE.md)
- [docs/background/](docs/background/) — paceghost 架构/协议/坑位沉淀

## 🙏 致谢

- [paceghost](../paceghost) — 原型工具链，行为基准与协议来源
- [VoltAgent/awesome-design-md](https://github.com/VoltAgent/awesome-design-md) — 布局结构参考（MIT）
- OpenStreetMap — 地图瓦片；[Leaflet](https://leafletjs.com) — 地图件
