"use strict";

const assert = require("node:assert/strict");

module.exports = {
  id: 9,
  name: "⏹一键停止 confirm + 设备归零",
  async run(ctx) {
    const { page, cfg, lib, diagnostics } = ctx;
    const key = ctx.sessionKey || cfg.sessionKey || cfg.serial;

    const detail = await lib.selectSession(page, key);
    const before = await lib.getFleet();
    const session = lib.findSession(before, cfg.serial);
    assert.ok(session, "停止用例前置失败：会话不存在");
    assert.equal(session.status.state, "playing", `停止前置 state=${session.status.state} (期望 playing)`);

    await lib.startPipelineStepRecorder(page);
    // 清掉上一轮（开跑）仍显示在 DOM 的 14 步，避免停止步骤未渲染时误读。
    await page.evaluate(() => {
      window.__runstPipelineSteps = [];
    });
    const dialogsBefore = diagnostics.dialogs.length;
    const responsePromise = page.waitForResponse(
      (response) =>
        response.request().method() === "POST" &&
        response.url().includes("/stop-pipeline") &&
        response.status() === 200,
      { timeout: 200000 },
    );

    const stopButton = detail.locator('[data-testid="btn-stop-pipeline"]');
    await stopButton.scrollIntoViewIfNeeded();
    assert.ok(await stopButton.isEnabled(), "「⏹一键停止」按钮 disabled");
    await stopButton.click();

    const response = await responsePromise;
    const payload = await response.json().catch(() => null);

    // 等 UI 轮询拿掉会话（stop-pipeline 内 disconnect）。
    const started = Date.now();
    let sessions = [];
    while (Date.now() - started < 180000) {
      const fleet = await lib.getFleet();
      sessions = fleet.sessions || [];
      if (sessions.length === 0) break;
      await page.waitForTimeout(800);
    }
    assert.equal(sessions.length, 0, `停止后 /api/fleet 仍有 ${sessions.length} 个会话`);

    let steps = await lib.readPipelineStepRecorder(page);
    let stepsSource = "ui";
    if (!steps.length && payload && Array.isArray(payload.steps)) {
      stepsSource = "api";
      steps = payload.steps.map(
        (step) => `${step.ok ? "✔" : "✘"} ${step.step} — ${step.detail || ""}`.trim(),
      );
    }
    const allOk = steps.length > 0 && steps.every((step) => step.trim().startsWith("✔"));
    assert.ok(allOk, `停止流水线存在非 ✔ 步骤: ${lib.short(steps)}`);
    assert.equal(steps.length, cfg.stopSteps, `停止步骤数=${steps.length} (期望 ${cfg.stopSteps})`);

    const dialogs = diagnostics.dialogs.slice(dialogsBefore);
    assert.ok(dialogs.length >= 1, "停止未出现 window.confirm 对话框");
    assert.ok(
      dialogs.some((dialog) => dialog.accepted === true),
      `confirm 对话框未被 accept: ${JSON.stringify(dialogs)}`,
    );

    await page
      .locator('[data-testid="no-session"]')
      .waitFor({ state: "visible", timeout: 10000 });
    await page.waitForTimeout(600);
    const playback = await lib.playbackCount(page);
    assert.equal(playback, 0, `停止后播放点=${playback} (期望 0)`);

    const probe = await lib.waitForDeviceProbe();
    if (!probe.available && process.env.RUNST_REQUIRE_DEVICE_PROBE === "1") {
      throw new Error(`设备归零探针缺失（RUNST_REQUIRE_DEVICE_PROBE=1）: ${probe.reason}`);
    }
    let deviceStatus = "SKIP";
    let deviceDetail = probe.reason || "未提供设备探针";
    if (probe.available) {
      deviceStatus = lib.deviceProbePass(probe) ? "PASS" : "FAIL";
      deviceDetail = `jrgps_feed=${lib.short(probe.jrgps_feed)} jrpos=${lib.short(probe.jrpos)}`;
      assert.equal(
        deviceStatus,
        "PASS",
        `设备状态未归零（REA MCP 探针）: ${deviceDetail}`,
      );
    }

    await lib.shot(page, "09-stop");
    return {
      status: "PASS",
      detail: `sessions=0 steps=${steps.length} stepsSource=${stepsSource} allOk=${allOk} dialogs=${JSON.stringify(dialogs.map((dialog) => dialog.message))} playback=${playback} device=${deviceStatus} (${deviceDetail})`,
      data: { deviceStatus, stepsSource },
    };
  },
};
