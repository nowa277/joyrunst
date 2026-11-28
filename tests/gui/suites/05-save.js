"use strict";

const assert = require("node:assert/strict");

module.exports = {
  id: 5,
  name: "保存路线到会话",
  async run(ctx) {
    const { page, cfg, lib } = ctx;
    const key = ctx.sessionKey || cfg.sessionKey || cfg.serial;

    await lib.selectSession(page, key);
    await lib.ensureEditMode(page, true);
    await lib.clearRoute(page);
    const added = await lib.addPoints(page, [
      [0.32, 0.55],
      [0.58, 0.42],
      [0.48, 0.72],
    ]);
    assert.equal(added, 3, `保存前加点 route-count=${added} (期望 3)`);
    const uiPoints = await lib.routePoints(page);
    assert.equal(uiPoints.length, 3, "RunstMap 路线点数不为 3");

    const saveButton = page.locator('[data-testid="map-save"]');
    assert.ok(await saveButton.isEnabled(), "「保存到会话」按钮 disabled");
    await saveButton.click();

    await page.waitForFunction(
      () => {
        const note = document.querySelector('[data-testid="map-note"]');
        return Boolean(note && (note.textContent || "").includes("Saved to session"));
      },
      null,
      { timeout: 20000 },
    );
    const note = await page.locator('[data-testid="map-note"]').innerText();

    const session = await lib.waitSession(
      cfg.serial,
      (candidate) =>
        candidate.status.route &&
        Array.isArray(candidate.status.route.points) &&
        candidate.status.route.points.length === uiPoints.length,
      15000,
    );
    assert.ok(session, "保存后 /api/fleet 未出现路线");
    const apiPoints = session.status.route.points;
    const same =
      apiPoints.length === uiPoints.length &&
      apiPoints.every(
        (point, index) =>
          Math.abs(point.lat - uiPoints[index].lat) < 1e-9 &&
          Math.abs(point.lng - uiPoints[index].lng) < 1e-9,
      );
    assert.ok(same, `API route.points 与编辑器不一致: ${lib.short({ uiPoints, apiPoints })}`);

    await lib.shot(page, "05-save");
    return {
      status: "PASS",
      detail: `note="${lib.short(note, 100)}" points=${apiPoints.length} same=${same} routeName="${session.status.route.name}"`,
    };
  },
};
