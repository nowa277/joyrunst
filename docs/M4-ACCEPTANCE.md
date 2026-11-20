# M4 验收 — Ember 主题 UI + 地图一级常驻

> 状态: ✅ Wave 1 完成 (2026-11-20)。设计基准: `docs/design/DESIGN.md` §8 Ember。
> 本轮范围: 图标/UI 重构 + 地图常驻（cron/额度/历史/账号留到下一轮）。

## 0. 应用图标与品牌艺术字

- 用户选定图标（橙色齿轮 + 米白疾跑弧线 + 暖黑底）已生成 Tauri 全套：
  `app/src-tauri/icons/{32x32,64x64,128x128,128x128@2x,icon.png,icon.ico,icon.icns}`;
  `tauri.conf.json` bundle.icon 已列全。
- 32/64px 仍可辨认（橙色齿轮 + 米白弧线）；速度细线在 32px 自然弱化。
- 品牌艺术字明/暗两套（用户提供）：`brand-dark.png`（白字+橙弧）、
  `brand-light.png`（深灰字+橙弧），按内容裁剪 314×84 / 288×84，顶栏 29px 高
  （约 108/99px 宽，固定槽位避免切换时副标位移）；FLEET 小字与底边对齐。
- 明/暗双主题：`<html data-theme="dark|light">`，顶栏「☀ 浅色 / ☾ 深色」切换，
  localStorage `runst-theme` 持久化；首帧内联脚本恢复避免闪烁。
- 暗色 = Ember（DESIGN §8）；亮色 = 暖白（canvas #fbf8f4 / ink #1c1c1e /
  accent #e55306），地图亮色 OSM 原色，深色滤镜仅暗色生效。
- UI 切换为图标同源 Ember 配色：暖黑、橙红 CTA/路线、米白文字、
  卡片顶部高光、主按钮渐变+轻光；布局/发丝线保持 Linear 结构。
- **入口去重与文件反馈 (2026-11-20 真机使用反馈)**：会话卡移除重复的
  「导入 GPX (本会话)」，地图工具栏是唯一路线导入入口；人脸上传为会话卡唯一入口。
  文件选择改为自定义按钮 + 文件名展示（不再出现 "No file selected"），导入/上传
  成功均有明确提示；原生 input 每次读取后清空，允许重复选择同一文件。

## 0.1 手动配速 / 运行参数 (2026-11-20 真机反馈)

- 会话卡首屏新增**快捷配速**行 (输入 + `应用配速`)，无需滚动即可改配速；
  会话详情底部保留完整「运行参数」面板（发送间隔/速度波动/横向摆动/
  波动周期/随机种子/循环）。
- 配速输入支持 `5:30` / `5'30"` / 纯分钟，实时显示换算 km/h；整包
  `POST /api/fleet/{key}/settings`。播放中应用时 UI 自动
  `pause → settings → start`，无需用户手动暂停，续跑后里程/耗时连续。
- 真机验证 (vivo 10CD9D0FR0001JD，播放中)：12:00 → 6:00 应用后
  API `speed_kmh=10.0` 且 `state=playing`、里程继续增长；恢复 12:00
  后 `speed_kmh=5.0`，无 error。成功提示示例：
  `参数已应用: 配速 6:00/km (10.00 km/h)，已继续跑步`。
- **重启续跑修复**：session 文件新增可选 `playback{distance,elapsed,laps}`
  秒级快照；进程重启恢复时用 `Motion::resume` 从已行驶位置继续，首个注入点
  取恢复位置（不再无条件发 `points[0]` 导致“瞬间回到起点”）。实测重启前
  1165m → 重启后 1172m 继续增长，未回起点；旧 RS session 无 playback 时兼容从起点开始。
- 前端单测：`cargo test` (runst-frontend) 配速解析 2 项通过；
  jr-core `Motion::resume` 恢复位置用例通过。

## 1. 范围与判据

## 1. 范围与判据

| 项 | 判据 |
|---|---|
| 地图一级可见 | 打开应用 3s 内 `.leaflet-container` 存在；**无会话也有地图**（未绑定草稿可编辑/导入，保存/定位禁用） |
| 会话驱动 | 左栏选择会话 → 地图显示该会话路线 + 播放点；切换会话无旧点/旧播放点残留 |
| 编辑交互 | 点击「编辑路线」后可加点/拖拽/右键删/撤销/清空；只读模式点击不加点 |
| 草稿 | 无会话 `runst-draft-v1:__unbound__`；有会话 `runst-draft-v1:<key>`；reload 恢复；切换会话不串写 |
| GPX | 导入（任意状态，走无状态 `/api/import`）；导出 8 位小数、单 `.gpx` 后缀 |
| 深色瓦片 | OSM + 反色滤镜深色化（CARTO 需 API key，弃用）；瓦片失败提示；断网显示 `offline-note` 不崩 |
| 视觉 | Ember 主题（图标驱动）：暖黑/橙红强调/米白文字/发丝线；主按钮渐变+轻光；无大面积渐变/白底 |
| 布局 | 顶栏 56px + 左 rail 300px + 地图 + 会话详情；≥980px 分栏，<980px 上下；地图 ≥45vh |
| 回归 | `tests/gui` 全套 13+3 项 PASS（连接/编辑/草稿/保存/GPX/搜索/开跑/停止/日志/步频/登记表/负例 + 无会话/切换/离线） |
| 真机 | 华为连接后地图可见、保存路线、一键开跑/停止、feed 0→1→0 |

## 2. 无设备门禁

```bash
cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace                     # 预期 157 全绿 (后端未改)
cd app/frontend && cargo check && trunk build
cd tests/gui && npm install && npm test    # 需 app:8820 + trunk serve:1420 + 华为在线
```

## 3. 视觉/布局检查

- [x] 1100×760 与 1280×900 首屏：地图可见、左 rail 与详情不溢出、主按钮一级可达
- [x] 无会话空状态：地图 + 未绑定草稿提示；保存按钮 disabled
- [x] 深色主题：卡片/表格/输入/日志/Leaflet 控件无浅色白条
- [x] 明亮主题：暖白底/深灰字/橙色强调；艺术字切换、地图原色、无暗色残留
- [x] 品牌艺术字：顶栏左上 29px、比例不变形、明暗切换不引起布局跳动
- [x] 断网/瓦片失败：回退提示/离线提示，页面不崩、已加载路线仍可见
- [x] Tauri 窗口截图（重建 `target/debug/app`）：地图/主题正常，无白屏/无资源 404

> 视觉取证: `/tmp/m4gui-test/main-1100.png`、`main-1280.png`、`smoke-map.png`、
> `tauri-window.png`。CARTO dark_all 现要求 API key（无 key 带水印），已改为
> OSM + CSS 反色滤镜深色化（无密钥），浅色回退 = 去掉滤镜。

## 4. 功能回归 (tests/gui)

运行结果: **16 PASS / 0 FAIL / 1 SKIP**（`/tmp/m4gui-test-final2/results.json`；
WiFi 目标 `192.168.1.173:5555`，USB 已断开）。同日之前的 USB 目标整套亦为
16 PASS/0 FAIL/1 SKIP；入口去重 + 文件反馈修改后再次全量复跑通过。
SKIP = 会话切换（当前只有一台华为；播放点清理已在停止用例验证）。

| # | 用例 | 结果 | 备注 |
|---|---|---|---|
| 1 | 加载/无会话地图/0 console error | ✅ | 地图 1.5s 可见；mapCanvas/leaflet/noSession/device/registry |
| 2 | 连接会话 | ✅ | ready, mode=settings, registry 同步 |
| 3 | 地图编辑（加点/拖拽/撤销/清空） | ✅ | 只读点击 0 点；编辑 3 点；拖拽；操作级 undo 3→2；清空 0 |
| 4 | 草稿 reload 恢复 | ✅ | 3 点恢复；清空 reload 0 |
| 5 | 保存到会话 | ✅ | 3 点逐点一致 |
| 6 | GPX 导入/导出 8 位小数 | ✅ | 8 trkpt；lat/lon 8 位；单 `.gpx` |
| 7 | 地点搜索/定位 | ✅ | 4 条；平移；current 与目标完全一致 |
| 8 | 一键开跑 14 步 | ✅ | steps 全 ✔；playing |
| 9 | 一键停止 confirm | ✅ | dialog 文案正确；5 步全 ✔；sessions 空；UI 播放点 0；设备 feed=0/jrpos=null（REA 手工核对，探针 SKIP） |
| 10 | 设备日志 | ✅ | 40 行 |
| 11 | 步频计算器/手动应用 | ✅ | 131/1.70m；150↔131 与 registry 同步 |
| 12 | 登记表编辑 | ✅ | 12.34→13.33；alias span 定位 |
| 13 | 异常呈现 | ✅ | RS 锁定文案；空搜索提示 |
| 14 | 无会话未绑定编辑/导入 | ✅ | 加点/导入 8 点；保存 disabled；提示正确 |
| 15 | 会话切换路线/播放点 | SKIP | 仅 1 台会话 |
| 16 | 离线/瓦片回退 | ✅ | offline-note；路线保留；0 pageerror |
| 17 | 明暗主题/品牌艺术字 | ✅ | dark 默认；切 light 后艺术字/地图滤镜/持久化正确；无溢出 |

## 5. 真机记录

| 项 | 设备 | 结果 | 备注 |
|---|---|---|---|
| 连接 + 地图路线 + 保存 + 一键开跑/停止 | 华为 MKB4C20611016287 | ✅ | 套件通过；停止后 feed=0/jrpos=null（REA 核对）；cadence 131 |

> 不造假绿；失败项保留原始输出与截图。
