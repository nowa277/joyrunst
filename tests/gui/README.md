# runst M4 GUI 回归（tests/gui）

把 M3 的 13 项 GUI 回归固化进仓库，并补齐 M4 的 4 项（无会话 / 会话切换 / 离线 / 明暗主题），
共 **17 个用例**。使用 `playwright-core` 驱动系统 Chrome，**不下载浏览器**；
真实鼠标/键盘/文件上传/download/`window.confirm` accept。

## 前置

1. 华为真机 USB 在线（`MKB4C20611016287`，settings 通道）。
   - 若 paceghost 的 `route-studio@<alias>` 还在跑，先停掉（设备级全局键互踩）。
2. runst 后端在 `127.0.0.1:8820`（Tauri app 或同端口服务）。
3. 前端 dev server：`cd app/frontend && trunk serve`（默认 1420）。
4. `/usr/bin/google-chrome` 存在；Node.js >= 18。

```bash
cd tests/gui
npm install          # 只装 playwright-core，不会下载 Chromium
npm test             # 输出 /tmp/m4gui-test/results.json + PNG
```

`npm test` 默认会清理（见下）；**不要在非测试设备/正在真机验收的会话上直接跑**。

## 环境变量

| 变量 | 默认 | 说明 |
|---|---|---|
| `RUNST_WEB_URL` | `http://127.0.0.1:1420` | trunk serve 页面 |
| `RUNST_API` | `http://127.0.0.1:8820` | 测试进程直连 API；前端自身仍硬编码 8820 |
| `RUNST_SERIAL` | `MKB4C20611016287` | 设备 serial；会话 key 通常是 serial |
| `RUNST_GPX` | `reference/config/playground_loop.gpx` | GPX 导入样本（8 点） |
| `RUNST_CHROME` | `/usr/bin/google-chrome` | Chrome 可执行文件 |
| `RUNST_OUT` | `/tmp/m4gui-test` | results.json / 截图 / 导出 GPX |
| `RUNST_HEADLESS` | `1` | 设 `0` 可看真实窗口 |
| `RUNST_EXPECT_MODE` | `settings` | 连接后 diagnostics.mode 期望；设空字符串跳过 |
| `RUNST_RUN_STEPS` | `14` | 一键开跑步骤数 |
| `RUNST_STOP_STEPS` | `5` | 一键停止步骤数 |
| `RUNST_SEARCH_QUERY` | `上海人民广场` | 真实 Nominatim 查询（需外网） |
| `RUNST_ALIAS` | `dev_<serial 小写>` | 登记表 alias（serial 匹配失败时兜底） |
| `RUNST_SESSION_KEY` | 空 | 会话 key 覆盖（WiFi/address 目标时用） |
| `RUNST_CLEANUP_START` | `1` | 启动前清理遗留会话；设 `0` 跳过 |
| `RUNST_ONLY` | 空 | 仅跑指定编号，如 `RUNST_ONLY=1,2,3`（依赖链会断，仅调试用） |
| `RUNST_DEVICE_PROBE_FILE` | 空 | 用例 9 设备归零探针（见下） |
| `RUNST_DEVICE_PROBE_JSON` | 空 | 同上，直接给 JSON |
| `RUNST_DEVICE_PROBE_WAIT_MS` | `15000` | 探针文件未出现时等待外部 REA MCP 写入的时长 |
| `RUNST_REQUIRE_DEVICE_PROBE` | `0` | 设 `1` 时用例 9 无探针直接 FAIL（验收建议开启） |

## 用例与执行顺序

编号沿用 M3/M4 验收表；为了依赖（日志/开跑必须在停止前），实际顺序为：

`1 → 14 → 2 → 3 → 4 → 5 → 6 → 7 → 10 → 11 → 12 → 15 → 8 → 13 → 9 → 16 → 17`

| # | 用例 | 关键断言 |
|---|---|---|
| 1 | 加载/无会话地图 | 3s 内 `.leaflet-container`；无会话仍有地图；设备/登记表可见；0 console.error/pageerror |
| 2 | GUI 连接 | 点设备卡「连接」→ API ready/connected + mode 与 registry 一致 |
| 3 | 地图编辑 | 只读点击不加点；编辑后 3 次真实鼠标点击=3 点；拖拽；操作级 undo（拖拽后一次 3 点、再一次 2 点）；清空 0；再加 3 |
| 4 | 草稿 reload | 3 点恢复；清空后 reload 0 点 |
| 5 | 保存路线 | 保存提示 + `/api/fleet` route.points 与编辑器 1e-9 一致 |
| 6 | GPX | 导入 8 点；导出单 `.gpx` 后缀、lat/lon 8 位小数、8 trkpt |
| 7 | 地点搜索 | 真实「上海人民广场」1..5 条；选中平移；定位到此处 → API current 接近 |
| 8 | 一键开跑 | 14 步全 ✔ + API playing |
| 9 | 一键停止 | confirm accept；5 步全 ✔；sessions 空；播放点 0；设备探针 jrgps_feed=0/jrpos=null |
| 10 | 设备日志 | `pre.log` 非空 |
| 11 | 步频 | 默认 131/1.70m；速度 10→98；手动 150 → 提示 + registry 150；恢复 131 |
| 12 | 登记表 | alias 用 span 定位；speed 12.34→保存；13.33 恢复；按表头定位列 |
| 13 | 异常呈现 | playing 保存路线显示 RS「Stop playback before replacing the route」；空搜索「请输入有效地点」 |
| 14 | 无会话未绑定 | 地图可编辑/导入；保存 disabled；提示「未选择会话」 |
| 15 | 会话切换 | 仅 1 台则 SKIP；≥2 台验证选中态 + 无 current 会话播放点 clear |
| 16 | 离线/瓦片 | `setOffline(true)` 或瓦片 abort → `offline-note`/`tile-note`；路线仍在；无 pageerror |
| 17 | 明暗双主题/艺术字 | 默认 dark；切 light 后亮色艺术字显示/暗色隐藏、地图滤镜移除、无横向溢出；reload 持久化；切回 dark |

## 用例 9 的设备归零（REA MCP）

Node 测试进程不能直接调用 REA MCP，因此设备侧断言通过探针文件交接：

1. 用例 9 点击停止后，用 REA MCP `read_adb_setting` 读
   - namespace `global`, key `jrgps_feed` → 期望 `0`
   - namespace `global`, key `jrpos` → 期望 `null`
2. 写入 JSON（任一格式）：

```json
{"jrgps_feed":"0","jrpos":null}
```

```bash
RUNST_DEVICE_PROBE_FILE=/tmp/m4gui-test/device-probe.json \
RUNST_REQUIRE_DEVICE_PROBE=1 npm test
```

无探针时用例 9 的设备子项记为 SKIP（不伪造 PASS）；`RUNST_REQUIRE_DEVICE_PROBE=1`
时升级为 FAIL。若使用 `RUNST_DEVICE_PROBE_FILE`，套件在停止后会最多等待
`RUNST_DEVICE_PROBE_WAIT_MS`（默认 15s）让外部 REA MCP 采集并写文件；也可提前用
`RUNST_DEVICE_PROBE_JSON` 注入一次已知结果（只适合独立跑用例 9 的调试）。

## 清理行为

- **启动前**（`RUNST_CLEANUP_START=1`，默认）：对 `/api/fleet` 每个会话
  `POST stop-pipeline {confirm:true}`，再 `POST disconnect`，并等 sessions 为空。
- **结束时**（无论失败）：同上；即使用例中途抛错也会执行。
- 这会停掉设备注入并断开会话，仅用于测试设备。
- 失败用例保留 `NN-fail.png`；结果即使中途被 kill 也会在每步后落盘。

## 旧脚本缺陷修复点

| 旧脚本 | 缺陷 | 现在 |
|---|---|---|
| `suite1.js` | registry 行 alias 是 `<span>`，却用 `inputs[0].value` 匹配 → null | 用 alias span 文本定位行；speed/cadence 按表头列索引取值 |
| `suite2.js` | `sessionCard` 是 async 函数，却直接 `.locator()` | `lib.selectSession()` 统一返回已 ready 的详情 locator |
| 全部 | 硬编码 serial / GPX 路径 / 输出目录 / Chrome 路径 | `RUNST_*` 环境变量参数化 |
| 全部 | 需点「编辑路线」才出现地图 | M4 地图常驻；用 `[data-testid=map-canvas]` + `map-edit` 切换编辑 |
| `suite1.js` | 撤销期望“删点”（点级） | M4 操作级 undo：拖拽后第一次 3 点、第二次 2 点 |
| 全部 | 依赖 `.route-editor` 文本按钮 | 优先 `data-testid`，保留 `.route-editor`/`.map`/`.runst-route-dot` 兼容 |
| 全部 | confirm 仅日志记录 | 自动 accept 并记录 dialog 文本/数量，供用例 9 断言 |
| 全部 | 收尾依赖用例 9 成功 | 运行器 finally 强制 stop-pipeline + disconnect |

## 输出

```
/tmp/m4gui-test/
  results.json           # cases[] + cleanup + diagnostics + summary
  exported.gpx           # 用例 6 下载
  01-load.png ... 16-offline.png
  NN-fail.png            # 仅失败
```

`results.json` 中 `cases[].status` 为 `PASS/FAIL/SKIP`；`diagnostics` 保留
console/pageerror/requestfailed/dialog 原始记录。不造假绿：失败项保留原始输出与截图。

## Tauri 冒烟

```bash
tests/gui/tauri-smoke.sh
# 或 RUNST_TAURI_BIN=/path/to/app tests/gui/tauri-smoke.sh
```

需已有 `target/debug/app`（`cargo build -p app`）且存在 DISPLAY/Wayland；
启动后 curl `/api/health`，有 X11 `import` 时截 `tauri-window.png`，工具/显示缺失则 SKIP。
