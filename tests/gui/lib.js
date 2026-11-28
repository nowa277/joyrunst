"use strict";

// runst M4 GUI 回归公共库。
// 只用 playwright-core 驱动系统 Chrome（不下载浏览器），不启动/管理 adb 或后端。

const fs = require("node:fs");
const path = require("node:path");
const { chromium } = require("playwright-core");

function numberEnv(name, fallback) {
  const raw = process.env[name];
  if (raw === undefined || raw === "") return fallback;
  const value = Number(raw);
  return Number.isFinite(value) ? value : fallback;
}

function listEnv(name) {
  return String(process.env[name] || "")
    .split(",")
    .map((value) => value.trim())
    .filter(Boolean);
}

const cfg = {
  webUrl: process.env.RUNST_WEB_URL || "http://127.0.0.1:1420",
  api: (process.env.RUNST_API || "http://127.0.0.1:8820").replace(/\/+$/, ""),
  serial: process.env.RUNST_SERIAL || "MKB4C20611016287",
  gpx:
    process.env.RUNST_GPX ||
    "/home/sesley/Workspace/runst/reference/config/playground_loop.gpx",
  chrome: process.env.RUNST_CHROME || "/usr/bin/google-chrome",
  out: process.env.RUNST_OUT || "/tmp/m4gui-test",
  headless: process.env.RUNST_HEADLESS !== "0",
  expectMode: process.env.RUNST_EXPECT_MODE ?? "settings",
  runSteps: numberEnv("RUNST_RUN_STEPS", 14),
  stopSteps: numberEnv("RUNST_STOP_STEPS", 5),
  searchQuery: process.env.RUNST_SEARCH_QUERY || "上海人民广场",
  alias: process.env.RUNST_ALIAS || "",
  sessionKey: process.env.RUNST_SESSION_KEY || "",
  cleanupStart: process.env.RUNST_CLEANUP_START !== "0",
  only: listEnv("RUNST_ONLY"),
};

const SCREENSHOT_NAMES = [
  "01-load",
  "02-connect",
  "03-map",
  "04-draft-restored",
  "04-draft-cleared",
  "05-save",
  "06-gpx",
  "07-search",
  "08-run",
  "09-stop",
  "10-log",
  "11-cadence",
  "12-registry",
  "13-errors",
  "14-unbound",
  "15-session-switch",
  "16-offline",
];

function ensureOut() {
  fs.mkdirSync(cfg.out, { recursive: true });
  return cfg.out;
}

function defaultAlias(serial = cfg.serial) {
  return `dev_${String(serial).toLowerCase()}`;
}

function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

function short(value, limit = 500) {
  const text = typeof value === "string" ? value : JSON.stringify(value);
  return text.length > limit ? `${text.slice(0, limit)}…` : text;
}

async function api(pathname, options = {}) {
  const url = /^https?:\/\//i.test(pathname) ? pathname : `${cfg.api}${pathname}`;
  const headers = { Accept: "application/json", ...(options.headers || {}) };
  const init = {
    method: options.method || "GET",
    headers,
  };
  if (options.json !== undefined) {
    init.body = JSON.stringify(options.json);
    headers["Content-Type"] = "application/json";
  } else if (options.body !== undefined) {
    init.body = options.body;
    if (!headers["Content-Type"]) headers["Content-Type"] = "application/json";
  }
  if (options.timeout !== false) {
    init.signal = AbortSignal.timeout(options.timeout || 20000);
  }
  const response = await fetch(url, init);
  const text = await response.text();
  let json = null;
  try {
    json = text ? JSON.parse(text) : null;
  } catch {
    json = null;
  }
  return { status: response.status, ok: response.ok, text, json, url };
}

function post(pathname, json, timeout) {
  return api(pathname, { method: "POST", json, timeout });
}

async function getFleet() {
  const result = await api("/api/fleet", { timeout: 10000 });
  if (!result.ok || !result.json) {
    throw new Error(`GET /api/fleet 失败: HTTP ${result.status} ${short(result.text)}`);
  }
  return result.json;
}

async function getRegistry() {
  const result = await api("/api/registry", { timeout: 10000 });
  if (!result.ok || !result.json) {
    throw new Error(`GET /api/registry 失败: HTTP ${result.status} ${short(result.text)}`);
  }
  return result.json;
}

async function health() {
  const result = await api("/api/health", { timeout: 5000 });
  return { ...result, healthy: result.ok && Boolean(result.json) };
}

function findSession(fleet, serial = cfg.serial, key = cfg.sessionKey) {
  const sessions = (fleet && fleet.sessions) || [];
  const wanted = [key, serial].filter(Boolean);
  return (
    sessions.find((session) => wanted.includes(session.key)) ||
    sessions.find(
      (session) =>
        session.status &&
        session.status.udid &&
        (wanted.includes(session.status.udid) || session.status.udid === serial),
    ) ||
    null
  );
}

function registryEntries(registry) {
  const devices = (registry && registry.devices) || {};
  return Object.entries(devices).map(([alias, entry]) => ({ alias, ...entry }));
}

function registryEntry(registry, serial = cfg.serial) {
  const entries = registryEntries(registry);
  return (
    entries.find((entry) => entry.serial === serial) ||
    (cfg.alias ? entries.find((entry) => entry.alias === cfg.alias) : null) ||
    entries.find((entry) => entry.alias === defaultAlias(serial)) ||
    null
  );
}

async function waitSession(serial = cfg.serial, predicate = () => true, timeout = 90000) {
  const started = Date.now();
  let last = null;
  while (Date.now() - started < timeout) {
    try {
      const fleet = await getFleet();
      last = findSession(fleet, serial);
      if (last && predicate(last)) return last;
    } catch {
      // 连接中 fleet 短暂失败不致命，继续轮询。
    }
    await sleep(500);
  }
  return last;
}

async function waitSessionState(state, timeout = 90000) {
  return waitSession(cfg.serial, (session) => session.status.state === state, timeout);
}

// ---------- 浏览器 ----------

function attachDiagnostics(page) {
  const diagnostics = {
    console: [],
    consoleErrors: [],
    pageErrors: [],
    requestFailures: [],
    dialogs: [],
  };
  page.on("console", (message) => {
    const record = { type: message.type(), text: message.text() };
    diagnostics.console.push(record);
    if (message.type() === "error") diagnostics.consoleErrors.push(record);
  });
  page.on("pageerror", (error) => {
    diagnostics.pageErrors.push({ type: "pageerror", text: String(error) });
  });
  page.on("requestfailed", (request) => {
    diagnostics.requestFailures.push({
      url: request.url(),
      failure: (request.failure() && request.failure().errorText) || "unknown",
    });
  });
  page.on("dialog", async (dialog) => {
    const record = {
      type: dialog.type(),
      message: dialog.message(),
      accepted: true,
    };
    diagnostics.dialogs.push(record);
    try {
      await dialog.accept();
    } catch (error) {
      record.accepted = false;
      record.error = String(error);
    }
  });
  return diagnostics;
}

async function launch() {
  ensureOut();
  if (!fs.existsSync(cfg.chrome)) {
    throw new Error(`RUNST_CHROME 不存在: ${cfg.chrome}`);
  }
  const browser = await chromium.launch({
    executablePath: cfg.chrome,
    headless: cfg.headless,
    args: ["--no-sandbox", "--disable-dev-shm-usage"],
  });
  const context = await browser.newContext({
    viewport: { width: 1280, height: 900 },
    acceptDownloads: true,
    locale: "zh-CN",
  });
  const page = await context.newPage();
  const diagnostics = attachDiagnostics(page);
  return { browser, context, page, diagnostics };
}

async function gotoApp(page, timeout = 30000) {
  await page.goto(cfg.webUrl, { waitUntil: "load", timeout });
}

async function waitForMap(page, timeout = 20000) {
  const canvas = page.locator('[data-testid="map-canvas"]');
  await canvas.waitFor({ state: "visible", timeout });
  await page.waitForFunction(
    () => {
      const element = document.querySelector('[data-testid="map-canvas"]');
      return Boolean(element && element.classList.contains("leaflet-container"));
    },
    null,
    { timeout },
  );
}

async function shot(page, name, fullPage = true) {
  ensureOut();
  const file = path.join(cfg.out, `${name}.png`);
  await page.screenshot({ path: file, fullPage });
  return file;
}

// ---------- 地图 ----------

async function routeCount(page) {
  return page.evaluate(() => {
    const label = document.querySelector('[data-testid="route-count"]');
    if (label) {
      const match = (label.textContent || "").match(/(\d+)\s*点/);
      if (match) return Number.parseInt(match[1], 10);
    }
    try {
      const raw = window.RunstMap && window.RunstMap.getRoute && window.RunstMap.getRoute();
      if (!raw) return -1;
      return JSON.parse(raw).length;
    } catch {
      return -1;
    }
  });
}

async function waitRouteCount(page, expected, timeout = 10000) {
  const started = Date.now();
  let last = -1;
  while (Date.now() - started < timeout) {
    last = await routeCount(page);
    if (last === expected) return last;
    await sleep(120);
  }
  return last;
}

async function routePoints(page) {
  return page.evaluate(() => {
    try {
      const raw = window.RunstMap && window.RunstMap.getRoute && window.RunstMap.getRoute();
      if (!raw) return [];
      const points = JSON.parse(raw);
      return Array.isArray(points) ? points : [];
    } catch {
      return [];
    }
  });
}

async function playbackCount(page) {
  return page.evaluate(() => {
    const danger = document.querySelectorAll(
      '.leaflet-overlay-pane path[stroke="#ffffff"][fill="#e5484d"]',
    ).length;
    if (danger) return danger;
    return document.querySelectorAll('.leaflet-overlay-pane path[stroke="#ffffff"]').length;
  });
}

async function ensureEditMode(page, enabled = true) {
  const button = page.locator('[data-testid="map-edit"]');
  await button.waitFor({ state: "visible", timeout: 10000 });
  const label = (await button.innerText()).trim();
  const currentlyEditing = label.includes("Done editing");
  if (currentlyEditing !== enabled) {
    await button.click();
    await page.waitForFunction(
      (wantEditing) => {
        const element = document.querySelector('[data-testid="map-edit"]');
        if (!element) return false;
        const text = (element.textContent || "").trim();
        return wantEditing ? text.includes("Done editing") : text.includes("Edit route");
      },
      enabled,
      { timeout: 5000 },
    );
  }
  return enabled;
}

async function clearRoute(page) {
  const button = page.locator('[data-testid="map-clear"]');
  if (await button.isEnabled().catch(() => false)) {
    await button.click();
  }
  return waitRouteCount(page, 0, 10000);
}

async function clickMap(page, fx, fy) {
  const map = page.locator('[data-testid="map-canvas"]');
  await map.scrollIntoViewIfNeeded();
  const box = await map.boundingBox();
  if (!box) throw new Error("地图容器无 boundingBox");
  await page.mouse.click(box.x + box.width * fx, box.y + box.height * fy);
  await page.waitForTimeout(350);
}

async function addPoints(page, fractions) {
  for (const [fx, fy] of fractions) {
    await clickMap(page, fx, fy);
  }
  return waitRouteCount(page, fractions.length, 10000);
}

async function dragFirstMarker(page, dx = 70, dy = 45) {
  const marker = page.locator(".runst-route-dot").first();
  const box = await marker.boundingBox();
  if (!box) throw new Error("未找到可拖拽的 .runst-route-dot");
  const cx = box.x + box.width / 2;
  const cy = box.y + box.height / 2;
  await page.mouse.move(cx, cy);
  await page.mouse.down();
  await page.mouse.move(cx + dx * 0.4, cy + dy * 0.4, { steps: 5 });
  await page.mouse.move(cx + dx, cy + dy, { steps: 8 });
  await page.mouse.up();
  await page.waitForTimeout(600);
}

async function mapPaneSignature(page) {
  return page.evaluate(() => {
    const pane = document.querySelector(".leaflet-map-pane");
    const map = document.querySelector('[data-testid="map-canvas"]');
    return {
      pane: pane ? pane.getAttribute("style") : null,
      transform: map ? getComputedStyle(map).transform : null,
    };
  });
}

// ---------- 会话 ----------

function sessionTile(page, key) {
  return page.locator(`[data-testid="session-tile"][data-key="${cssString(key)}"]`);
}

function sessionDetail(page, key) {
  return page.locator(`[data-testid="session-detail"][data-key="${cssString(key)}"]`);
}

function cssString(value) {
  return String(value).replace(/\\/g, "\\\\").replace(/"/g, '\\"');
}

async function selectSession(page, key) {
  const detail = sessionDetail(page, key);
  if ((await detail.count()) === 0) {
    const tile = sessionTile(page, key);
    await tile.waitFor({ state: "visible", timeout: 10000 });
    await tile.click();
  }
  await detail.waitFor({ state: "visible", timeout: 10000 });
  return detail;
}

async function selectedSessionKeys(page) {
  return page.$$eval('[data-testid="session-tile"].selected', (nodes) =>
    nodes.map((node) => node.getAttribute("data-key")),
  );
}

// ---------- 登记表 ----------

async function openRegistry(page) {
  await page.locator('[data-testid="open-registry"]').click();
  const overlay = page.locator('[data-testid="registry-overlay"]');
  await overlay.waitFor({ state: "visible", timeout: 10000 });
  await page.locator(".reg-table").waitFor({ state: "visible", timeout: 10000 });
  return overlay;
}

async function closeRegistry(page) {
  const overlay = page.locator('[data-testid="registry-overlay"]');
  if ((await overlay.count()) === 0) return;
  await page.locator('[data-testid="close-registry"]').click();
  await overlay.waitFor({ state: "hidden", timeout: 5000 });
}

function registryRow(page, alias) {
  return page.locator(".reg-table tbody tr").filter({ hasText: alias }).first();
}

async function registryColumnIndex(page, columnName) {
  const headers = await page.locator(".reg-table thead th").allInnerTexts();
  return headers.findIndex((header) => header.trim() === columnName);
}

function registryCell(row, index) {
  return row.locator("td").nth(index);
}

async function cellValue(cell) {
  const input = cell.locator("input, select").first();
  if ((await input.count()) > 0) {
    try {
      return await input.inputValue();
    } catch {
      // select 或隐藏控件时回落到文本。
    }
  }
  return (await cell.innerText()).trim();
}

async function waitRegistry(serial, predicate, timeout = 15000) {
  const started = Date.now();
  let entry = null;
  while (Date.now() - started < timeout) {
    try {
      const registry = await getRegistry();
      entry = registryEntry(registry, serial);
      if (entry && predicate(entry)) return entry;
    } catch {
      // 轮询期间 registry 短暂失败不致命。
    }
    await sleep(350);
  }
  return entry;
}

// ---------- 日志 / 清理 / 设备探针 ----------

function startPipelineStepRecorder(page) {
  return page.evaluate(() => {
    window.__runstPipelineSteps = [];
    window.__runstPipelineObserver &&
      window.__runstPipelineObserver.disconnect();
    const capture = () => {
      const items = [...document.querySelectorAll(".pipeline-steps li")]
        .map((node) => (node.innerText || "").trim())
        .filter(Boolean);
      if (items.length) window.__runstPipelineSteps = items;
    };
    capture();
    const observer = new MutationObserver(capture);
    observer.observe(document.body, {
      childList: true,
      subtree: true,
      characterData: true,
    });
    window.__runstPipelineObserver = observer;
  });
}

function readPipelineStepRecorder(page) {
  return page.evaluate(() => {
    if (window.__runstPipelineObserver) {
      window.__runstPipelineObserver.disconnect();
      window.__runstPipelineObserver = null;
    }
    return window.__runstPipelineSteps || [];
  });
}

async function cleanupSessions() {
  const report = { sessions_before: [], actions: [], sessions_after: null };
  let fleet = null;
  try {
    fleet = await getFleet();
  } catch (error) {
    report.error = `无法读取 /api/fleet: ${error.message}`;
    return report;
  }
  report.sessions_before = (fleet.sessions || []).map((session) => ({
    key: session.key,
    state: session.status && session.status.state,
  }));

  for (const session of fleet.sessions || []) {
    const key = session.key;
    try {
      const stop = await post(
        `/api/fleet/${encodeURIComponent(key)}/stop-pipeline`,
        { confirm: true },
        180000,
      );
      report.actions.push({
        key,
        action: "stop-pipeline",
        status: stop.status,
        ok: stop.ok,
        body: stop.json || short(stop.text, 300),
      });
    } catch (error) {
      report.actions.push({
        key,
        action: "stop-pipeline",
        error: error.message,
      });
    }
    try {
      const disconnect = await post(
        `/api/fleet/${encodeURIComponent(key)}/disconnect`,
        {},
        30000,
      );
      report.actions.push({
        key,
        action: "disconnect",
        status: disconnect.status,
        ok: disconnect.ok,
        body: disconnect.json || short(disconnect.text, 300),
      });
    } catch (error) {
      report.actions.push({ key, action: "disconnect", error: error.message });
    }
  }

  for (let attempt = 0; attempt < 40; attempt += 1) {
    try {
      const after = await getFleet();
      report.sessions_after = (after.sessions || []).map((session) => session.key);
      if (report.sessions_after.length === 0) break;
    } catch {
      // 等后端恢复。
    }
    await sleep(500);
  }
  return report;
}

function readDeviceProbe() {
  const file = process.env.RUNST_DEVICE_PROBE_FILE;
  const inline = process.env.RUNST_DEVICE_PROBE_JSON;
  let raw = null;
  if (file) {
    if (!fs.existsSync(file)) {
      return { available: false, reason: `RUNST_DEVICE_PROBE_FILE 不存在: ${file}` };
    }
    try {
      raw = JSON.parse(fs.readFileSync(file, "utf8"));
    } catch (error) {
      return { available: false, reason: `设备探针 JSON 解析失败: ${error.message}` };
    }
  } else if (inline) {
    try {
      raw = JSON.parse(inline);
    } catch (error) {
      return { available: false, reason: `RUNST_DEVICE_PROBE_JSON 解析失败: ${error.message}` };
    }
  } else {
    return {
      available: false,
      reason:
        "未提供设备探针（用 REA MCP read_adb_setting 读 global jrgps_feed/jrpos 后写入 RUNST_DEVICE_PROBE_FILE）",
    };
  }

  const source = raw && raw.settings ? raw.settings : raw || {};
  const feed =
    source.jrgps_feed !== undefined
      ? source.jrgps_feed
      : source.feed !== undefined
        ? source.feed
        : raw.jrgps_feed;
  const position =
    source.jrpos !== undefined ? source.jrpos : raw.jrpos !== undefined ? raw.jrpos : null;
  return {
    available: true,
    jrgps_feed: feed === undefined ? null : feed,
    jrpos: position,
    raw,
  };
}

function deviceProbePass(probe) {
  if (!probe || !probe.available) return false;
  const feed = String(probe.jrgps_feed ?? "").trim();
  const position = probe.jrpos;
  const positionText = position === null || position === undefined ? "null" : String(position).trim();
  return feed === "0" && (positionText === "" || positionText.toLowerCase() === "null");
}

async function waitForDeviceProbe(timeout = numberEnv("RUNST_DEVICE_PROBE_WAIT_MS", 15000)) {
  let probe = readDeviceProbe();
  if (probe.available || !process.env.RUNST_DEVICE_PROBE_FILE) return probe;
  const started = Date.now();
  while (!probe.available && Date.now() - started < timeout) {
    await sleep(300);
    probe = readDeviceProbe();
  }
  return probe;
}

// ---------- 结果 ----------

function writeResults(results) {
  ensureOut();
  const file = path.join(cfg.out, "results.json");
  const temp = `${file}.tmp`;
  fs.writeFileSync(temp, `${JSON.stringify(results, null, 2)}\n`, "utf8");
  fs.renameSync(temp, file);
  return file;
}

module.exports = {
  cfg,
  SCREENSHOT_NAMES,
  ensureOut,
  sleep,
  short,
  api,
  post,
  getFleet,
  getRegistry,
  health,
  findSession,
  registryEntries,
  registryEntry,
  defaultAlias,
  waitSession,
  waitSessionState,
  launch,
  gotoApp,
  waitForMap,
  shot,
  routeCount,
  waitRouteCount,
  routePoints,
  playbackCount,
  ensureEditMode,
  clearRoute,
  clickMap,
  addPoints,
  dragFirstMarker,
  mapPaneSignature,
  sessionTile,
  sessionDetail,
  selectSession,
  selectedSessionKeys,
  openRegistry,
  closeRegistry,
  registryRow,
  registryColumnIndex,
  registryCell,
  cellValue,
  waitRegistry,
  startPipelineStepRecorder,
  readPipelineStepRecorder,
  cleanupSessions,
  readDeviceProbe,
  waitForDeviceProbe,
  deviceProbePass,
  writeResults,
};
