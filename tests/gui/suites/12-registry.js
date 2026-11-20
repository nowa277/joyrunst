"use strict";

const assert = require("node:assert/strict");

module.exports = {
  id: 12,
  name: "登记表编辑（alias span 定位）",
  async run(ctx) {
    const { page, cfg, lib } = ctx;

    const registry = await lib.getRegistry();
    const entry = lib.registryEntry(registry, cfg.serial);
    assert.ok(entry, `registry 未找到 serial=${cfg.serial}`);
    const alias = entry.alias;

    const overlay = await lib.openRegistry(page);
    let row = lib.registryRow(page, alias);
    await row.waitFor({ state: "visible", timeout: 10000 });
    assert.equal(await row.count(), 1, `登记表未唯一定位 alias=${alias}`);

    // 已知缺陷修复：既有行 alias 是 <span>（只有新增行才是 input），不能再按 inputs[0] 取 alias。
    const aliasCell = lib.registryCell(row, 0);
    const aliasInputs = await aliasCell.locator("input").count();
    assert.equal(aliasInputs, 0, `既有行 alias 应为 span，实际有 ${aliasInputs} 个 input`);
    assert.equal((await aliasCell.innerText()).trim(), alias, "alias span 文本不匹配");

    const speedColumn = await lib.registryColumnIndex(page, "speed_kmh");
    const cadenceColumn = await lib.registryColumnIndex(page, "cadence");
    assert.ok(speedColumn >= 0, "登记表缺少 speed_kmh 列");
    assert.ok(cadenceColumn >= 0, "登记表缺少 cadence 列");

    const originalSpeed = await lib.cellValue(lib.registryCell(row, speedColumn));
    const originalCadence = await lib.cellValue(lib.registryCell(row, cadenceColumn));

    await lib.registryCell(row, speedColumn).locator("input").fill("12.34");
    await page.locator("button", { hasText: /^保存登记表$/ }).click();
    await overlay
      .locator(".note-ok")
      .filter({ hasText: "登记表已保存" })
      .first()
      .waitFor({ state: "visible", timeout: 20000 });
    const savedEntry = await lib.waitRegistry(
      cfg.serial,
      (candidate) => Math.abs(Number(candidate.speed_kmh) - 12.34) < 1e-9,
      15000,
    );
    const savedSpeed = savedEntry ? Number(savedEntry.speed_kmh) : null;
    assert.ok(
      Math.abs(savedSpeed - 12.34) < 1e-9,
      `registry.speed_kmh=${savedSpeed} (期望 12.34)`,
    );

    row = lib.registryRow(page, alias);
    await row.waitFor({ state: "visible", timeout: 10000 });
    await lib.registryCell(row, speedColumn).locator("input").fill("13.33");
    await page.locator("button", { hasText: /^保存登记表$/ }).click();
    await overlay
      .locator(".note-ok")
      .filter({ hasText: "登记表已保存" })
      .first()
      .waitFor({ state: "visible", timeout: 20000 });
    const restoredEntry = await lib.waitRegistry(
      cfg.serial,
      (candidate) => Math.abs(Number(candidate.speed_kmh) - 13.33) < 1e-9,
      15000,
    );
    const restoredSpeed = restoredEntry ? Number(restoredEntry.speed_kmh) : null;
    assert.ok(
      Math.abs(restoredSpeed - 13.33) < 1e-9,
      `registry.speed_kmh 恢复值=${restoredSpeed} (期望 13.33)`,
    );

    await lib.shot(page, "12-registry");
    await lib.closeRegistry(page);

    return {
      status: "PASS",
      detail: `alias=${alias} aliasSpan=true original=${originalSpeed}/${originalCadence} saved=${savedSpeed} restored=${restoredSpeed}`,
    };
  },
};
