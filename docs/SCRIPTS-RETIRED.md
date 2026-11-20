# 脚本退役映射 — paceghost scripts/ → runst 功能

> M3 目标之一: 日常使用零 bash。本表登记每个 paceghost 脚本的 runst 替代入口。
> 状态: ✅ 已替代 / 🧪 替代中 (M3 实现) / 🧳 保留为研究工具 / ⏳ 延后 (M4)
> 源脚本快照: `reference/scripts/`, 原仓库 `/home/sesley/Workspace/paceghost/scripts/`。

## 日常运维 (全部由 runst 接管)

| 脚本 | paceghost 职责 | runst 替代 | 状态 |
|---|---|---|---|
| `joyrun_up.sh` | 一键启动 WebUI+RS+预置+连接+参数+守卫+注入 | GUI「⚡一键开跑」(POST `/api/fleet/{key}/run`) + 接入向导 | ✅ |
| `joyrun_down.sh` | 对称停止 (守卫+注入+断连) | GUI「⏹一键停止」(POST `/api/fleet/{key}/stop-pipeline`) | ✅ |
| `joyrun_switch.sh` | 切设备 (停所有实例→预置→连目标) | fleet 会话模型天然免切换: 每设备独立会话; 点该设备卡即可 | ✅ |
| `joyrun_new_device.sh` | 新机接入 (装包/权限/人脸/tcpip/登记/实例) | GUI「接入」(onboard 10 步) + 「WiFi 开通」(wifi-enable) | ✅ |
| `joyrun_wifi.sh` | WiFi adb 开通/重连 | 「WiFi 开通」端点 (tcpip+connect+登记) + mDNS 无线调试发现/配对 (connect 条目一键连) | ✅ |
| `face_set.sh` | magick 裁剪 + push 人脸图 | GUI 会话卡「上传人脸图」(30MB, magick 管线) | ✅ |
| `face_watch.py` | 人脸弹窗轮询→点确定 | 内置守卫 (jr-guard, guard-start, GUI 开关) | ✅ |
| `stride_sync.py` | 速度→步频同步 | GUI 步频计算器 (同公式 + 横摆增益, cadence-applied) | ✅ |
| `rs_instance.sh` / systemd `route-studio@.service` | 每设备一实例启动器 | 单守护进程 Fleet (无需 systemd 模板) | ✅ (退役) |

## WebUI (paceghost/webui) — 被 Tauri GUI 整体替代

| 能力 | runst 入口 |
|---|---|
| 多机总览 | GUI 会话卡 + `/api/fleet` |
| 一键开跑/停止 | 同 joyrun_up/down 行 |
| 设备登记 devices.json | GUI 登记表编辑 (POST `/api/registry`, 自动备份) |
| 人脸/步频 | GUI 上传 / 计算器 |
| 模块日志 | GUI「查看日志」(`/api/fleet/{key}/device-log`) |
| 事件流/流水线记录 | 流水线 steps 直接显示在会话卡 (不做历史事件流 — M4 评估) |
| jrpos 桥 (坑#9 兜底) | 内置看门狗自愈 (error→重连→续跑), 不再需要独立桥进程 |

## 保留为研究工具 (不产品化)

| 脚本 | 用途 | 说明 |
|---|---|---|
| `ON_RETURN.sh` / `ON_RETURN_stop.sh` | mitm 抓包会话 (USB reverse + 代理) | 逆向研究用; 抓包结论已沉淀 HANDOFF |
| `gpsbridge.py` | 独立无 RS 注入器 (serve/point/probe/off) | 排查注入链路的旁路工具 |
| `mock_gps.py` | 最早的 cmd location 实验 (dance 规避等) | 坑研究档案 |
| `play_route.sh` | 手写经纬度轨迹串注入 | 已被路线播放取代 |
| `joyrun_switch.sh` 的"停所有实例"逻辑 | — | 有意不复刻 (WebUI 单端口纪律, 见 runner.py:1-2) |
| `fence_scan.py` / `joyrun_dump.py` / `flow_overview.py` / `flow_detail.py` | 围栏扫描/设备 dump/抓包摘要 | 逆向研究工具 |
| `joyrun_account.sh` | 换账号 (卸载重装/换设备标识) | 涉及服务端风控; M4 评估, 暂保留 |
| `apps 侧 LSPatch 模块` | GpsFeed/StepHook/FaceHook/DeviceHook | **Kotlin 不动** (决策 D10, 键位协议冻结) |

## 迁移期状态

- paceghost 仓库保持原样 (生产兜底), 本表仅登记 runst 的替代入口。
- **M3 验收已通过 (2026-11-20)**: 日常操作 (开机→连接→开跑→人脸→停止→换设备→
  新设备接入) 全部可走 runst GUI; paceghost 的 systemd 实例可停用, 原页面留作兜底。
