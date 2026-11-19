# runst — paceghost 的 Rust 重写仓库

把 [paceghost](../paceghost) 校园跑自动化工具链 (Route Studio + WebUI + 脚本) 用 Rust 重写。

## 当前阶段: 背景同步 + 原代码迁移 (未开始 Rust 实现)

大方向(架构/协议/范围)尚未决策, 见 `docs/00-seed-briefing.md` §7 待决策清单。
当前工作只允许:

- 📚 **背景同步** — 从 paceghost 原始代码提炼架构/协议/坑清单/生命周期不变量 → `docs/background/`
- 📦 **原代码迁移** — 把 paceghost 可读源码迁入 `reference/` (只读参考, 不参与构建)
- 🗺️ **仓库骨架** — README / ROADMAP 草案 (标注方向未定)

## 目录约定

```
docs/00-seed-briefing.md   # 种子简报 (上一阶段会话的实战知识沉淀) ← 先读这个
docs/background/           # 背景同步产出 (架构/协议/坑/待决策)
docs/ROADMAP.md            # 分期草案 (M1/M2/M3, 方向未定标注)
reference/                 # paceghost 原代码迁移 (只读, .gitignore 排除)
src/                       # (未来) Rust 实现 — 本阶段禁止
```

## 红线

1. 本阶段**禁止写任何 Rust 实现代码**
2. `/home/sesley/Workspace/paceghost` 是**活的生产仓库** — 只读, 严禁修改
3. 大方向决策由用户拍板, 子代理只整理素材和推荐选项
