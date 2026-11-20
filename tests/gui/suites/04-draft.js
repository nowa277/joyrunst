"use strict";

const assert = require("node:assert/strict");

module.exports = {
  id: 4,
  name: "草稿 reload 恢复",
  async run(ctx) {
    const { page, cfg, lib } = ctx;
    const key = ctx.sessionKey || cfg.sessionKey || cfg.serial;

    await lib.selectSession(page, key);
    assert.equal(await lib.waitRouteCount(page, 3, 5000), 3, "前置失败：编辑后应为 3 点");

    await page.waitForTimeout(900); // 草稿 effect 即时写入，留一轮稳定时间
    await page.reload({ waitUntil: "load", timeout: 30000 });
    await lib.waitForMap(page, 20000);
    await lib.sessionTile(page, key).waitFor({ state: "visible", timeout: 15000 });
    await lib.selectSession(page, key);
    const restored = await lib.waitRouteCount(page, 3, 15000);
    assert.equal(restored, 3, `reload 后草稿恢复 route-count=${restored} (期望 3)`);
    await lib.shot(page, "04-draft-restored");

    await lib.clearRoute(page);
    await page.waitForTimeout(900);
    await page.reload({ waitUntil: "load", timeout: 30000 });
    await lib.waitForMap(page, 20000);
    await lib.sessionTile(page, key).waitFor({ state: "visible", timeout: 15000 });
    await lib.selectSession(page, key);
    const cleared = await lib.waitRouteCount(page, 0, 10000);
    assert.equal(cleared, 0, `清空草稿 reload 后 route-count=${cleared} (期望 0)`);
    await page.waitForTimeout(1200);
    assert.equal(await lib.routeCount(page), 0, "清空草稿 reload 后出现会话路线回填");
    await lib.shot(page, "04-draft-cleared");

    return {
      status: "PASS",
      detail: `restored=${restored} afterClearReload=${cleared}`,
    };
  },
};
