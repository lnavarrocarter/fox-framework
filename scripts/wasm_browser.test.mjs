import assert from "node:assert/strict";
import { EventEmitter } from "node:events";
import test from "node:test";
import { connectBrowserPage } from "./wasm_browser.mjs";

function browser() {
  return Object.assign(new EventEmitter(), { exitCode: null, signalCode: null });
}

function socketClass(respond = true) {
  return class Socket extends EventTarget {
    static instances = [];
    constructor(url) {
      super();
      this.url = url;
      this.closed = false;
      this.probes = [];
      Socket.instances.push(this);
      queueMicrotask(() => this.dispatchEvent(new Event("open")));
    }
    send(message) {
      const request = JSON.parse(message);
      this.probes.push(request.method);
      if (respond) {
        queueMicrotask(() => this.dispatchEvent(new MessageEvent("message", {
          data: JSON.stringify({ id: request.id, result: { protocolVersion: "1.3", product: "Chrome/test" } }),
        })));
      }
    }
    close() {
      this.closed = true;
      queueMicrotask(() => this.dispatchEvent(new Event("close")));
    }
  };
}

const port = async () => "9222\n/devtools/browser/test\n";
const discovery = async (url) => ({
  ok: true,
  json: async () => url.endsWith("/json/version")
    ? { webSocketDebuggerUrl: "ws://127.0.0.1:9222/devtools/browser/test" }
    : [{ type: "page", webSocketDebuggerUrl: "ws://127.0.0.1:9222/devtools/page/test" }],
});

function pendingFetch(_url, { signal }) {
  return new Promise((_resolve, reject) => {
    if (signal.aborted) reject(signal.reason);
    else signal.addEventListener("abort", () => reject(signal.reason), { once: true });
  });
}

test("startup uses a deadline, tolerates partial discovery and verifies an actual CDP response", async () => {
  const child = browser();
  const WebSocketImpl = socketClass();
  let reads = 0;
  let targetLists = 0;
  const socket = await connectBrowserPage(child, "unused", {
    timeoutMs: 3000, pollIntervalMs: 1, requestTimeoutMs: 500, WebSocketImpl,
    readActivePort: async () => {
      reads += 1;
      if (reads <= 105) throw Object.assign(new Error("not yet"), { code: "ENOENT" });
      if (reads === 106) return "";
      return port();
    },
    fetchImpl: async (url) => {
      if (url.endsWith("/json/list") && targetLists++ === 0) return { ok: true, json: async () => [] };
      return discovery(url);
    },
  });
  assert.ok(reads > 100, "the old fixed attempt limit must not remain");
  assert.equal(targetLists, 2, "a port file alone is not readiness");
  assert.deepEqual(socket.probes, ["Browser.getVersion"]);
  assert.equal(socket.closed, false);
  assert.equal(child.listenerCount("exit"), 0);
  assert.equal(child.listenerCount("error"), 0);
  socket.close();
});

test("a hung discovery request is bounded and retains last-stage/stderr diagnostics", async () => {
  const started = performance.now();
  await assert.rejects(connectBrowserPage(browser(), "unused", {
    timeoutMs: 80, pollIntervalMs: 1, requestTimeoutMs: 15,
    readActivePort: port, fetchImpl: pendingFetch,
    browserLog: () => "diagnostic-from-chromium",
  }), (error) => {
    assert.match(error.message, /readiness deadline exceeded/);
    assert.match(error.message, /last check:/);
    assert.match(error.message, /diagnostic-from-chromium/);
    return true;
  });
  assert.ok(performance.now() - started < 1500);
});

test("a WebSocket handshake without a CDP reply is not readiness and is cleaned up", async () => {
  const WebSocketImpl = socketClass(false);
  await assert.rejects(connectBrowserPage(browser(), "unused", {
    timeoutMs: 80, pollIntervalMs: 1, requestTimeoutMs: 15,
    readActivePort: port, fetchImpl: discovery, WebSocketImpl,
  }), /readiness deadline exceeded/);
  assert.ok(WebSocketImpl.instances.length > 0);
  assert.ok(WebSocketImpl.instances.every((socket) => socket.closed));
});

test("browser exit interrupts an in-flight readiness request immediately", async () => {
  const child = browser();
  const started = performance.now();
  const ready = connectBrowserPage(child, "unused", {
    timeoutMs: 3000, requestTimeoutMs: 2500,
    readActivePort: port, fetchImpl: pendingFetch,
    browserLog: () => "exit-detail",
  });
  setTimeout(() => { child.exitCode = 23; child.emit("exit", 23, null); }, 10);
  await assert.rejects(ready, /code=23, signal=null[\s\S]*exit-detail/);
  assert.ok(performance.now() - started < 1500);
  assert.equal(child.listenerCount("exit"), 0);
});

test("spawn failure and an already-exited launcher fail explicitly", async () => {
  const child = browser();
  const ready = connectBrowserPage(child, "unused", {
    timeoutMs: 3000, readActivePort: async () => {
      throw Object.assign(new Error("missing port"), { code: "ENOENT" });
    },
  });
  queueMicrotask(() => child.emit("error", new Error("spawn missing-browser ENOENT")));
  await assert.rejects(ready, /Chromium launch failed: spawn missing-browser ENOENT/);
  const exited = browser();
  exited.exitCode = 0;
  await assert.rejects(connectBrowserPage(exited, "unused"), /code=0, signal=null/);
});
