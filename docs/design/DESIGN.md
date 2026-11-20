# runst 设计语言 — Linear 主题 (M4 基准)

> 选型日期: 2026-11-20; 用户指令: "UI 的设计和组件可以参考
> https://github.com/VoltAgent/awesome-design-md" + "选择一个你认为最适合参考主题"。
> 本文是 runst M4 UI 的**唯一设计基准**; 实现以本文 token/组件规则为准。
>
> 来源: VoltAgent/awesome-design-md → `design-md/linear.app/DESIGN.md`
> (MIT License, 访问于 2026-11-20)。本文是面向 runst 的**改编摘要**, 不是原文拷贝;
> 形状/间距/颜色值来自该设计分析, 组件映射为 runst 自定。

## 1. 为什么选 Linear (对比其它候选)

| 主题 | 气质 | 适配度 |
|---|---|---|
| **Linear** ✅ | 近黑画布 + 四级表面 + 发丝线 + 单一薰衣草蓝; 密集、技术、克制 | **最贴合 runst**: 设备/会话/流水线/日志都是密集信息卡; 地图可作"产品截图"式一级面板 |
| Raycast | 命令面板/启动器, 白色主 CTA, 多彩分类色 | 适合 launcher, 不适合常驻控制台; 多彩色会与地图/状态色冲突 |
| Vercel | 极简黑白, 营销页感强 | 组件密度与状态表达不足 |
| Supabase | 品牌绿强绑定 | 绿色会与"成功/运行中"语义冲突 |
| Warp | 终端感强 | 只适合日志区, 不适合整体 |

结论: **Linear 主题**。核心是"软件工艺文档"气质 — 深色、精确、安静的高级感,
与 runst 的桌面工具定位一致; 单一强调色保证状态色 (绿/黄/红) 只承担语义。

## 2. 设计原则

1. **近黑画布 + 表面阶梯**: 用四级表面表达层级, 不用阴影/渐变。
2. **发丝线分隔**: 1px 边框 (`#23252a` / 强 `#34343a`) 是主要分隔手段。
3. **单一强调色**: 薰衣草蓝 `#5e6ad2` 只用于主 CTA、焦点环、选中态、路线线;
   绝不做装饰性大色块。
4. **语义色克制**: 成功 `#27a644`、警示琥珀、错误红只出现在状态点/徽章/错误文本。
5. **排版即层级**: Inter (回退 system-ui) 500/600; 标题负字距, 正文 0;
   序列号/端口/坐标/IP 一律等宽字体。
6. **4px 网格**, 圆角 6/8/12 (卡片 12, 按钮/输入 8, 徽章 pill)。
7. **动效短促**: 120–160ms ease-out, 只做 hover/focus/展开; 不做弹跳/发光。
8. **地图是一级公民** (用户 2026-11-20 明确): 打开应用即见地图, 不藏在会话卡
   "编辑路线"按钮后面。

## 3. Design Tokens

### 3.1 颜色

| Token | 值 | 用途 |
|---|---|---|
| `--canvas` | `#010102` | 应用背景 (近黑微蓝) |
| `--surface-1` | `#0f1011` | 卡片/面板/地图框 |
| `--surface-2` | `#141516` | hover/次级面板/表头 |
| `--surface-3` | `#18191a` | 输入框/代码块 |
| `--surface-4` | `#191a1b` | 最上层浮层 |
| `--hairline` | `#23252a` | 卡片/分隔线 |
| `--hairline-strong` | `#34343a` | 输入聚焦/强调边框 |
| `--ink` | `#f7f8f8` | 主文本 |
| `--ink-muted` | `#d0d6e0` | 次级文本 |
| `--ink-subtle` | `#8a8f98` | 说明/标签 |
| `--ink-tertiary` | `#62666d` | 禁用/脚注 |
| `--accent` | `#5e6ad2` | 主按钮/焦点环/选中/路线 |
| `--accent-hover` | `#828fff` | 主按钮 hover |
| `--accent-pressed` | `#5e69d1` | 主按钮 active |
| `--success` | `#27a644` | 运行中/成功 |
| `--warning` | `#d9a441` | paused/需确认 |
| `--danger` | `#e5484d` | error/停止/危险 |
| `--overlay` | `rgba(0,0,0,.6)` | 确认弹窗遮罩 |

> 状态点颜色: idle `--ink-tertiary`; ready `--ink-muted`; playing `--success`;
> paused `--warning`; completed `--accent`; error `--danger`。

### 3.2 排版

| 角色 | 规格 | 用途 |
|---|---|---|
| 标题 | Inter 20–22px / 600 / -0.4px | 页面/卡组标题 |
| 卡片标题 | Inter 16px / 600 | 设备名/会话标题 |
| 正文 | Inter 14px / 400 / 1.5 | 默认 |
| 辅助 | Inter 12px / 400 / `--ink-subtle` | 标签/提示 |
| 按钮 | Inter 14px / 500 | 所有按钮 |
| 等宽 | `ui-monospace, "JetBrains Mono", Menlo, monospace` 12–13px | serial/port/坐标/IP/日志/流水线步骤 |

字体: 优先 `Inter`（若系统可用），否则 `-apple-system, "Segoe UI", Roboto, system-ui`；
不引入网络字体，保证离线可用。

### 3.3 间距 / 圆角

- 间距: 4 / 8 / 12 / 16 / 24 / 32 (基础 4px)。
- 卡片内边距 16–20；页面区块间距 24–32。
- 圆角: 输入/按钮 8px；卡片 12px；地图框 12px；徽章 pill；日志块 8px。

## 4. 组件映射 (runst 专用)

| 组件 | 规格 |
|---|---|
| **App Shell** | `--canvas` 背景；顶栏 56px：左侧字标 `runst`（600，字距 -0.2）+ 右侧连接状态点/刷新；顶栏下 1px hairline |
| **设备/会话卡** | `--surface-1` + 1px `--hairline` + 12px 圆角；标题行：状态点 + 名称 + 等宽 serial；hover → `--surface-2`；选中会话左侧 2px `--accent` 竖条 |
| **主按钮** (⚡一键开跑) | `--accent` 底 / 白字 500 / 8px 圆角 / padding 8×14；hover `--accent-hover`；disabled 40% 透明 |
| **次按钮** (停止/连接/保存) | `--surface-1` 底 + hairline + `--ink`；hover `--surface-2` |
| **危险按钮** (⏹一键停止) | 透明底 + `--danger` 文字/边框；hover 8% 红底；不与主按钮抢视觉 |
| **输入框** | `--surface-1` 底 + hairline；focus: `--hairline-strong` + 2px `--accent` 焦点环 |
| **状态徽章** | pill，`--surface-2` 底，12px 文本，状态点 6px 圆点 |
| **流水线 steps** | 等宽 12px 两列（step / detail），✔ `--success` / ✘ `--danger`；detail 用 `--ink-subtle`，单行省略 |
| **日志块** | `--surface-2` + hairline + 8px 圆角；等宽 12px；最大高 16rem，内部滚动 |
| **登记表** | 表头 `--surface-2` 12px `--ink-subtle`；行 hairline 分隔；hover `--surface-2`；serial/port/坐标等宽；不用斑马纹 |
| **地图面板** | 一级常驻：`--surface-1` 框 + 12px 圆角 + hairline；高度 ≥ 45vh；Leaflet 控件深色化 |
| **确认弹窗** | `--overlay` 遮罩 + `--surface-2` 面板 + 12px 圆角；主按钮 confirm / 次按钮取消；文案保留后端原文 |
| **文件选择** | 自定义按钮 (label.file-button) + 隐藏原生 input；选择后由 `.file-name` 显示文件名，禁止出现 "No file selected"；成功后 `.note-ok` 提示文件名/数量 |
| **空状态** | 居中 `--ink-subtle` 文案 + 一个主按钮（导入 GPX / 连接设备） |

## 5. M4 布局 (地图一级可见)

```
┌──────────────────────────────────────────────────────────────┐
│ runst                                        ● 已连接 2 台  ↻ │ 56px 顶栏
├───────────────┬──────────────────────────────────────────────┤
│ 设备 / 会话    │  地图面板 (常驻, surface-1 卡片)              │
│ (280px rail)  │  ├ Leaflet 深色瓦片 + 路线 + 播放点           │
│ ┌───────────┐ │  ├ 地图工具条: 导入 GPX / 导出 / 撤销 / 清空  │
│ │ ● 华为     │ │  └ 搜索框 + 结果 popover                     │
│ │ settings  │ ├──────────────────────────────────────────────┤
│ │ ⚡ ▶ ⏹    │ │  会话详情: 状态/参数/流水线 steps/日志/人脸   │
│ └───────────┘ │  (surface-1 卡片, 可折叠区块)                 │
│ 未登记设备…    │                                              │
└───────────────┴──────────────────────────────────────────────┘
```

- 打开应用即渲染地图（无会话时显示空状态：可先编辑/导入路线，连接后下发）。
- 会话选择切换地图路线与播放点；不再需要点「编辑路线」才看到地图。
- 窄窗口 (<980px) 退化为上下布局：地图在上，会话详情在下。
- 地图瓦片: 默认 **OSM + CSS 反色滤镜深色化**（只作用 tile pane；CARTO dark_all
  已要求 API key，无密钥会带水印，弃用）；瓦片失败/用户切换时去掉滤镜回退浅色
  （离线不出现白屏，保留已加载路线）。
- 路线色 `--accent`，已下发路线同色；播放位置点 `--danger` 15px + 白描边。
- Leaflet 缩放/版权控件应用深色样式（`--surface-2` 底、`--ink` 字）。

## 6. 反模式 (禁止)

- 禁止渐变、发光、玻璃拟态、霓虹、超大圆角 (≥24px 卡片)。
- 禁止第二个装饰强调色; 状态色不得用于非语义装饰。
- 禁止纯白大背景页面; 浅色地图是唯一允许的大面积亮面。
- 禁止把关键动作藏进二级菜单 (地图/开跑/停止必须一级可达)。
- 禁止自定义无意义的图标集; 用文字符号 + 少量内联 SVG (stroke 1.5)。

## 8. Ember 变体 — 图标驱动配色 (2026-11-20)

用户选定应用图标（橙红齿轮 + 米白疾跑弧线 + 近黑暖底），UI 从 Linear 薰衣草蓝切换
到同源的 **Ember** 暖色主题；布局/几何仍沿用 Linear 的密度与发丝线。

| Token | 值 | 用途 |
|---|---|---|
| `--canvas` | `#0b0806` | 暖近黑画布 |
| `--surface-1` | `#14100d` | 卡片/面板 |
| `--surface-2` | `#1b1511` | hover/次级面板 |
| `--surface-3` | `#221a15` | 输入/代码块 |
| `--surface-4` | `#2a201a` | 浮层 |
| `--hairline` | `#2e241d` | 发丝线 |
| `--hairline-strong` | `#49382c` | 聚焦/强调边框 |
| `--ink` | `#f7efe6` | 主文本 (米白) |
| `--ink-muted` | `#dcc9b8` | 次级 |
| `--ink-subtle` | `#a48e7c` | 说明 |
| `--ink-tertiary` | `#78665a` | 禁用 |
| `--accent` | `#ff6a1a` | 主强调 (路线/CTA/焦点) |
| `--accent-hover` | `#ff8a3d` | hover |
| `--accent-pressed` | `#e85a0f` | active |
| `--on-accent` | `#1c0d05` | 橙色按钮上的深色字 (对比度) |
| `--cream` | `#f5e2d1` | 图标米白呼应 (次强调/选中文本) |
| `--success` | `#3fb950` | 运行中 |
| `--warning` | `#f2b544` | 暂停/提醒 |
| `--danger` | `#e5484d` | error/停止 |
| `--accent-gradient` | `linear-gradient(135deg,#ff8a2a,#f05a08)` | 主按钮/品牌强调 |
| `--glow` | `0 6px 18px rgb(255 106 26 / 18%)` | 主按钮/选中态轻微暖光 |

- 卡片增加 `inset 0 1px 0 rgb(255 255 255 / 4%)` 顶部高光，呼应图标的轻微立体感。
- 允许主按钮用上述渐变与轻微暖光；其余组件仍禁止渐变/大阴影。
- 地图：路线 `#ff6a1a`，播放点 `#e5484d`；OSM 深色滤镜加暖色调
  （`invert(1) hue-rotate(180deg) brightness(.9) contrast(.9) sepia(.18) saturate(1.15)`）。
- 顶栏品牌区使用品牌艺术字（见 8.1）；应用图标保留为窗口/桌面图标与 favicon。
- 顶部/空状态可加极淡暖色径向光晕（≤8% 透明度），不做大面积氛围渐变。

### 8.1 明暗双主题 + 品牌艺术字

- `<html data-theme="dark|light">`, 默认 dark; localStorage `runst-theme` 持久化;
  首帧内联脚本恢复, 避免闪烁。顶栏 `theme-toggle` 切换。
- 品牌艺术字: `brand-dark.png`（白字+橙弧）/ `brand-light.png`（深灰字+橙弧）,
  内容裁剪后 314×84 / 288×84, 顶栏显示高度 29px（宽约 108/99px）; FLEET 小字
  (`--ink-subtle`, 11px, 0.12em) 与艺术字底边对齐。图标保留为窗口/桌面图标。
- Light token（`:root[data-theme="light"]`）:
  canvas `#fbf8f4`; surface-1 `#ffffff`; surface-2 `#f6f1ea`; surface-3 `#efe7dd`;
  surface-4 `#e8ded2`; hairline `#e6dcd1`; hairline-strong `#cfbfae`;
  ink `#1c1c1e`; ink-muted `#4a423b`; ink-subtle `#7a6f65`; ink-tertiary `#a09488`;
  accent `#e55306`; accent-hover `#f26a1f`; accent-pressed `#c84605`;
  success `#2e7d32`; warning `#b26a00`; danger `#c62828`;
  card-shadow `0 1px 2px rgb(45 30 15 / 6%), 0 8px 24px rgb(45 30 15 / 4%)`.
- 亮色下地图使用 OSM 原色（不套反色滤镜），路线/点仍橙色；Leaflet 控件/attribution
  用变量适配；深色滤镜仅在 `[data-theme="dark"]` 生效。
- 主按钮在两种主题下都使用橙金渐变 + `--on-accent` 深色文字（对比度优先）。

## 9. 验收 (M4 主观 + 客观)

1. 打开应用 3s 内可见地图（无会话显示空状态），1080×760 与 1280×900 均成立。
2. 所有一级动作 (连接/开跑/停止/导入/保存) 在首屏可达。
3. 颜色/圆角/字号全部来自本文 token; 无硬编码色值散落 (grep 检查)。
4. 深浅地图回退可用; 断网不出现空白地图 (显示离线提示与已加载路线)。
5. 用户主观验收 "美观简洁"; 保留既有 13 项 GUI 功能回归全 PASS。
