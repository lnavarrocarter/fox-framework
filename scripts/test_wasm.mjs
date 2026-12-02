import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { readFile, writeFile, mkdtemp, rm } from "node:fs/promises";
import { createServer } from "node:http";
import { resolve, relative, sep, extname } from "node:path";
import { setTimeout as delay } from "node:timers/promises";

const root = resolve(import.meta.dirname, "../target/wasm-demo");
const native = JSON.parse(await readFile(resolve(root, "native.json"), "utf8"));
const nativeComposition = JSON.parse(await readFile(resolve(root, "native-composition.json"), "utf8"));
const initial = JSON.parse(await readFile(resolve(root, "data.json"), "utf8"));
assert.equal(native.ok, true);
const requests = [];
let templateFailures = 0;
const mime = { ".wasm": "application/wasm", ".js": "text/javascript", ".html": "text/html", ".css": "text/css", ".json": "application/json" };
const server = createServer(async (req, res) => {
  requests.push({ method: req.method, url: req.url });
  if (req.method !== "GET") { res.writeHead(405).end(); return; }
  if (req.url === "/page.fox" && templateFailures > 0) {
    templateFailures -= 1;
    res.writeHead(503).end();
    return;
  }
  const path = resolve(root, "." + decodeURIComponent(new URL(req.url, "http://localhost").pathname));
  const name = relative(root, path);
  if (name === ".." || name.startsWith(".." + sep)) { res.writeHead(403).end(); return; }
  const file = path === root ? resolve(root, "index.html") : path;
  try {
    const bytes = await readFile(file);
    res.writeHead(200, { "Content-Type": mime[extname(file)] ?? "text/plain", "Cache-Control": "no-store" }).end(bytes);
  } catch (error) {
    if (error.code !== "ENOENT") console.error(error);
    res.writeHead(error.code === "ENOENT" ? 404 : 500).end();
  }
});
server.listen(0, "127.0.0.1");
await once(server, "listening");
const origin = `http://127.0.0.1:${server.address().port}`;
const profile = await mkdtemp(resolve(root, "fox-wasm-browser-"));
const browser = spawn(process.env.CHROME_BIN ?? "chromium", [
  "--headless", "--disable-gpu", "--disable-dev-shm-usage", "--no-first-run",
  "--no-default-browser-check", "--disable-background-networking",
  "--remote-debugging-address=127.0.0.1", "--remote-debugging-port=0",
  `--user-data-dir=${profile}`, ...(process.env.GITHUB_ACTIONS ? ["--no-sandbox"] : []),
  "about:blank",
], { stdio: ["ignore", "ignore", "pipe"] });
const spawned = once(browser, "spawn");
const browserClosed = new Promise((resolve) => browser.once("close", resolve));
let browserLog = "";
let socket;
browser.stderr.on("data", (chunk) => { browserLog = (browserLog + chunk).slice(-12000); });

try {
  await spawned;
  let port;
  for (let attempt = 0; attempt < 100; attempt += 1) {
    try { port = (await readFile(resolve(profile, "DevToolsActivePort"), "utf8")).split("\n")[0]; break; }
    catch (error) { if (error.code !== "ENOENT") throw error; }
    if (browser.exitCode !== null) throw new Error("Chromium exited before DevTools was ready");
    await delay(100);
  }
  assert.ok(port, "Chromium DevTools must become ready");
  const targets = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json();
  socket = new WebSocket(targets.find((target) => target.type === "page").webSocketDebuggerUrl);
  await once(socket, "open");
  let sequence = 0;
  const pending = new Map();
  const events = new Map();
  socket.addEventListener("message", ({ data }) => {
    const message = JSON.parse(data);
    if (message.id) {
      const request = pending.get(message.id);
      if (!request) return;
      pending.delete(message.id);
      clearTimeout(request.timer);
      if (message.error) request.reject(new Error(JSON.stringify(message.error)));
      else request.resolve(message.result);
    } else {
      events.get(message.method)?.();
    }
  });
  function call(method, params = {}) {
    return new Promise((resolve, reject) => {
      const id = ++sequence;
      const timer = setTimeout(() => { pending.delete(id); reject(new Error(`CDP timeout: ${method}`)); }, 15000);
      pending.set(id, { resolve, reject, timer });
      socket.send(JSON.stringify({ id, method, params }));
    });
  }
  async function evaluate(expression) {
    const result = await call("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true });
    if (result.exceptionDetails) throw new Error(JSON.stringify(result.exceptionDetails));
    return result.result.value;
  }
  async function navigate(path) {
    const loaded = new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error("Page load timeout")), 15000);
      events.set("Page.loadEventFired", () => { clearTimeout(timer); events.delete("Page.loadEventFired"); resolve(); });
    });
    await call("Page.navigate", { url: origin + path });
    await loaded;
  }
  async function state(expected) {
    const actual = await evaluate(`new Promise((resolve, reject) => {
      const started = Date.now();
      const timer = setInterval(() => {
        const state = document.body.dataset.state;
        if (state === "ready" || state === "error") { clearInterval(timer); resolve(state); }
        else if (Date.now() - started > 12000) { clearInterval(timer); reject(new Error("Render timeout")); }
      }, 20);
    })`);
    assert.equal(actual, expected, await evaluate('document.querySelector("#diagnostic").textContent'));
  }
  async function render(data, expected) {
    await evaluate(`document.querySelector("#data").value = ${JSON.stringify(data)}; document.querySelector("#render").click();`);
    await state(expected);
  }
  async function screenshot(name, captureBeyondViewport = true) {
    const result = await call("Page.captureScreenshot", { captureBeyondViewport });
    await writeFile(resolve(root, name), Buffer.from(result.data, "base64"));
  }
  await call("Runtime.enable");
  await call("Page.enable");
  await call("Emulation.setDeviceMetricsOverride", { width: 1280, height: 900, deviceScaleFactor: 1, mobile: false });
  await navigate("/");
  await state("ready");
  const wasmComposition = await evaluate(`(async () => {
    const module = await import("/pkg/fox_wasm_demo.js");
    await module.default();
    return JSON.parse(module.composition_proof());
  })()`);
  assert.deepEqual(wasmComposition, nativeComposition, "identical native/real-WASM bundle fixtures, diagnostics, limits and recovery");
  const compositionCases = Object.fromEntries(wasmComposition.cases.map((item) => [item.case, item]));
  assert.equal(compositionCases["ordered-slots-scopes"].result.ok, true);
  assert.equal(compositionCases["empty-array"].result.ok, true);
  assert.deepEqual(compositionCases.recovery.result, compositionCases["ordered-slots-scopes"].result);
  for (const name of ["type-error", "child-url-error", "invalid-json", "aggregate-output", "aggregate-work", "cancelled"]) {
    assert.equal(compositionCases[name].result.ok, false, name);
    assert.equal(Object.hasOwn(compositionCases[name].result, "html"), false, name);
  }
  assert.equal(compositionCases["unused-cycle"].compileDiagnostic.diagnostic.code, "module_cycle");
  assert.equal(compositionCases["skipped-type-error"].compileDiagnostic.diagnostic.code, "result_type_mismatch");
  assert.equal(await evaluate('document.querySelector("#html").textContent'), native.html, "native/WASM byte-for-byte HTML parity");
  assert.ok(await evaluate('document.querySelector("#source").textContent.includes("Input::title")'), "real .fox source loaded");
  assert.ok(await evaluate('JSON.parse(document.querySelector("#contract").textContent).contentSchema'), "real engine contract exported");
  assert.equal(await evaluate('document.querySelector("#preview").getAttribute("sandbox")'), "");
  await delay(200);
  await screenshot("proof-desktop.png");
  await render(JSON.stringify({ ...initial, title: '<img src=x onerror="alert(1)"> & Fox', features: [] }), "ready");
  const escaped = await evaluate('document.querySelector("#html").textContent');
  assert.ok(escaped.includes("&lt;img"));
  assert.ok(escaped.includes("Más contenido próximamente"));
  for (const [input, code] of [
    ["{", "invalid_json"],
    [JSON.stringify({ ...initial, title: 42 }), "type_mismatch"],
    [" ".repeat(1048577), "resource_limit"],
  ]) {
    await render(input, "error");
    assert.equal(await evaluate('JSON.parse(document.querySelector("#diagnostic").textContent).code'), code);
    assert.equal(await evaluate('document.querySelector("#html").textContent'), "");
    assert.equal(await evaluate('document.querySelector("#preview").hidden'), true);
  }
  await render(JSON.stringify(initial), "ready");
  assert.equal(await evaluate('document.querySelector("#html").textContent'), native.html, "recovery uses an independent render budget");
  await evaluate('document.querySelector("#render").click(); document.querySelector("#cancel").click();');
  await state("error");
  assert.equal(await evaluate('JSON.parse(document.querySelector("#diagnostic").textContent).code'), "host_cancelled");
  templateFailures = 1;
  await render(JSON.stringify(initial), "error");
  assert.equal(await evaluate('JSON.parse(document.querySelector("#diagnostic").textContent).code'), "wasm_host_failure");
  await render(JSON.stringify(initial), "ready");
  assert.equal(await evaluate('document.querySelector("#html").textContent'), native.html, "cancelled Worker and failed template fetch can recover");

  await call("Emulation.setDeviceMetricsOverride", { width: 390, height: 844, deviceScaleFactor: 1, mobile: true });
  assert.equal(await evaluate("document.documentElement.scrollWidth <= innerWidth"), true, "mobile shell must not overflow horizontally");
  await evaluate('document.querySelector("#preview").scrollIntoView();');
  await delay(200);
  await screenshot("proof-mobile-app.png", false);
  await navigate("/native.html");
  assert.equal(await evaluate("document.documentElement.scrollWidth <= innerWidth"), true, "byte-identical output must fit mobile viewport");
  assert.equal(await evaluate("document.querySelector('h1').textContent"), initial.title);
  assert.equal(await evaluate("document.querySelector('h1 + p').textContent"), initial.description, "UTF-8 output must survive HTML loading");
  await screenshot("proof-mobile-output.png");
  assert.ok(requests.some(({ url }) => url.endsWith(".wasm")), "browser loaded the WASM binary");
  assert.ok(requests.some(({ url }) => url === "/page.fox"), "Worker loaded real template source");
  assert.ok(requests.some(({ url }) => url === "/preview.css"), "sandbox preview loaded its stylesheet");
  assert.ok(requests.every(({ method }) => method === "GET"), "no server rendering/API requests");
} catch (error) {
  console.error(browserLog);
  throw error;
} finally {
  socket?.close();
  if (browser.pid && browser.exitCode === null && browser.signalCode === null) {
    browser.kill("SIGTERM");
  }
  await browserClosed;
  server.closeAllConnections();
  await new Promise((resolve) => server.close(resolve));
  // Chromium helpers may finish profile writes after the main process exits.
  await rm(profile, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
}
console.log("PASS: native/WASM document and bundle parity, lexical slots, ordered/empty loops, skipped-branch types, cycles, shared limits/cancellation/recovery; existing live Worker, sandbox and 390px layout.");
