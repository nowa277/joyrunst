# M2 验收指引 (DoD 执行手册) — 真机部分待设备在位

> 对应 ROADMAP v2 M2 验收标准 1-9。**实现基线: mock/fake-adb 级全绿已完成**;
> 真机步骤待用户设备在位时执行 (2026-11-19 夜间实现, 真机测试按用户指示顺延)。

## 0. 无设备验收 (已随实现落地, CI 可复跑)

```bash
cargo test --workspace        # 全 crate 单元/集成测试 (mock + fake-adb)
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --check
```

覆盖的关键断言:
- Fleet 会话所有权: 同 serial 第二个会话结构性拒绝; 物理设备级查重; 断开幂等
- 看门狗: error → 退避重连 → 恢复播放; 预算耗尽停手
- 预置流水线: 8 步命令序列逐字节 (fake adb argv 锁定); jrdevice opt-in 三分支
- 人脸守卫: uiautomator 节点解析/弹窗判定/最下方确定按钮/假 adb 整轮
- devices.json: 校验/备份轮换/兼容格式
- fleet API: 多会话/冲突/onboard 步骤流/registry/guard

## 1. 真机验收 (设备在位时, 按序执行)

### 1.1 双设备并行 (验收 #1/#3/#4)
- 两台设备 (huawei USB + vivo USB/WiFi) 同时 connect → `GET /api/fleet` 两会话
- 分别 start → 各自蓝点独立移动
- 同一设备重复 connect → 400 "already has an active session"
- 一键流水线 (prepare) 对 playing 设备 → 冲突拒绝

### 1.2 看门狗 (验收 #5)
- playing 中拔线/触发注入失败 → state=error → 观察日志 "看门狗: 自动重连" → 恢复 playing
- 预算 (3 次) 耗尽后停手; 人工重连成功 → 预算重置

### 1.3 接入状态机 (验收 #8/#9) ⭐ 用户核心期望
- **一台"从没见过"的设备**插 USB (先用已登记设备验证流程, 再换新机):
  - GUI「接入」→ steps 列表逐步变绿; 中途拔线重插 → 重复接入幂等
  - 未装补丁包 → 人工节点提示 (配置 RUNST_APK 后可自动 install)
  - 未登录 → 人工节点提示 (jrdiag 取证法)
  - 已登记设备 → 不会重复写 devices.json
- 预置后 `settings get global jrstep_cadence/jrface_on/jrdevice_rand` 与 registry 一致
- jrdevice 已有值绝不覆盖 (坑 #11)

### 1.4 人脸 (新功能)
- GUI 上传人脸图 → `adb shell ls -l /sdcard/Android/data/com.joyrunworld.app/files/face_use.jpg` 大小变化
- 开跑后弹人脸 → 守卫日志 "taps" 增加 → jrpatch.log 出现 `face: substituted`
- guard-stop 后不再自动点

### 1.5 registry
- POST /api/registry 保存 → devices.json 备份文件生成 (backups/devices.json.bak-*)
- 非法 alias/重复端口 → 400

## 2. 记录表

| 项 | 结果 | 备注 |
|---|---|---|
| §0 无设备门禁 | ✅ 141 测试 0 失败 / clippy 0 / fmt clean | `61bba82` 时点 |
| §1.1 双设备并行 | ✅ **2026-11-20 全过** (huawei USB/settings + vivo 无线调试/testprovider 同时播放; 隔离/重复拒绝/active 绑定) | 注入面双通道各有 gps evidence; 见下 |
| §1.2 看门狗 | ✅ 2026-11-20 真机实测: 模拟拆 provider → error → 自动重连恢复 playing | injections.gps 重建 |
| §1.3 接入状态机 | ✅ 2026-11-20 vivo 10 步全绿 (仅登录为设计内人工节点) | 自动登记 dev_10cd9d0fr0001jd (port 8765) |
| §1.4 人脸 | ✅ 备份回推管线 + 设备侧字节校验 (脚本 ARG_MAX bug 修复后重跑) | 不覆盖用户现有脸图 |
| §1.5 registry | ✅ 自动 upsert + 备份目录 | ~/.runst/backups |
| 手机侧 | ✅ 用户确认: app 成功适配虚拟定位与路线 | 2026-11-20 |
| WiFi 无线调试 (mDNS 发现+配对+连接) | ✅ 2026-11-20 用户实测: vivo 无线接入成功 (GUI 点击完成, 无数据线) | feature `80b52f0`; 期望形态 "开 WiFi 即识别" 达成 |

## 3. 双设备并行实录 (2026-11-20, API 驱动)

- 设备: huawei MKB4C20611016287 (USB, settings) + vivo 192.168.1.137:32817 (无线调试, testprovider)
- connect 两会话 → 均 ready; 各自 import/route/start → 均 playing、里程独立推进
- 注入面: 两会话 diagnostics.injections 各有 gps (settings 通道与 testprovider 通道同时生效)
- 隔离: pause vivo → huawei 持续 playing ✓
- 重复 connect vivo → 400 `already has an active session` ✓
- RS 兼容端点绑定 active 会话 ✓; 收尾双会话清空 ✓
- 备注: huawei 的 `settings get global jrpos` 设备侧 8 位小数已在 M1 §3 实证; 本次未重复。
