"use strict";

const assert = require("node:assert/strict");

module.exports = {
  id: 16,
  name: "离线/瓦片回退提示",
  async run(ctx) {
    const { page, context, lib, diagnostics } = ctx;

    await lib.waitForMap(page);
    await page
      .locator('[data-testid="no-session"]')
      .waitFor({ state: "visible", timeout: 10000 });
    await page
      .locator('[data-testid="detail-empty"]')
      .waitFor({ state: "visible", timeout: 10000 });
    await page.waitForTimeout(400);
    await lib.ensureEditMode(page, true);
    await lib.clearRoute(page);
    const added = await lib.addPoints(page, [
      [0.3, 0.5],
      [0.6, 0.5],
      [0.45, 0.7],
    ]);
    assert.equal(added, 3, `离线前加点=${added} (期望 3)`);

    const pageErrorsBefore = diagnostics.pageErrors.length;

    let sawOffline = false;
    let sawTile = false;
    let fallback = false;
    let noteText = "";

    await context.setOffline(true);
    try {
      await page
        .locator('[data-testid="offline-note"]')
        .waitFor({ state: "visible", timeout: 5000 });
      sawOffline = true;
      noteText = await page.locator('[data-testid="offline-note"]').innerText();
    } catch {
      sawOffline = false;
    }

    if (!sawOffline) {
      // 兜底：部分 Chrome/Playwright 组合不派发 offline 事件时，直接让瓦片请求失败。
      fallback = true;
      await context.setOffline(false);
      await page.route(/basemaps\.cartocdn\.com|tile\.openstreetmap\.org/, (route) =>
        route.abort("internetdisconnected"),
      );
      await page.evaluate(() => {
        if (window.RunstMap && window.RunstMap.setTiles) window.RunstMap.setTiles("dark");
      });
      try {
        await page
          .locator('[data-testid="tile-note"]')
          .waitFor({ state: "visible", timeout: 12000 });
        sawTile = true;
        noteText = await page.locator('[data-testid="tile-note"]').innerText();
      } catch {
        sawTile = false;
      }
      await page.unroute(/basemaps\.cartocdn\.com|tile\.openstreetmap\.org/);
      await context.setOffline(true);
    } else {
      sawTile = (await page.locator('[data-testid="tile-note"]').count()) > 0;
    }

    assert.ok(sawOffline || sawTile, "断网/瓦片失败后未出现 offline-note 或 tile-note");
    assert.ok(
      (await page.locator(".leaflet-container").count()) > 0,
      "断网后地图容器消失",
    );
    const route = await lib.routeCount(page);
    assert.equal(route, 3, `断网后已加载路线点数=${route} (期望 3)`);
    assert.equal(
      diagnostics.pageErrors.length,
      pageErrorsBefore,
      `断网期间出现 pageerror: ${lib.short(diagnostics.pageErrors.slice(pageErrorsBefore))}`,
    );

    await lib.shot(page, "16-offline");
    await context.setOffline(false);

    return {
      status: "PASS",
      detail: `offlineNote=${sawOffline} tileNote=${sawTile} fallback=${fallback} note="${lib.short(noteText, 120)}" route=${route} pageErrors=0`,
    };
  },
};
