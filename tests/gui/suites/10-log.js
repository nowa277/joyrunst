"use strict";

const assert = require("node:assert/strict");

module.exports = {
  id: 10,
  name: "设备日志",
  async run(ctx) {
    const { page, cfg, lib } = ctx;
    const key = ctx.sessionKey || cfg.sessionKey || cfg.serial;

    await lib.selectSession(page, key);
    const logButton = page.locator('[data-testid="btn-log"]');
    await logButton.click();
    const pre = page.locator("pre.log").first();
    await pre.waitFor({ state: "visible", timeout: 30000 });
    await page.waitForTimeout(1000);

    const text = await pre.innerText();
    const lines = text.split("\n").filter((line) => line.trim().length > 0).length;
    assert.ok(lines > 0, `设备日志 pre.log 为空（0 行）`);

    const subcard = page.locator(".subcard").filter({ has: page.locator("pre.log") }).first();
    const channel = await subcard
      .locator(".row .muted")
      .first()
      .innerText()
      .catch(() => "");

    await lib.shot(page, "10-log");

    const close = subcard.locator("button", { hasText: /^关闭$/ }).first();
    if ((await close.count()) > 0) await close.click();

    return {
      status: "PASS",
      detail: `lines=${lines} chars=${text.length} channel="${lib.short(channel, 80)}" head="${lib.short(text, 120)}"`,
    };
  },
};
