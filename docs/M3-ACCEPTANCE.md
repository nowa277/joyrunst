# M3 验收 — 全功能 GUI + 脚本退役

> 状态: ✅ **验收通过 (2026-11-20)** — 华为真机 API/流水线 20 项 + GUI 13 项全过
> (修复 4 项服务端/引擎问题 + 2 项 GUI 偏差后回归全绿); 唯一 SKIP: 熄屏下蓝点视觉取证
> (以 `jrpos` 连续变化替代, M1/M2 已亮屏验证)。结果见 §4。
> 相关: `docs/SCRIPTS-RETIRED.md` (脚本→功能映射), `docs/background/protocol.md` §9
> (M3 端点契约), `docs/M2-ACCEPTANCE.md` (前置里程碑记录)。

## 1. 功能覆盖矩阵 (RS + WebUI 逐项)

### 1.1 RS 页 (`reference/.../static/index.html` + `app.js`)

| RS 功能 | runst 入口 | 状态 |
|---|---|---|
| 地图点击加点 (≤10000) / 拖拽 / 删除 / 撤销 / 清空 | GUI 地图编辑器 (Leaflet 桥 + Leptos 状态) | 🧪 |
| 节点列表 (前 400 抽样提示) | GUI 节点列表 | 🧪 |
| 草稿自动保存/恢复 (localStorage) | `runst-draft-v1:<key>`, 载入校验 | 🧪 |
| 导入 GPX → 编辑器 / 回放 (2MB/DOCTYPE/ENTITY) | GUI 导入 (走 `/api/fleet/{key}/import`) | ✅ M1 |
| 导出 GPX (8 位小数, creator) | GUI 导出 (客户端生成, 与 app.js:197 同格式) | 🧪 |
| 地点搜索 (Nominatim, ≤5 条) | GUI 搜索框 (→ `/api/search`) | 🧪 |
| 切换到选中地点 (`/api/position`) | GUI「定位到此处」(→ `/api/fleet/{key}/position`) | ✅ M1 端点 / 🧪 UI |
| 播放控制 start/pause/stop + 参数表单 7 字段 | 会话卡控制 + 参数表单 | ✅ M1/M2 |
| playing/paused 时 route/settings 锁定 (400) | 状态机原生语义 | ✅ M1 |
| 播放位置/里程/速度展示 | 会话卡 + 地图红点 (fleet 轮询) | ✅ M2 / 🧪 地图点 |

### 1.2 控制台 / WebUI (`reference/webui/main.py`)

| WebUI 能力 | runst 入口 | 状态 |
|---|---|---|
| 多机总览 (`/api/overview` 聚合) | `GET /api/fleet` + GUI 卡片 | ✅ M2 |
| 一键开跑流水线 (confirm 语义) | `POST /api/fleet/{key}/run` + GUI「⚡一键开跑」 | ✅ 端点 / 🧪 UI |
| 一键停止 (守卫→pause→stop→disconnect) | `POST /api/fleet/{key}/stop-pipeline` + GUI「⏹一键停止」 | ✅ 端点 / 🧪 UI |
| 人脸图上传 (magick 1080x1920 → push) | `/api/fleet/{key}/face` + GUI 上传 | ✅ M2 |
| 步频计算器 (`pg_sensor.js` 公式) | `/api/fleet/{key}/step-cadence` + GUI 计算器 | ✅ M2 |
| 设备日志 tail 40 | `/api/fleet/{key}/device-log` + GUI「查看日志」 | ✅ 端点 / 🧪 UI |
| registry 读/整存 (备份轮换) | `/api/registry` + GUI 登记表编辑 | ✅ M2 |
| 未登记设备列表 | `/api/fleet` discovered + GUI 未登记区 | ✅ M2 |
| 接入状态机 (装包/权限/人脸/登录) | `/api/fleet/onboard` + GUI「接入」10 步 | ✅ M2 实测 |
| WiFi 开通 / mDNS 配对连接 | `wifi-enable` + `pair` + GUI | ✅ M2 实测 (vivo) |
| 事件流 / 流水线历史 | 流水线 steps 即时展示 (历史事件流延后 M4) | 🧪 部分 |
| rs-restart / bridge 进程 | 单守护进程 Fleet 架构下无此对象 (SCRIPTS-RETIRED) | ✅ 退役 |

### 1.3 脚本退役

见 `docs/SCRIPTS-RETIRED.md`: 日常运维 9 项全部有 GUI/端点替代; 研究类脚本保留。

## 2. 桌面端到端步骤 (真机)

> 前提: 停掉 paceghost 的 `route-studio@<alias>` systemd 实例 (设备级全局键互踩, #R8)。

1. **冷启动识别**: 打开 runst → 已插 USB 设备出现在「未登记/可连接」; 点连接 → ready,
   diagnostics.mode 与登记表一致。
2. **地图编辑**: 点图加点 ≥2 → 拖拽一个点 → 撤销 → 清空 → 再点 3 点 → 导出 GPX,
   用文本检查 8 位小数; 刷新/重启 GUI 后草稿自动恢复。
3. **搜索**: 搜「人民广场」→ 列表 ≤5 → 选中平移地图 → 「定位到此处」→ 手机蓝点跳转
   (不改路线)。
4. **一键开跑**: 会话 ready → ⚡ → steps 全绿, 最终 state=playing; 手机 app 开始跑;
   `settings get global jrpos` 每秒变化 (settings 机型)。
5. **一键停止**: ⏹ → 守卫停 → pause/stop → disconnect; 手机侧 `jrgps_feed=0`, `jrpos`
   删除 (testprovider 拆 provider + appops 还原)。
6. **崩溃恢复**: playing 中 `kill -9` runst → 重开 → 会话/守卫按 `fleet.json` 恢复
   (设备在线时 state 回到 ready 或自动续跑, 视看门狗预算)。
7. **WiFi 开通**: USB 设备 → GUI「WiFi 开通」→ 返回 `ip:5555` → 拔线 → 会话仍在线;
   mDNS 列表出现 connect 条目可一键连。
8. **换设备/新设备**: 第二台插入 → 独立会话并行; 未见过的设备走「接入」10 步
   (人工节点: 授权弹窗/华为指纹/登录/选图)。

## 3. 无设备门禁 (每次提交)

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace          # 当前: 引擎 6 + server 31 + adb 26 + core 35 + preset/guard...
( cd app/frontend && trunk build )
cargo run -p jr-server --example mock_server   # curl 冒烟: fleet/run/stop-pipeline/search
```

## 4. 验收记录

### 4.1 真机 API / 流水线 (华为 CDY-AN00, 2026-11-20)

第 1 轮 20 项: 16 PASS, 4 问题; 修复后回归 **全部 PASS** (含崩溃续跑)。
设备: `MKB4C20611016287` (settings 通道); 屏幕全程熄灭, 蓝点截图项 SKIP,
注入以 `jrpos` 8 位小数连续变化为实证。

| 项 | 结果 | 备注 |
|---|---|---|
| 接入 10 步 / registry 回写 / mode=settings | ✅ | done=true, 唯一人工项=登录检查 |
| GPX 导入/路线/播放/暂停/停止 + 注入实证 | ✅ | jrpos 3s 间隔变化; stop 后 feed=0/null |
| playing 锁定 (route/settings 400) | ✅ | settings 走新增 per-key 端点 |
| 一键 run / stop-pipeline (confirm 409) | ✅ | steps 全绿; 14 步含 preset 子步 |
| 每设备流水线互斥 | ✅ | 并发第二个 400「正在执行中」 |
| 守卫 start/stop + fleet.json 台账 | ✅ | guard 随恢复重拉 |
| 步频 150↔131 + registry 同步 | ✅ | 修复后回归通过 |
| 人脸直传 + registry.face 回写 | ✅ | 设备 face_use.jpg 448434 B |
| device-log | ✅ | jrpatch.log tail 20 行 |
| 崩溃恢复 (kill -9 → 重启) | ✅ | `playing:true` 快照 → 自动续跑 + 守卫恢复 |
| wifi-enable | ✅ | 修复 adbd 重启窗口后 1.1s 返回地址; address 重连 ready |
| 安全/契约负例 (Host/Origin/DOCTYPE/范围/重复连接) | ✅ | 文案与 RS 一致 |
| 地点搜索 (真实 Nominatim) | ✅ | 5 条结果; 空/超长 400 |
| registry 往返 + 自动备份 | ✅ | 内容等价, bak 轮换 |

### 4.2 桌面 GUI (headless Chrome + 真实后端, 2026-11-20)

方式: playwright-core + 系统 Chrome 无头 (1280×900), 真实鼠标/键盘/文件上传/
download/`window.confirm` accept; 前端 `http://127.0.0.1:1420` → 后端 8820 → 华为真机。

| # | 用例 | 结果 | 备注 |
|---|---|---|---|
| 1 | 干净加载 (0 console.error/pageerror) | ✅ | 设备/登记表华为条目可见 |
| 2 | GUI 连接 → ready, mode=settings | ✅ | diagnostics 与 registry 一致 |
| 3 | 地图点击加点×3 / marker / polyline / 拖拽 / 清空 / 撤销 | ✅ | 历史含拖拽快照 — 撤销一次回退拖拽, 第二次删点 (操作级 undo, 有意) |
| 4 | 草稿自动保存 + reload 恢复 + 空草稿 | ✅ | 3 点恢复; 清空 reload 后 0 点 |
| 5 | 保存路线到会话 | ✅ | route.points 与编辑器逐点一致 (1e-9) |
| 6 | GPX 导入 (8 点) + 导出 8 位小数 | ✅ | 修复导出名重复 `.gpx.gpx` 后回归 `playground_loop.gpx` |
| 7 | 地点搜索 5 条 + 选中平移 + 定位到此处 | ✅ | current 与搜索结果完全一致 |
| 8 | ⚡一键开跑 (14 步全 ✔) | ✅ | 设备 feed=1, jrpos 持续变化, 里程增长 |
| 9 | ⏹一键停止 (confirm 对话框 accept) | ✅ | 5 步全 ✔; 会话清空; feed=0/jrpos=null |
| 10 | 设备日志 | ✅ | 40 行 jrpatch.log |
| 11 | 步频计算器默认 131/1.70m + 联动 + 应用 | ✅ | 手动应用补成功提示后回归通过; registry 同步 |
| 12 | 登记表编辑保存/恢复 | ✅ | speed 12.34→13.33 往返, 备份轮换 |
| 13 | 异常呈现 (playing 保存路线 400 / 空搜索) | ✅ | RS 原文文案 |

其他观察 (不计失败): OSM 瓦片关闭页面时 6 次 ERR_ABORTED (截图已渲染); 应用步频后
登记表 UI 需下一轮轮询/重新载入才显示新值 (API/registry 已即时); `/api/fleet` 的
mDNS wifi 条目为 best-effort (WiFi 开通与按地址连接已验证)。

### 4.3 结论

M3 验收通过: 华为真机 API/流水线 20 项 + 修复回归全 PASS; GUI 13 项全 PASS
(2 处偏差修复后回归通过)。唯一 SKIP 项: 手机屏幕全程熄灭, "app 蓝点" 视觉取证
以 `jrpos` 连续变化替代 (M1/M2 已在亮屏下验证过蓝点)。
