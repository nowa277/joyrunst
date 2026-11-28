"use strict";

const assert = require("node:assert/strict");

module.exports = {
  id: 14,
  name: "无会话未绑定编辑/导入",
  async run(ctx) {
    const { page, cfg, lib } = ctx;

    const fleet = await lib.getFleet();
    assert.equal((fleet.sessions || []).length, 0, "无会话用例前置失败：存在活动会话");

    await lib.waitForMap(page);
    await page
      .locator('[data-testid="no-session"]')
      .waitFor({ state: "visible", timeout: 10000 });
    await lib.ensureEditMode(page, true);

    // 双击加点，验证未绑定草稿可编辑。
    await lib.clearRoute(page);
    const added = await lib.addPoints(page, [
      [0.28, 0.55],
      [0.62, 0.5],
    ]);
    assert.equal(added, 2, `未绑定草稿加点后 route-count=${added} (期望 2)`);

    const saveButton = page.locator('[data-testid="map-save"]');
    const saveDisabled = await saveButton.isDisabled();
    assert.ok(saveDisabled, "无会话时「保存到会话」应 disabled");

    const panel = page.locator('[data-testid="map-panel"]');
    const panelText = await panel.innerText();
    assert.ok(
      panelText.includes("No session selected") || panelText.includes("unbound draft"),
      `无会话提示缺失: ${lib.short(panelText)}`,
    );

    // 无会话也能通过无状态 /api/import 导入 GPX。
    if (!require("node:fs").existsSync(cfg.gpx)) {
      throw new Error(`GPX 不存在: ${cfg.gpx}`);
    }
    await page.locator('[data-testid="map-import"]').setInputFiles(cfg.gpx);
    await page.waitForFunction(
      () => {
        const note = document.querySelector('[data-testid="map-note"]');
        return Boolean(note && (note.textContent || "").includes("Loaded GPX"));
      },
      null,
      { timeout: 20000 },
    );
    const imported = await lib.waitRouteCount(page, 8, 10000);
    assert.equal(imported, 8, `无会话导入后 route-count=${imported} (期望 8)`);

    const saveStillDisabled = await saveButton.isDisabled();
    assert.ok(saveStillDisabled, "无会话导入后「保存到会话」仍应 disabled");

    const note = await page.locator('[data-testid="map-note"]').innerText();
    await lib.shot(page, "14-unbound");

    // 清空，避免未绑定草稿干扰后续会话草稿。
    await lib.clearRoute(page);

    return {
      status: "PASS",
      detail: `add=2 saveDisabled=${saveDisabled} import=8 note="${lib.short(note, 120)}"`,
    };
  },
};
