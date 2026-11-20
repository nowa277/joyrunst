"use strict";

const assert = require("node:assert/strict");

module.exports = {
  id: 3,
  name: "地图编辑（加点/拖拽/操作级撤销/清空）",
  async run(ctx) {
    const { page, cfg, lib } = ctx;
    const key = ctx.sessionKey || cfg.sessionKey || cfg.serial;

    await lib.waitForMap(page);
    await lib.selectSession(page, key);
    assert.ok((await page.locator(".leaflet-container").count()) > 0, "会话已连接但地图不可见");

    await lib.clearRoute(page);

    // 只读模式点击不应加点（M4：地图常驻，编辑需显式开启）。
    await lib.ensureEditMode(page, false);
    await lib.clickMap(page, 0.35, 0.55);
    await page.waitForTimeout(600);
    const readonlyCount = await lib.routeCount(page);
    assert.equal(readonlyCount, 0, `只读模式点击后 route-count=${readonlyCount} (期望 0)`);

    await lib.ensureEditMode(page, true);
    await lib.clearRoute(page);
    const added = await lib.addPoints(page, [
      [0.3, 0.5],
      [0.6, 0.45],
      [0.45, 0.7],
    ]);
    assert.equal(added, 3, `3 次点击后 route-count=${added}`);

    const markers = await page.locator(".runst-route-dot").count();
    const paths = await page.locator(".leaflet-overlay-pane path").count();
    assert.equal(markers, 3, `.runst-route-dot=${markers} (期望 3)`);
    assert.ok(paths >= 1, `路线 polyline path=${paths} (期望 >=1)`);
    assert.equal((await lib.routePoints(page)).length, 3, "RunstMap.getRoute() 点数不为 3");

    const beforeDrag = await lib.routePoints(page);
    await lib.dragFirstMarker(page, 70, 45);
    const afterDrag = await lib.routePoints(page);
    const moved =
      afterDrag.length === beforeDrag.length &&
      afterDrag.some(
        (point, index) =>
          Math.abs(point.lat - beforeDrag[index].lat) > 1e-7 ||
          Math.abs(point.lng - beforeDrag[index].lng) > 1e-7,
      );
    assert.ok(moved, `拖拽未改变路线: ${lib.short(beforeDrag)} -> ${lib.short(afterDrag)}`);

    // M4 操作级 undo：拖拽后第一次撤销回到拖拽前的 3 点，第二次撤销回到加第 3 点前的 2 点。
    await page.locator('[data-testid="map-undo"]').click();
    const undo1 = await lib.waitRouteCount(page, 3, 5000);
    assert.equal(undo1, 3, `拖拽后第一次撤销 route-count=${undo1} (期望 3)`);

    await page.locator('[data-testid="map-undo"]').click();
    const undo2 = await lib.waitRouteCount(page, 2, 5000);
    assert.equal(undo2, 2, `第二次撤销 route-count=${undo2} (期望 2)`);

    const cleared = await lib.clearRoute(page);
    assert.equal(cleared, 0, `清空后 route-count=${cleared} (期望 0)`);

    const readded = await lib.addPoints(page, [
      [0.3, 0.5],
      [0.6, 0.45],
      [0.45, 0.7],
    ]);
    assert.equal(readded, 3, `清空后重新加点 route-count=${readded} (期望 3)`);

    await lib.shot(page, "03-map");
    return {
      status: "PASS",
      detail: `readonly=0 click3=${added} markers=${markers} paths=${paths} drag=${moved} undo1=${undo1} undo2=${undo2} clear=${cleared} readd=${readded}`,
    };
  },
};
