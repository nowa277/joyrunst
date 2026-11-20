# runst — paceghost 的 Rust 重写仓库

把 [paceghost](../paceghost) 校园跑自动化工具链 (Route Studio + WebUI + 脚本) 用 Rust 重写。

## 当前阶段: M4 Wave 1 验收通过 (UI + 地图, 2026-11-20)

大方向已拍板, 权威记录见 `docs/background/decisions-open.md` 附录 B:

- 🦀 **统一 Rust** — 内核/GUI 全 Rust; 实在瓶颈保留原语言 (Kotlin LSPatch 模块 / Leaflet 地图件)
- 🖥️ **GUI = Tauri 2 桌面应用** (Rust 内核 + 系统 WebView, 前端 Leptos + Leaflet)
- 🎨 **Linear 主题** — `docs/design/DESIGN.md`; 地图为一级常驻面板

已完成:

- ✅ 背景同步 / `reference/` 快照
- ✅ **M1** Rust 内核单设备链路 + 最小 GUI (真机 DoD 通过)
- ✅ **M2** 多设备 Fleet/预置/守卫/看门狗 + 接入状态机 + WiFi 无线调试 (双机 DoD 通过)
- ✅ **M3** 全功能 GUI + 脚本退役 (华为 API 20 项 + GUI 13 项全过)
- ✅ **M4 Wave 1** Linear 深色主题 + 地图常驻 (无会话可编辑草稿; 深色 OSM 瓦片);
  GUI 16 项 15 PASS/1 SKIP, Tauri 截图确认 — 见 `docs/M4-ACCEPTANCE.md`
- ⏭️ **M4 Wave 2** (待排): cron 定时、日额度、跑步历史、账号管理评估

## 目录约定

```
docs/00-seed-briefing.md   # 种子简报 (上一阶段会话的实战知识沉淀)
docs/background/           # 背景同步产出 (架构/协议/坑/决策)
docs/ROADMAP.md            # v2 分期 (M1-M4, 方向已定)
reference/                 # paceghost 原代码快照 (只读, .gitignore 排除)
crates/ + app/             # (M1 起) Rust 实现: 内核 crates + Tauri 2 应用
```

## 红线

1. 大方向已拍板; 未逐条拍板的细项按 decisions-open.md 推荐默认执行, 推翻须记录附录 B
2. `/home/sesley/Workspace/paceghost` 是**活的生产仓库** — 只读, 严禁修改
3. 每期实现先过实现计划 (plan mode), 真机验收是硬 DoD
