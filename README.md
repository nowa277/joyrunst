<div align="center">

<br />

<img src="app/src-tauri/icons/icon.png" width="76" alt="joyrunst icon" />

<br />
<br />

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="app/frontend/brand-dark.png" />
  <source media="(prefers-color-scheme: light)" srcset="app/frontend/brand-light.png" />
  <img src="app/frontend/brand-dark.png" height="44" alt="joyrunst" />
</picture>

<br />

**面向个人设备自动化测试的 Rust + Tauri 2 多机定位与轨迹控制台**

统一 Rust 状态机内核 · 双通道 GPS 注入与拟真运动模型 · Leptos 0.8 + Ember 触感桌面界面

<br />

[![Rust](https://img.shields.io/badge/Rust-Edition%202024-1c1c1e?style=flat-square&logo=rust&logoColor=ff6a1a)](https://www.rust-lang.org)
[![Tauri](https://img.shields.io/badge/Tauri-2.0-1c1c1e?style=flat-square&logo=tauri&logoColor=ff6a1a)](https://v2.tauri.app)
[![Leptos](https://img.shields.io/badge/Leptos-0.8%20CSR-1c1c1e?style=flat-square&color=e55306)](https://leptos.dev)
[![Tests](https://img.shields.io/badge/Workspace%20Tests-160%20Passing-2e7d32?style=flat-square)](#测试与验证)
[![Platform](https://img.shields.io/badge/Platform-Linux%20%C2%B7%20Android-1c1c1e?style=flat-square)](#快速开始)
[![License](https://img.shields.io/badge/License-MIT-1c1c1e?style=flat-square)](Cargo.toml)

<p>
  <a href="#核心能力">核心能力</a> &nbsp;&middot;&nbsp;
  <a href="#系统架构">系统架构</a> &nbsp;&middot;&nbsp;
  <a href="#快速开始">快速开始</a> &nbsp;&middot;&nbsp;
  <a href="#环境变量与数据目录">配置说明</a> &nbsp;&middot;&nbsp;
  <a href="#测试与验证">测试与验证</a>
</p>

</div>

<br />

> **合规声明**：本项目仅用于**个人自有设备与自有账号**的定位仿真与自动化测试研究。请遵守相关平台的服务条款与当地法律法规，勿用于任何真实赛事或非本人账号。

---

## 核心能力

### 1. 触感交互与高密度控制台
- **物理弹簧组件（Leptos 0.8 CSR 原生移植）**：里程计数字控制器（`RollingCounter`，支持 `m:ss` 配速 / 小数 / 整数、长按加速、竖拖甩手惯性）、速度尾迹滑条（`WakeSlider`）、面积守恒液滴开关（`LiquidToggle`）。
- **一级常驻地图工作台**：支持底边拖拽调高并持久化高度、无会话离线草稿编辑、GPX 导入/导出（8 位小数精度）、Nominatim 地点搜索定位。
- **人脸图上传与实时预览**：选图即生成同高缩略图胶囊、悬停浮卡预览与居中放大弹窗，一键替换并自动推送至设备端 `face_use.jpg`。
- **受控流水线日志**：设备 `Onboard` 与 `Run` 多步流水线结果收拢于限高滚动面板，可随时折叠隐藏，不挤占参数控制区。

### 2. 双通道注入与拟真运动内核
- **双注入通道自动探测**：
  - `testprovider`：通过 ADB `cmd location` 注入，设备 `com.joyrunworld.app` 的 `android:mock_location` 保持 `default`，停止时自动清理并还原 `com.android.shell` 权限。
  - `settings`：面向裁剪了 `cmd location` 的 ROM（如华为 EMUI），通过进程内 `GpsFeed` 消费 `jrpos` 注入，并在会话关闭时自动撤销 `mock_location` appop。
- **拟真轨迹与断点续跑**：20ms 滴答状态机、横向平滑摆动、精度游走与每跑独立随机种子、坐标地形动态海拔、秒级进度快照支持重启续跑。
- **多设备 Fleet 编排**：物理序列号自动聚合（合并 USB / mDNS / WiFi 入口）、设备级独占锁防止并发冲突、看门狗自动恢复与守护进程管理。

### 3. 免 Root 模块（`JRPatch v10.2`）
- 单应用内嵌 LSPatch 架构，不依赖解锁 Bootloader 或系统 Root，保持系统原厂态。
- 覆盖 `AppOpsManager` 全族方法（`checkOp` / `checkOpNoThrow` / `unsafeCheckOp` / `unsafeCheckOpNoThrow` / `noteOp` 3 参及 API 30+ 5 参）、`Location.CREATOR.createFromParcel` 反序列化底层 `mFieldsMask` 清位、`extras` 清洗、GPS-only 锁定与动态地形海拔兜底，并提供首次清位一次性自检日志（`mock_selftest`）。

---

## 系统架构

```mermaid
flowchart TB
    subgraph Desktop["Tauri 2 Desktop Shell (app/src-tauri)"]
        UI["Leptos 0.8 CSR Frontend<br/>(app/frontend · Widgets · Leaflet 1.9.4)"]
        SRV["Embedded jr-server<br/>127.0.0.1:8820 (/api/*)"]
        UI -- "HTTP / JSON" --> SRV
    end

    subgraph Core["Rust Core Workspace (crates/*)"]
        ENG["jr-engine<br/>Fleet · State Machine · Watchdog · Dual Channel"]
        COR["jr-core<br/>Zero-IO Motion · GPX · CPython PRNG"]
        REG["jr-registry<br/>Device Table & Persistence"]
        PRE["jr-preset<br/>Device Provisioning & Face Push"]
        GRD["jr-guard<br/>Background Polling Guard"]
        ADB["jr-adb<br/>Typed Subprocess & mDNS Wrapper"]
    end

    SRV --> ENG & REG & PRE & GRD
    ENG --> COR & ADB
    PRE --> ADB
    GRD --> ADB
    ADB -- "USB / Wireless ADB" --> DEV["Android Device<br/>(testprovider / JRPatch v10.2)"]
```

| Crate / 模块 | 职责说明 |
| :--- | :--- |
| `crates/jr-core` | 零 IO 纯逻辑内核：路线几何、拟真运动插值、GPX 解析、CPython 同源 PRNG 与 golden 基线测试 |
| `crates/jr-adb` | `adb` 子进程强类型封装：参数列表直传防注入、超时与错误分类、mDNS 无线调试发现 |
| `crates/jr-engine` | `InjectChannel` 双通道实现、20ms 状态机 Actor、多机 `Fleet` 调度与看门狗恢复 |
| `crates/jr-server` | Axum HTTP 服务（`127.0.0.1:8820`）：`/api/fleet/*`、流水线编排、Nominatim 搜索代理 |
| `crates/jr-registry` | 设备登记表 JSON 持久化与滚动备份 |
| `crates/jr-preset` | 设备预置流水线与 ImageMagick 人脸裁切推送 |
| `crates/jr-guard` | 设备端日志轮询与人脸校验自动守护 |
| `app/frontend` | Leptos 0.8 CSR 前端（`joyrunst-frontend`）、Bencho 触感组件与 Leaflet 地图桥 |
| `app/src-tauri` | Tauri 2 桌面宿主，产出单一二进制 `joyrunst`，托管内嵌 `jr-server` 生命周期 |
| `lsp/module` | `JRPatch v10.2` 免 Root LSPatch 模块源码与双签名构建脚本 |

---

## 快速开始

### 方式一：直接安装桌面发行包（Linux x86_64）

```bash
# AppImage（免 sudo，推荐）
chmod +x dist/joyrunst-1.0.0-x86_64.AppImage
./dist/joyrunst-1.0.0-x86_64.AppImage

# 或 Debian / Ubuntu .deb 包
sudo dpkg -i dist/joyrunst_1.0.0_amd64.deb
```

### Windows x64 安装与构建

使用 `joyrunst_*_x64-setup.exe`（NSIS）或 `.msi` 安装包。完整安装包包含 Android Platform-Tools（ADB 及其许可证通知），并包含 WebView2 Runtime 的离线安装程序；如果系统尚未安装 WebView2，安装程序会尝试安装它。设备须启用并授权 USB 调试。人脸图片处理仍需另行安装 ImageMagick，或通过 `RUNST_MAGICK` 指定 `magick.exe`。

Windows 源码打包需要 Rust、MSVC C++ Build Tools、Windows SDK、`wasm32-unknown-unknown`、Trunk 和 Tauri CLI。确保工具已在 `PATH` 后执行：

```cmd
scripts\build-windows.cmd
```

该脚本下载固定版本的 Google Platform-Tools、校验 SHA-256 并打包 NSIS/MSI；WebView2 离线安装程序会在打包时下载，因此首次构建需要网络。可通过 `JOYRUNST_PLATFORM_TOOLS_ZIP` 指定已下载的对应版本 ZIP（仍会验证哈希）。构建产物位于 `target\release\bundle`。单独的 `joyrunst.exe` 或便携包不会自动安装 WebView2，目标电脑需预先安装该运行时。

### 方式二：从源码构建

```bash
# 1. 安装系统依赖（Debian / Ubuntu）
sudo apt install libwebkit2gtk-4.1-dev libayatana-appindicator3-dev \
                 librsvg2-dev libxdo-dev libssl-dev
cargo install trunk
rustup target add wasm32-unknown-unknown

# 2. 构建前端静态资源（嵌入 Tauri 二进制）
cd app/frontend && trunk build --release && cd ../..

# 3. 构建并启动桌面端（内置 jr-server 监听 127.0.0.1:8820）
cargo build --release -p app
./target/release/joyrunst
```

前端热重载开发模式：

```bash
cd app/frontend && trunk serve --address 127.0.0.1 --port 1420
```

### 构建 LSPatch 模块（可选）

```bash
# 默认签名 (sign-20261116.jks)
./lsp/build_module.sh v10.2

# 指定兼容旧签名覆盖安装（不丢应用数据）
KS="$PWD/lsp/sign-legacy-default.jks" ./lsp/build_module.sh v10.2-device
adb install -r lsp/out-v10.2-device/base-487-lspatched.apk
```

---

## 环境变量与数据目录

所有配置均优先读取 `JOYRUNST_*`，并自动向下兼容旧版 `RUNST_*` 与历史 `~/.runst/` 目录，老用户升级无缝衔接：

| 环境变量 | 兼容别名 | 默认值 | 说明 |
| :--- | :--- | :--- | :--- |
| `JOYRUNST_HOME` | `RUNST_HOME` | `~/.joyrunst`（若存在 `~/.runst` 则自动回退） | 运行时状态根目录（`fleet.json`、`session-*.json`） |
| `JOYRUNST_STATE` | `RUNST_STATE` | `<HOME>/session.json` | 兼容单会话状态文件路径 |
| `JOYRUNST_REGISTRY` | `RUNST_REGISTRY` | `<HOME>/devices.json` | 设备登记表路径 |
| `JOYRUNST_FACE_DIR` | `RUNST_FACE_DIR` | `<HOME>/face` | 上传人脸源图缓存目录 |
| `JOYRUNST_ADB` | `RUNST_ADB` | 自动探测 `PATH` / `~/.local/bin/adb` | 指定 `adb` 可执行文件路径 |
| `JOYRUNST_APK` | `RUNST_APK` | — | `Onboard` 自动安装使用的补丁 APK 路径 |

---

## 测试与验证

```bash
# Rust 后端全量测试（160 项：含 golden 轨迹对齐、状态机、argv 锁、HTTP 集成）
cargo test --workspace --exclude app

# 前端 WASM 类型与构建校验
cd app/frontend && cargo check --target wasm32-unknown-unknown && trunk build

# 静态检查
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check

# Playwright GUI 回归套件（17 个端到端场景）
cd tests/gui && RUNST_ONLY=14,16,17 node run-all.js
```

---

## 文档索引

- [docs/ROADMAP.md](docs/ROADMAP.md) — 里程碑规划与交付记录
- [docs/design/DESIGN.md](docs/design/DESIGN.md) — Ember 设计系统规范（Token / 排版 / 组件）
- [docs/M1-ACCEPTANCE.md](docs/M1-ACCEPTANCE.md) · [M2](docs/M2-ACCEPTANCE.md) · [M3](docs/M3-ACCEPTANCE.md) · [M4](docs/M4-ACCEPTANCE.md) — 各阶段实机验收记录
- [docs/background/](docs/background/) — 协议契约与平台适配备忘
