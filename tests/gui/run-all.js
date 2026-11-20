#!/usr/bin/env node
"use strict";

// runst M4 GUI 回归顺序执行器。
// - 每个用例独立 try/catch，失败不中断后续；
// - 每步写 /tmp/m4gui-test/results.json，截图同目录；
// - 结束/开始可按需 stop-pipeline(confirm) + disconnect 清理。

const lib = require("./lib");

const SUITES = [
  require("./suites/01-load"),
  require("./suites/14-unbound"),
  require("./suites/02-connect"),
  require("./suites/03-map"),
  require("./suites/04-draft"),
  require("./suites/05-save"),
  require("./suites/06-gpx"),
  require("./suites/07-search"),
  require("./suites/10-log"),
  require("./suites/11-cadence"),
  require("./suites/12-registry"),
  require("./suites/15-session-switch"),
  require("./suites/08-run"),
  require("./suites/13-errors"),
  require("./suites/09-stop"),
  require("./suites/16-offline"),
  require("./suites/17-theme"),
];

function pad(value) {
  return String(value).padStart(2, "0");
}

function selected(suite) {
  if (!lib.cfg.only.length) return true;
  return lib.cfg.only.includes(String(suite.id));
}

async function main() {
  if (process.argv.includes("--list")) {
    for (const suite of SUITES) {
      console.log(`${pad(suite.id)}  ${suite.name}`);
    }
    return;
  }

  lib.ensureOut();
  const results = {
    started_at: new Date().toISOString(),
    finished_at: null,
    env: {
      web_url: lib.cfg.webUrl,
      api: lib.cfg.api,
      serial: lib.cfg.serial,
      gpx: lib.cfg.gpx,
      chrome: lib.cfg.chrome,
      expect_mode: lib.cfg.expectMode,
      run_steps: lib.cfg.runSteps,
      stop_steps: lib.cfg.stopSteps,
      search_query: lib.cfg.searchQuery,
      cleanup_start: lib.cfg.cleanupStart,
      only: lib.cfg.only,
    },
    preflight: null,
    cleanup_start: null,
    cases: [],
    cleanup_end: null,
    diagnostics: null,
    fatal: null,
  };

  try {
    const health = await lib.health();
    if (!health.healthy) {
      throw new Error(`后端 /api/health 不可用: HTTP ${health.status} ${lib.short(health.text)}`);
    }
    const fleet = await lib.getFleet();
    results.preflight = {
      health: health.json,
      sessions: (fleet.sessions || []).map((session) => ({
        key: session.key,
        state: session.status && session.status.state,
      })),
      discovered: (fleet.discovered || []).map((device) => device.udid),
    };
  } catch (error) {
    results.fatal = `preflight: ${error.message}`;
    results.finished_at = new Date().toISOString();
    lib.writeResults(results);
    console.error(`[FATAL] ${results.fatal}`);
    console.error("前置: trunk serve 1420 + runst 后端 8820 + 华为在线");
    process.exitCode = 1;
    return;
  }

  if (lib.cfg.cleanupStart) {
    console.log("[pre] 清理遗留会话 (stop-pipeline confirm + disconnect)…");
    results.cleanup_start = await lib.cleanupSessions();
    const left = results.cleanup_start.sessions_after;
    if (Array.isArray(left) && left.length) {
      results.fatal = `启动清理后仍有会话: ${left.join(", ")}`;
      results.finished_at = new Date().toISOString();
      lib.writeResults(results);
      console.error(`[FATAL] ${results.fatal}`);
      process.exitCode = 1;
      return;
    }
  }

  let browser = null;
  try {
    const launched = await lib.launch();
    browser = launched.browser;
    const { page, context, diagnostics } = launched;
    const ctx = {
      page,
      context,
      browser,
      diagnostics,
      cfg: lib.cfg,
      lib,
      startedAt: Date.now(),
      sessionKey: lib.cfg.sessionKey || lib.cfg.serial,
    };

    try {
      ctx.startedAt = Date.now();
      await lib.gotoApp(page);
      await lib.waitForMap(page, 20000);
      await page.waitForTimeout(1200);
    } catch (error) {
      results.fatal = `页面加载失败: ${error.message}`;
      await lib.shot(page, "fatal-load").catch(() => {});
    }

    for (const suite of SUITES) {
      if (!selected(suite)) continue;
      const label = `${pad(suite.id)} ${suite.name}`;
      const started = Date.now();
      console.log(`\n[case ${label}]`);
      try {
        const outcome = (await suite.run(ctx)) || {};
        const status = outcome.status || "PASS";
        results.cases.push({
          id: suite.id,
          name: suite.name,
          status,
          detail: outcome.detail || "",
          data: outcome.data || null,
          elapsed_ms: Date.now() - started,
        });
        if (status === "SKIP") {
          await lib.shot(page, `${pad(suite.id)}-skip`).catch(() => {});
        }
        console.log(`[${status}] ${label}: ${lib.short(outcome.detail || "", 400)}`);
      } catch (error) {
        results.cases.push({
          id: suite.id,
          name: suite.name,
          status: "FAIL",
          detail: error.message,
          stack: error.stack,
          elapsed_ms: Date.now() - started,
        });
        await lib.shot(page, `${pad(suite.id)}-fail`).catch(() => {});
        console.error(`[FAIL] ${label}: ${error.message}`);
      }
      lib.writeResults(results);
    }

    results.diagnostics = {
      consoleErrors: diagnostics.consoleErrors,
      pageErrors: diagnostics.pageErrors,
      requestFailures: diagnostics.requestFailures.slice(0, 300),
      dialogs: diagnostics.dialogs,
    };
  } catch (error) {
    results.fatal = `运行器异常: ${error.message}`;
    results.fatal_stack = error.stack;
    console.error(`[FATAL] ${results.fatal}`);
  } finally {
    try {
      results.cleanup_end = await lib.cleanupSessions();
    } catch (error) {
      results.cleanup_end = { error: error.message };
    }
    if (browser) await browser.close().catch(() => {});
    results.finished_at = new Date().toISOString();
    results.cases.sort((left, right) => left.id - right.id);
    results.summary = {
      total: results.cases.length,
      pass: results.cases.filter((test) => test.status === "PASS").length,
      fail: results.cases.filter((test) => test.status === "FAIL").length,
      skip: results.cases.filter((test) => test.status === "SKIP").length,
    };
    const file = lib.writeResults(results);
    console.log(
      `\n结果: ${results.summary.pass} PASS / ${results.summary.fail} FAIL / ${results.summary.skip} SKIP -> ${file}`,
    );
    console.log(`截图目录: ${lib.cfg.out}`);
    process.exitCode = results.summary.fail > 0 || results.fatal ? 1 : 0;
  }
}

main().catch((error) => {
  console.error("[FATAL]", error);
  process.exitCode = 1;
});
