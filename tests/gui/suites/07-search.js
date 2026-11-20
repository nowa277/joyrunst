"use strict";

const assert = require("node:assert/strict");

module.exports = {
  id: 7,
  name: "地点搜索/选中平移/定位到此处",
  async run(ctx) {
    const { page, cfg, lib } = ctx;

    await lib.clearRoute(page);
    const beforeSearch = await lib.mapPaneSignature(page);

    const search = page.locator('[data-testid="map-search"]');
    await search.fill(cfg.searchQuery);
    await page.locator('[data-testid="map-search-button"]').click();
    await page
      .locator('[data-testid="map-results"] .search-item')
      .first()
      .waitFor({ state: "visible", timeout: 45000 });
    await page.waitForTimeout(1000);

    const items = await page
      .locator('[data-testid="map-results"] .search-item')
      .allInnerTexts();
    const count = items.length;
    assert.ok(count >= 1 && count <= 5, `搜索结果数量=${count} (期望 1..5)`);

    // 搜索响应自身会把视图移到第一条；选第 2 条才能证明“选中”动作触发平移。
    const selectedIndex = count >= 2 ? 1 : 0;
    const beforeSelect = await lib.mapPaneSignature(page);
    await page
      .locator('[data-testid="map-results"] .search-item')
      .nth(selectedIndex)
      .click();
    await page.waitForTimeout(1400);
    const after = await lib.mapPaneSignature(page);
    const viewChanged =
      JSON.stringify(beforeSearch) !== JSON.stringify(after) &&
      (selectedIndex === 0 || JSON.stringify(beforeSelect) !== JSON.stringify(after));
    assert.ok(viewChanged, `选中搜索结果后地图视角未变化: ${lib.short({ beforeSearch, beforeSelect, after })}`);

    const selected = await page
      .locator('[data-testid="map-results"] .search-item.selected')
      .count();
    assert.equal(selected, 1, `选中态搜索结果=${selected} (期望 1)`);

    const apiSearch = await lib.post(
      "/api/search",
      { query: cfg.searchQuery },
      45000,
    );
    assert.ok(apiSearch.ok && apiSearch.json, `POST /api/search 失败: ${lib.short(apiSearch.text)}`);
    const apiResults = apiSearch.json.results || [];
    assert.ok(apiResults.length >= 1, `API 搜索结果为空: ${lib.short(apiSearch.json)}`);
    const target = apiResults[selectedIndex] || apiResults[0];
    assert.ok(target, `API 搜索缺少第 ${selectedIndex + 1} 条结果`);

    await page.locator('[data-testid="map-position"]').click();
    await page
      .locator('[data-testid="map-panel"] p.note-ok')
      .filter({ hasText: "已定位到" })
      .first()
      .waitFor({ state: "visible", timeout: 20000 });
    const note = await page
      .locator('[data-testid="map-panel"] p.note-ok')
      .filter({ hasText: "已定位到" })
      .first()
      .innerText();

    const started = Date.now();
    let current = null;
    while (Date.now() - started < 12000) {
      const fleet = await lib.getFleet();
      const session = lib.findSession(fleet, cfg.serial);
      current = session && session.status.current;
      if (
        current &&
        Math.abs(current.lat - target.lat) <= 0.01 &&
        Math.abs(current.lng - target.lng) <= 0.01
      ) {
        break;
      }
      await page.waitForTimeout(400);
    }
    const near =
      current &&
      Math.abs(current.lat - target.lat) <= 0.01 &&
      Math.abs(current.lng - target.lng) <= 0.01;
    assert.ok(near, `API current=${lib.short(current)} 未接近目标=${lib.short(target)}`);

    await lib.shot(page, "07-search");
    return {
      status: "PASS",
      detail: `count=${count} items=${lib.short(items)} viewChanged=${viewChanged} note="${lib.short(note, 120)}" current=${lib.short(current)} target=${lib.short(target)} near=${near}`,
    };
  },
};
