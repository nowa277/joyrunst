"use strict";

const assert = require("node:assert/strict");

module.exports = {
  id: 8,
  name: "⚡一键开跑 14 步",
  async run(ctx) {
    const { page, cfg, lib, diagnostics } = ctx;
    const key = ctx.sessionKey || cfg.sessionKey || cfg.serial;

    const detail = await lib.selectSession(page, key);
    const session = await lib.waitSession(
      cfg.serial,
      (candidate) => candidate.status.state === "ready" && candidate.status.connected,
      20000,
    );
    assert.ok(session, "开跑前会话不在 ready/connected");

    const dialogsBefore = diagnostics.dialogs.length;
    const runButton = detail.locator('[data-testid="btn-run"]');
    await runButton.scrollIntoViewIfNeeded();
    assert.ok(await runButton.isEnabled(), "「⚡一键开跑」按钮 disabled");
    await runButton.click();

    await page.locator(".pipeline-steps li").first().waitFor({ state: "visible", timeout: 90000 });

    const started = Date.now();
    let steps = [];
    let allOk = false;
    let state = "";
    while (Date.now() - started < 240000) {
      steps = await page.locator(".pipeline-steps li").allInnerTexts();
      allOk = steps.length > 0 && steps.every((step) => step.trim().startsWith("✔"));
      const fleet = await lib.getFleet();
      const current = lib.findSession(fleet, cfg.serial);
      state = current && current.status.state;
      if (allOk && steps.length === cfg.runSteps && state === "playing") break;
      await page.waitForTimeout(2000);
    }

    const dialogs = diagnostics.dialogs.slice(dialogsBefore);
    assert.ok(allOk, `流水线存在非 ✔ 步骤: ${lib.short(steps)}`);
    assert.equal(steps.length, cfg.runSteps, `流水线步骤数=${steps.length} (期望 ${cfg.runSteps})`);
    assert.equal(state, "playing", `流水线结束后 state=${state} (期望 playing)`);

    const fleet = await lib.getFleet();
    const finalSession = lib.findSession(fleet, cfg.serial);
    assert.ok(finalSession && finalSession.status.connected, "开跑后会话不再 connected");

    await lib.shot(page, "08-run");
    return {
      status: "PASS",
      detail: `steps=${steps.length} allOk=${allOk} state=${state} dialogs=${JSON.stringify(dialogs.map((dialog) => dialog.message))}`,
    };
  },
};
