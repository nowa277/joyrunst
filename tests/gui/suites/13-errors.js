"use strict";

const assert = require("node:assert/strict");

module.exports = {
  id: 13,
  name: "异常呈现（playing 保存/空搜索）",
  async run(ctx) {
    const { page, cfg, lib } = ctx;
    const key = ctx.sessionKey || cfg.sessionKey || cfg.serial;

    await lib.selectSession(page, key);
    const fleet = await lib.getFleet();
    const session = lib.findSession(fleet, cfg.serial);
    assert.ok(session && session.status.state === "playing", "异常用例前置失败：会话不在 playing");

    await lib.ensureEditMode(page, true);
    await lib.clearRoute(page);
    const added = await lib.addPoints(page, [
      [0.35, 0.5],
      [0.6, 0.45],
      [0.45, 0.7],
    ]);
    assert.equal(added, 3, `异常用例加点=${added} (期望 3)`);

    const saveButton = page.locator('[data-testid="map-save"]');
    assert.ok(await saveButton.isEnabled(), "playing 时「保存到会话」按钮应可点击（由后端拒绝）");
    await saveButton.click();

    const errorTextLocator = page.locator('[data-testid="map-error-text"]');
    await errorTextLocator.waitFor({ state: "visible", timeout: 20000 });
    const saveError = await errorTextLocator.innerText();
    assert.ok(
      /stop playback before replacing the route/i.test(saveError),
      `playing 保存路线未显示 RS 文案: "${lib.short(saveError)}"`,
    );

    await page.locator('[data-testid="map-search"]').fill("");
    await page.locator('[data-testid="map-search-button"]').click();
    await page.waitForFunction(
      () => {
        const errors = [...document.querySelectorAll('[data-testid="map-panel"] p.err.small')];
        return errors.some((element) => (element.textContent || "").includes("Enter a valid place"));
      },
      null,
      { timeout: 10000 },
    );
    const searchErrors = await page
      .locator('[data-testid="map-panel"] p.err.small')
      .allInnerTexts();

    await lib.shot(page, "13-errors");
    return {
      status: "PASS",
      detail: `saveErr="${lib.short(saveError, 160)}" emptySearchErr=${lib.short(searchErrors, 160)}`,
    };
  },
};
