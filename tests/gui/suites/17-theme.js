"use strict";

const assert = require("node:assert/strict");

module.exports = {
  id: 17,
  name: "明暗双主题与品牌艺术字",
  async run(ctx) {
    const { page, lib, diagnostics } = ctx;

    await lib.waitForMap(page);
    await page.waitForTimeout(500);

    // 归一化到暗色 (前面的用例可能切换过主题)。
    await page.evaluate(() => {
      localStorage.setItem("runst-theme", "dark");
      document.documentElement.dataset.theme = "dark";
    });
    await page.reload({ waitUntil: "load" });
    await lib.waitForMap(page);
    await page.waitForTimeout(600);

    const theme = () => page.getAttribute("html", "data-theme");
    const visible = (selector) => page.locator(selector).isVisible();

    assert.equal(await theme(), "dark", "默认主题应为 dark");
    assert.ok(await visible(".brand-wordmark-dark"), "暗色艺术字未显示");
    assert.ok(!(await visible(".brand-wordmark-light")), "暗色下亮色艺术字不应显示");
    const darkFilter = await page
      .locator(".leaflet-tile-pane")
      .evaluate((element) => getComputedStyle(element).filter);
    assert.ok(darkFilter.includes("invert"), `暗色地图缺少深色滤镜: ${darkFilter}`);
    await lib.shot(page, "17-theme-dark");

    await page.click('[data-testid="theme-toggle"]');
    await page.waitForFunction(
      () => document.documentElement.dataset.theme === "light",
      null,
      { timeout: 5000 },
    );
    assert.equal(await theme(), "light", "点击后主题应为 light");
    assert.ok(await visible(".brand-wordmark-light"), "亮色艺术字未显示");
    assert.ok(!(await visible(".brand-wordmark-dark")), "亮色下暗色艺术字不应显示");
    const lightFilter = await page
      .locator(".leaflet-tile-pane")
      .evaluate((element) => getComputedStyle(element).filter);
    assert.ok(
      !lightFilter || lightFilter === "none",
      `亮色地图仍有滤镜: ${lightFilter}`,
    );
    const noOverflow = await page.evaluate(
      () => document.documentElement.scrollWidth <= window.innerWidth,
    );
    assert.ok(noOverflow, "亮色主题出现横向溢出");
    await lib.shot(page, "17-theme-light");

    await page.reload({ waitUntil: "load" });
    await lib.waitForMap(page);
    await page.waitForTimeout(600);
    assert.equal(await theme(), "light", "reload 后主题未持久化");

    await page.click('[data-testid="theme-toggle"]');
    await page.waitForFunction(
      () => document.documentElement.dataset.theme === "dark",
      null,
      { timeout: 5000 },
    );
    assert.equal(await theme(), "dark", "切回 dark 失败");
    assert.equal(diagnostics.pageErrors.length, 0, "存在 pageerror");

    return {
      status: "PASS",
      detail: `darkFilter=${lib.short(darkFilter)} lightFilter=${lib.short(lightFilter)} persist=true overflow=false`,
      data: {},
    };
  },
};
