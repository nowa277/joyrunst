"use strict";

const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");

module.exports = {
  id: 6,
  name: "GPX 导入/导出 8 位小数",
  async run(ctx) {
    const { page, cfg, lib } = ctx;

    if (!fs.existsSync(cfg.gpx)) {
      throw new Error(`RUNST_GPX 不存在: ${cfg.gpx}`);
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
    assert.equal(imported, 8, `导入后 route-count=${imported} (期望 8)`);
    const name = await page.locator('[data-testid="route-name"]').inputValue();
    assert.ok(name.trim().length > 0, "导入后路线名为空");
    const note = await page.locator('[data-testid="map-note"]').innerText();

    const downloadPromise = page.waitForEvent("download", { timeout: 20000 });
    await page.locator('[data-testid="map-export"]').click();
    const download = await downloadPromise;
    const filename = download.suggestedFilename();
    const savedPath = path.join(cfg.out, "exported.gpx");
    await download.saveAs(savedPath);
    const gpx = fs.readFileSync(savedPath, "utf8");

    const trkpts = (gpx.match(/<trkpt\b/g) || []).length;
    const latDecimals = (gpx.match(/lat="-?\d+\.\d{8}"/g) || []).length;
    const lonDecimals = (gpx.match(/lon="-?\d+\.\d{8}"/g) || []).length;
    const singleGpx = /\.gpx$/i.test(filename) && !/\.gpx\.gpx$/i.test(filename);
    const afterExport = await lib.waitRouteCount(page, 8, 5000);

    assert.equal(trkpts, 8, `导出 trkpt=${trkpts} (期望 8)`);
    assert.equal(latDecimals, 8, `lat 8 位小数数量=${latDecimals} (期望 8)`);
    assert.equal(lonDecimals, 8, `lon 8 位小数数量=${lonDecimals} (期望 8)`);
    assert.ok(singleGpx, `导出文件名不是单 .gpx 后缀: ${filename}`);
    assert.equal(afterExport, 8, `导出后编辑器点数=${afterExport} (期望 8)`);

    await lib.shot(page, "06-gpx");
    return {
      status: "PASS",
      detail: `imported=${imported} name="${name}" note="${lib.short(note, 80)}" download="${filename}" trkpt=${trkpts} lat8=${latDecimals} lon8=${lonDecimals} afterExport=${afterExport}`,
      data: { filename, routeName: name, savedPath },
    };
  },
};
