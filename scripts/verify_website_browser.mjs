import { spawn } from "node:child_process";
import { connectBrowserPage } from "./wasm_browser.mjs";

let input = "";
for await (const chunk of process.stdin) input += chunk;
const { executable, profile, origin, routes, mobile } = JSON.parse(input);
const browser = spawn(executable, [
  "--headless", "--no-sandbox", "--disable-gpu", "--disable-dev-shm-usage",
  "--disable-background-networking", "--disable-extensions", "--no-first-run",
  "--no-default-browser-check", "--no-proxy-server",
  "--remote-debugging-address=127.0.0.1", "--remote-debugging-port=0",
  `--user-data-dir=${profile}`, "about:blank",
], { stdio: ["ignore", "ignore", "pipe"] });
const closed = new Promise((resolve) => browser.once("close", resolve));
let log = "";
browser.stderr.on("data", (chunk) => { log = (log + chunk).slice(-2000); });
let deadline;
let socket;
const pending = new Map();
let sequence = 0;
let loaded;

try {
  socket = await connectBrowserPage(browser, profile, { browserLog: () => log });
  deadline = setTimeout(() => browser.kill("SIGKILL"), 75000);
  socket.addEventListener("message", ({ data }) => {
    const message = JSON.parse(data);
    if (message.id) {
      const request = pending.get(message.id);
      if (!request) return;
      pending.delete(message.id);
      clearTimeout(request.timer);
      if (message.error) request.reject(new Error(JSON.stringify(message.error)));
      else request.resolve(message.result);
    } else if (message.method === "Page.loadEventFired") {
      loaded?.();
    }
  });
  function call(method, params = {}) {
    return new Promise((resolve, reject) => {
      const id = ++sequence;
      const timer = setTimeout(() => {
        pending.delete(id);
        reject(new Error(`Chromium protocol timeout: ${method}; ${log}`));
      }, 15000);
      pending.set(id, { resolve, reject, timer });
      socket.send(JSON.stringify({ id, method, params }));
    });
  }
  await call("Page.enable");
  await call("DOM.enable");
  await call("CSS.enable");
  await call("Emulation.setScriptExecutionDisabled", { value: true });
  async function inspect(root, selector, box = false) {
    const { nodeId } = await call("DOM.querySelector", { nodeId: root.nodeId, selector });
    if (!nodeId) return null;
    const { computedStyle } = await call("CSS.getComputedStyleForNode", { nodeId });
    const styles = Object.fromEntries(computedStyle.map(({ name, value }) => [name, value]));
    const result = {
      display: styles.display, visibility: styles.visibility, opacity: styles.opacity,
      font_size: styles["font-size"], overflow_x: styles["overflow-x"],
      overflow_y: styles["overflow-y"],
    };
    if (box && styles.display !== "none") {
      const { model } = await call("DOM.getBoxModel", { nodeId });
      result.left = Math.min(...model.border.filter((_, index) => index % 2 === 0));
      result.right = Math.max(...model.border.filter((_, index) => index % 2 === 0));
      result.content_width = Math.max(...model.content.filter((_, index) => index % 2 === 0))
        - Math.min(...model.content.filter((_, index) => index % 2 === 0));
    }
    return result;
  }
  async function read(route, measure = false) {
    let timer;
    const loading = new Promise((resolve, reject) => {
      timer = setTimeout(() => reject(new Error(`Page load timeout: ${route}`)), 15000);
      loaded = resolve;
    });
    try {
      const navigation = await call("Page.navigate", { url: origin + route });
      if (navigation.errorText) throw new Error(navigation.errorText);
      await loading;
    } finally {
      clearTimeout(timer);
      loaded = undefined;
    }
    const { root } = await call("DOM.getDocument", { depth: 1 });
    const html = root.children.find((node) => node.nodeName === "HTML");
    if (!html) throw new Error(`${route}: browser document has no HTML element`);
    const { outerHTML } = await call("DOM.getOuterHTML", { nodeId: html.nodeId });
    const document = { route, html: outerHTML };
    if (measure) {
      const { cssLayoutViewport, cssVisualViewport, cssContentSize } = await call("Page.getLayoutMetrics");
      document.layout = {
        viewport_width: cssLayoutViewport.clientWidth,
        viewport_height: cssLayoutViewport.clientHeight,
        visual_width: cssVisualViewport.clientWidth,
        visual_scale: cssVisualViewport.scale,
        content_width: cssContentSize.width, content_height: cssContentSize.height,
        root: await inspect(root, "html"),
        body: await inspect(root, "body"),
        main: await inspect(root, "main#main-content", true),
        paragraph: await inspect(root, "main p"),
        heading: await inspect(root, "main h1"),
        code: await inspect(root, "main pre code"),
        pre: await inspect(root, "main pre"),
      };
    }
    return document;
  }
  await call("Emulation.setDeviceMetricsOverride", {
    width: 1280, height: 900, deviceScaleFactor: 1, mobile: false,
  });
  const documents = [];
  for (const route of routes) documents.push(await read(route));
  await call("Emulation.setDeviceMetricsOverride", {
    width: mobile.width, height: mobile.height, deviceScaleFactor: 1, mobile: true,
    screenWidth: mobile.width, screenHeight: mobile.height,
  });
  await call("Emulation.setTouchEmulationEnabled", { enabled: true, maxTouchPoints: 1 });
  const mobileDocuments = [];
  for (const route of mobile.routes) mobileDocuments.push(await read(route, true));
  process.stdout.write(JSON.stringify({ documents, mobileDocuments }));
} finally {
  clearTimeout(deadline);
  for (const request of pending.values()) clearTimeout(request.timer);
  socket?.close();
  if (browser.exitCode === null) browser.kill("SIGTERM");
  const force = setTimeout(() => browser.kill("SIGKILL"), 5000);
  await closed;
  clearTimeout(force);
}
