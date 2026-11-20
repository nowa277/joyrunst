"use strict";

const assert = require("node:assert/strict");

module.exports = {
  id: 1,
  name: "加载/无会话地图/0 console error",
  async run(ctx) {
    const { page, cfg, lib, diagnostics, startedAt } = ctx;

    await lib.waitForMap(page, 20000);
    const mapSeenMs = Date.now() - startedAt;
    await page.waitForTimeout(2500);

    const hasCanvas = (await page.locator('[data-testid="map-canvas"]').count()) > 0;
    const hasLeaflet = (await page.locator(".leaflet-container").count()) > 0;
    const bodyText = await page.innerText("body");
    const deviceVisible = bodyText.includes(cfg.serial);
    const fleet = await lib.getFleet();
    const noSession = (fleet.sessions || []).length === 0;

    const alias = cfg.alias || lib.defaultAlias(cfg.serial);
    await lib.openRegistry(page);
    const row = lib.registryRow(page, alias);
    const registryVisible = (await row.count()) > 0;
    let registrySerialMatch = false;
    let registryText = "";
    if (registryVisible) {
      registryText = await row.innerText();
      const serialColumn = await lib.registryColumnIndex(page, "serial");
      const wifiColumn = await lib.registryColumnIndex(page, "wifi");
      if (serialColumn >= 0) {
        const serialValue = await lib.cellValue(lib.registryCell(row, serialColumn));
        const wifiValue =
          wifiColumn >= 0
            ? await lib.cellValue(lib.registryCell(row, wifiColumn))
            : "";
        // USB serial 或 WiFi 地址都可能作为测试目标 (RUNST_SERIAL)。
        registrySerialMatch =
          serialValue === cfg.serial ||
          wifiValue === cfg.serial ||
          registryText.includes(cfg.serial);
      }
    }
    await lib.closeRegistry(page);

    const consoleErrors = diagnostics.consoleErrors.length;
    const pageErrors = diagnostics.pageErrors.length;

    assert.ok(mapSeenMs <= 3000, `地图首屏可见耗时 ${mapSeenMs}ms (>3000ms)`);
    assert.ok(hasCanvas, '缺少 [data-testid="map-canvas"]');
    assert.ok(hasLeaflet, "缺少 .leaflet-container");
    assert.ok(noSession, `用例 1 要求无会话，但 /api/fleet 有 ${(fleet.sessions || []).length} 个会话`);
    assert.ok(deviceVisible, `设备 ${cfg.serial} 未出现在页面`);
    assert.ok(registryVisible, `登记表未找到 alias=${alias}`);
    assert.ok(registrySerialMatch, `登记表行未包含 serial=${cfg.serial}: ${lib.short(registryText)}`);
    assert.equal(consoleErrors, 0, `console.error=${consoleErrors}: ${lib.short(diagnostics.consoleErrors)}`);
    assert.equal(pageErrors, 0, `pageerror=${pageErrors}: ${lib.short(diagnostics.pageErrors)}`);

    await lib.shot(page, "01-load");
    return {
      status: "PASS",
      detail: `mapSeen=${mapSeenMs}ms mapCanvas=${hasCanvas} leaflet=${hasLeaflet} noSession=${noSession} device=${deviceVisible} registry=${registryVisible} consoleErrors=0 pageErrors=0`,
      data: { mapSeenMs, alias },
    };
  },
};
