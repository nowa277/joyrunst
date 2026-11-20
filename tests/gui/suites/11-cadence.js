"use strict";

const assert = require("node:assert/strict");

module.exports = {
  id: 11,
  name: "步频计算器/手动应用",
  async run(ctx) {
    const { page, cfg, lib } = ctx;
    const key = ctx.sessionKey || cfg.sessionKey || cfg.serial;

    const detail = await lib.selectSession(page, key);
    const calc = detail.locator(".subcard").filter({ hasText: "步频计算器" }).first();
    await calc.waitFor({ state: "visible", timeout: 10000 });

    const result0 = (await calc.locator(".calc-result").innerText()).trim();
    const inputs = calc.locator(".calc-row input");
    const speed0 = await inputs.nth(0).inputValue();
    const lateral0 = await inputs.nth(1).inputValue();
    const height0 = await inputs.nth(2).inputValue();
    assert.match(result0, /步频\s*131/, `默认步频结果="${result0}" 未包含 131`);
    assert.match(result0.replace(/\s/g, ""), /步幅1\.70m/, `默认步幅结果="${result0}" 未包含 1.70m`);

    await inputs.nth(0).fill("10");
    await page.waitForTimeout(500);
    const result10 = (await calc.locator(".calc-result").innerText()).trim();
    assert.match(result10, /步频\s*98/, `速度 10 时结果="${result10}" 未包含 98`);
    await inputs.nth(0).fill(speed0);

    const manual = detail.locator("label", { hasText: "手动步频" }).locator("input").first();
    const apply = detail.locator("button", { hasText: /^应用步频$/ }).first();

    await manual.fill("150");
    await apply.click();
    await detail
      .locator(".note-ok")
      .filter({ hasText: "已应用步频 150" })
      .first()
      .waitFor({ state: "visible", timeout: 20000 });
    const note150 = await detail
      .locator(".note-ok")
      .filter({ hasText: "已应用步频 150" })
      .first()
      .innerText();
    const entry150 = await lib.waitRegistry(
      cfg.serial,
      (entry) => Number(entry.cadence) === 150,
      15000,
    );
    const cadence150 = entry150 ? Number(entry150.cadence) : null;

    await manual.fill("131");
    await apply.click();
    await detail
      .locator(".note-ok")
      .filter({ hasText: "已应用步频 131" })
      .first()
      .waitFor({ state: "visible", timeout: 20000 });
    const note131 = await detail
      .locator(".note-ok")
      .filter({ hasText: "已应用步频 131" })
      .first()
      .innerText();
    const entry131 = await lib.waitRegistry(
      cfg.serial,
      (entry) => Number(entry.cadence) === 131,
      15000,
    );
    const cadence131 = entry131 ? Number(entry131.cadence) : null;

    assert.equal(cadence150, 150, `registry.cadence=${cadence150} (期望 150)`);
    assert.equal(cadence131, 131, `registry.cadence=${cadence131} (期望 131)`);

    await lib.shot(page, "11-cadence");
    return {
      status: "PASS",
      detail: `default="${result0}" speed=${speed0}/${lateral0}/${height0} speed10="${result10}" note150="${lib.short(note150, 60)}" registry150=${cadence150} note131="${lib.short(note131, 60)}" registry131=${cadence131}`,
    };
  },
};
