"use strict";

const assert = require("node:assert/strict");

module.exports = {
  id: 2,
  name: "GUI 连接会话",
  async run(ctx) {
    const { page, cfg, lib } = ctx;

    await lib.waitForMap(page);
    const registry = await lib.getRegistry();
    const entry = lib.registryEntry(registry, cfg.serial);
    const expectedMode = entry ? entry.mode : null;

    let fleet = await lib.getFleet();
    let session = lib.findSession(fleet, cfg.serial);
    let clicked = false;

    if (!session) {
      const deviceCard = page
        .locator("article.card")
        .filter({ hasText: cfg.serial })
        .filter({ has: page.locator("button", { hasText: /^连接$/ }) })
        .first();
      const cardCount = await deviceCard.count();
      if (cardCount === 0) {
        const body = await page.innerText("body");
        throw new Error(`未找到设备卡（serial=${cfg.serial}）: ${lib.short(body, 600)}`);
      }
      const connectButton = deviceCard.locator("button", { hasText: /^连接$/ }).first();
      assert.ok(await connectButton.isEnabled(), "设备卡「连接」按钮 disabled");
      await connectButton.click();
      clicked = true;

      session = await lib.waitSession(
        cfg.serial,
        (candidate) =>
          candidate.status.state === "ready" && candidate.status.connected === true,
        90000,
      );
    }

    assert.ok(session, "点击连接后 90s 内未出现会话");
    assert.ok(session.status.connected, `会话未连接: ${lib.short(session.status)}`);
    assert.equal(session.status.state, "ready", `会话 state=${session.status.state} (期望 ready)`);
    assert.equal(
      session.status.udid || cfg.serial,
      cfg.serial,
      `会话 udid=${session.status.udid} (期望 ${cfg.serial})`,
    );

    const mode = session.status.diagnostics && session.status.diagnostics.mode;
    assert.ok(mode, `会话缺少 diagnostics.mode: ${lib.short(session.status)}`);
    if (expectedMode) {
      assert.equal(mode, expectedMode, `diagnostics.mode=${mode} 与 registry.mode=${expectedMode} 不一致`);
    }
    if (cfg.expectMode) {
      assert.equal(mode, cfg.expectMode, `diagnostics.mode=${mode} (期望 ${cfg.expectMode})`);
    }

    ctx.sessionKey = session.key;
    await lib.sessionTile(page, session.key).waitFor({ state: "visible", timeout: 10000 });
    await lib.selectSession(page, session.key);
    await page.waitForTimeout(500);

    const selected = await lib.selectedSessionKeys(page);
    assert.ok(selected.includes(session.key), `会话 ${session.key} 未被选中: ${JSON.stringify(selected)}`);

    // 入口去重: 会话卡不再提供第二条「导入 GPX」; 地图工具栏是唯一导入入口。
    const pageText = await page.innerText("body");
    assert.ok(
      !pageText.includes("导入 GPX (本会话)"),
      "会话卡仍存在重复的「导入 GPX (本会话)」入口",
    );
    assert.equal(
      await page.locator('[data-testid="map-import"]').count(),
      1,
      "地图导入入口数量不为 1",
    );
    assert.equal(
      await page.locator('[data-testid="face-input"]').count(),
      1,
      "人脸文件入口数量不为 1",
    );

    await lib.shot(page, "02-connect");
    return {
      status: "PASS",
      detail: `clicked=${clicked} key=${session.key} state=${session.status.state} connected=true mode=${mode} registry.mode=${expectedMode}`,
      data: { key: session.key, mode },
    };
  },
};
