"use strict";

const assert = require("node:assert/strict");

module.exports = {
  id: 15,
  name: "会话切换路线/播放点",
  async run(ctx) {
    const { page, cfg, lib } = ctx;

    const fleet = await lib.getFleet();
    const sessions = fleet.sessions || [];
    assert.ok(sessions.length >= 1, "没有可切换的会话");

    const keys = sessions.map((session) => session.key).sort();
    const selectedBefore = await lib.selectedSessionKeys(page);
    assert.equal(selectedBefore.length, 1, `选中会话数量=${selectedBefore.length} (期望 1)`);
    assert.ok(keys.includes(selectedBefore[0]), `选中会话 ${selectedBefore[0]} 不在 /api/fleet 中`);

    const tileCount = await page.locator('[data-testid="session-tile"]').count();
    assert.equal(tileCount, sessions.length, `会话卡=${tileCount} 与 API sessions=${sessions.length} 不一致`);

    if (sessions.length < 2) {
      return {
        status: "SKIP",
        detail: `仅 1 台会话，无法验证切换；已确认选中态=${selectedBefore[0]}、tile=${tileCount}。播放点清理在停止用例（9）验证`,
      };
    }

    await lib.sessionTile(page, keys[0]).click();
    await page.waitForTimeout(700);
    const selectedFirst = await lib.selectedSessionKeys(page);
    assert.deepEqual(selectedFirst, [keys[0]], `点击 ${keys[0]} 后选中态=${JSON.stringify(selectedFirst)}`);

    await lib.sessionTile(page, keys[1]).click();
    await page.waitForTimeout(900);
    const selectedSecond = await lib.selectedSessionKeys(page);
    assert.deepEqual(selectedSecond, [keys[1]], `点击 ${keys[1]} 后选中态=${JSON.stringify(selectedSecond)}`);

    const second = sessions.find((session) => session.key === keys[1]);
    const secondCurrent = second && second.status.current;
    const playback = await lib.playbackCount(page);
    if (!secondCurrent) {
      assert.equal(playback, 0, `切换到无 current 会话后播放点=${playback} (期望 0，旧点应 clear)`);
    } else {
      assert.ok(playback <= 1, `切换后播放点数量=${playback} (期望 <=1)`);
    }

    await lib.shot(page, "15-session-switch");
    return {
      status: "PASS",
      detail: `sessions=${sessions.length} selected=${selectedFirst[0]} -> ${selectedSecond[0]} secondCurrent=${lib.short(secondCurrent)} playback=${playback}`,
    };
  },
};
