import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { resolve } from "node:path";
import { connectBrowserPage } from "./wasm_browser.mjs";

const root = resolve(import.meta.dirname, "../target/mobile-acceptance");
const profile = await mkdtemp(resolve(root, "browser-smoke-"));
// The server verifies all public bytes before binding; never serve the checkout.
const server = spawn("python3", [resolve(root, "serve.py"), "--directory", root, "--port", "0"], {
  stdio: ["ignore", "pipe", "pipe"],
});
let browser;
let socket;
let browserClosed;
let log = "";
let serverLog = "";
server.stderr.on("data", (chunk) => { serverLog = (serverLog + chunk).slice(-2000); });
const serverClosed = once(server, "close");
try {
  const port = await new Promise((resolve, reject) => {
    let output = "";
    const timer = setTimeout(() => reject(new Error("Artifact server startup deadline")), 10000);
    server.stdout.on("data", (chunk) => {
      output += chunk;
      const match = output.match(/port (\d+)\./);
      if (match) { clearTimeout(timer); resolve(Number(match[1])); }
    });
    server.once("exit", () => { clearTimeout(timer); reject(new Error(`Artifact server exited: ${serverLog}`)); });
    server.once("error", (error) => { clearTimeout(timer); reject(error); });
  });
  const origin = `http://127.0.0.1:${port}`;
  assert.equal((await fetch(origin, { signal: AbortSignal.timeout(2000) })).status, 200);
  for (const name of ["/serve.py", "/Cargo.toml", "/pkg/", "/private.json"]) {
    assert.equal((await fetch(origin + name, { signal: AbortSignal.timeout(2000) })).status, 404);
  }
  browser = spawn(process.env.CHROME_BIN ?? "chromium", [
    "--headless", "--disable-gpu", "--disable-dev-shm-usage", "--no-first-run",
    "--no-default-browser-check", "--disable-background-networking",
    "--remote-debugging-address=127.0.0.1", "--remote-debugging-port=0",
    `--user-data-dir=${profile}`, ...(process.env.GITHUB_ACTIONS ? ["--no-sandbox"] : []),
    "about:blank",
  ], { stdio: ["ignore", "ignore", "pipe"] });
  browserClosed = once(browser, "close");
  browser.stderr.on("data", (chunk) => { log = (log + chunk).slice(-8000); });
  socket = await connectBrowserPage(browser, profile, { browserLog: () => log });
  let sequence = 1;
  const pending = new Map();
  socket.addEventListener("message", ({ data }) => {
    const reply = JSON.parse(data);
    const request = pending.get(reply.id);
    if (!request) return;
    pending.delete(reply.id);
    clearTimeout(request.timer);
    if (reply.error) request.reject(new Error("CDP request failed"));
    else request.resolve(reply.result);
  });
  function call(method, params = {}) {
    return new Promise((resolve, reject) => {
      const id = ++sequence;
      const timer = setTimeout(() => { pending.delete(id); reject(new Error(`CDP timeout: ${method}`)); }, 60000);
      pending.set(id, { resolve, reject, timer });
      socket.send(JSON.stringify({ id, method, params }));
    });
  }
  async function evaluate(expression) {
    const reply = await call("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true });
    if (reply.exceptionDetails) throw new Error(JSON.stringify(reply.exceptionDetails));
    return reply.result.value;
  }
  async function navigate(url) {
    let timer;
    let listener;
    const loaded = new Promise((resolve, reject) => {
      listener = ({ data }) => {
        if (JSON.parse(data).method === "Page.loadEventFired") resolve();
      };
      socket.addEventListener("message", listener);
      timer = setTimeout(() => reject(new Error("Page load deadline")), 15000);
    });
    try {
      await call("Page.navigate", { url });
      await loaded;
    } finally {
      clearTimeout(timer);
      socket.removeEventListener("message", listener);
    }
  }
  await call("Page.enable");
  await call("Runtime.enable");
  await navigate(origin);
  await evaluate(`new Promise((resolve, reject) => {
    const start = Date.now();
    const timer = setInterval(() => {
      if (globalThis.foxMobile) { clearInterval(timer); resolve(); }
      else if (Date.now() - start > 10000) { clearInterval(timer); reject(new Error("Harness startup timeout")); }
    }, 20);
  })`);
  const manifest = JSON.parse(await readFile(resolve(root, "manifest.json"), "utf8"));
  await evaluate(`(async () => {
    const RealWorker = globalThis.Worker;
    globalThis.Worker = class { constructor() { throw new Error("injected startup failure"); } };
    try { await foxMobile.run(); } finally { globalThis.Worker = RealWorker; }
  })()`);
  const failed = await evaluate("foxMobile.snapshot()");
  assert.equal(failed.automatedStatus, "fail");
  assert.equal(failed.acceptanceGate, "pending-owner-review");
  assert.ok(failed.checks.some((check) => check.status === "fail"));
  for (const [width, height] of [[1280, 900], [390, 844], [844, 390]]) {
    await call("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: 1, mobile: false });
    await evaluate("foxMobile.run()");
    const report = await evaluate("foxMobile.snapshot()");
    assert.equal(report.automatedStatus, "pass", JSON.stringify(report.checks));
    assert.equal(report.artifactId, manifest.artifactId);
    assert.equal(report.sourceSha256, manifest.sourceSha256);
    assert.equal(report.sourceCommit, manifest.sourceProvenance.sourceCommit);
    assert.equal(report.sourceState, manifest.sourceProvenance.sourceState);
    assert.equal(report.browserAssetVerification, "verified-against-loaded-manifest-not-authenticity");
    assert.equal(report.acceptanceGate, "pending-owner-review");
    assert.equal(report.operatorAttestation.declaredDevice, "unattested");
    assert.equal(report.operatorAttestation.physicalDevice, false);
    assert.equal(report.operatorAttestation.touchInteraction, false);
    assert.equal(report.operatorAttestation.softwareKeyboard, false);
    assert.equal(report.operatorAttestation.portraitLandscape, false);
    assert.equal(report.operatorAttestation.publicTextRendered, false);
    assert.ok(report.checks.every((check) => check.status === "pass"));
  }
  // Simulate ordinary LAN HTTP capability: startup must not require SubtleCrypto.
  await evaluate("Object.defineProperty(globalThis, 'crypto', { value: {}, configurable: true }); foxMobile.run()");
  const insecure = await evaluate("foxMobile.snapshot()");
  assert.equal(insecure.automatedStatus, "pass");
  assert.equal(insecure.browserAssetVerification, "unavailable-no-subtlecrypto");
  await evaluate(`document.getElementById("touch").value = "Fox é 🦊";
    document.getElementById("os").value = "private-device-name";
    document.getElementById("browser").value = "130.0";
    document.getElementById("touch-render").click()`);
  await evaluate(`new Promise((resolve, reject) => {
    const start = Date.now();
    const timer = setInterval(() => {
      if (foxMobile.snapshot().operatorAttestation.publicTextRendered) { clearInterval(timer); resolve(); }
      else if (Date.now() - start > 15000) { clearInterval(timer); reject(new Error("Public render timeout")); }
    }, 20);
  })`);
  const finalReport = await evaluate("foxMobile.snapshot()");
  assert.equal(finalReport.operatorAttestation.osVersion, null);
  assert.equal(finalReport.operatorAttestation.browserVersion, "130.0");
  assert.equal(finalReport.operatorAttestation.physicalDevice, false);
  assert.ok(!JSON.stringify(finalReport).includes("private-device-name"));
  for (const key of ["userAgent", "deviceId", "ip", "html", "content", "source"]) {
    assert.equal(Object.hasOwn(finalReport, key), false, key);
  }
  await navigate(origin + "/output.html");
  for (const [width, height] of [[390, 844], [844, 390]]) {
    await call("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: 1, mobile: false });
    assert.equal(await evaluate("document.documentElement.scrollWidth <= innerWidth"), true);
    assert.equal(await evaluate("document.querySelector('h1').textContent"), "Fox público <&> 🦊 日本語 café");
  }
  // This is explicitly desktop harness evidence, not an operator phone report.
  await writeFile(resolve(root, "../mobile-desktop-smoke.json"),
    JSON.stringify({ evidenceKind: "desktop-harness-only", report: finalReport }, null, 2));
  console.log("PASS: real Rust Worker/native parity, contract, errors/limits/recovery, cancellation/recreation, failed-start recovery, desktop/390px/landscape shell/output; no-SubtleCrypto path; operator declarations remain separate. Physical acceptance PENDING.");
} finally {
  socket?.close();
  if (browser?.pid && browser.exitCode === null && browser.signalCode === null) browser.kill("SIGTERM");
  if (browserClosed) await browserClosed;
  if (server.pid && server.exitCode === null && server.signalCode === null) server.kill("SIGTERM");
  await serverClosed;
  await rm(profile, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
}
