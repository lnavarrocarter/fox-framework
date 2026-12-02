import { readFile } from "node:fs/promises";
import { resolve } from "node:path";
import { setTimeout as delay } from "node:timers/promises";

function probeSocket(url, signal, WebSocketImpl) {
  const socket = new WebSocketImpl(url);
  return new Promise((resolve, reject) => {
    function finish(error) {
      socket.removeEventListener("open", opened);
      socket.removeEventListener("message", message);
      socket.removeEventListener("error", failed);
      socket.removeEventListener("close", closed);
      signal.removeEventListener("abort", aborted);
      if (error) {
        socket.close();
        reject(error);
      } else {
        resolve(socket);
      }
    }
    function opened() {
      try {
        socket.send(JSON.stringify({ id: 1, method: "Browser.getVersion" }));
      } catch (error) {
        finish(error);
      }
    }
    function message({ data }) {
      try {
        const reply = JSON.parse(data);
        if (reply.id !== 1) return;
        if (!reply.result?.protocolVersion || !reply.result?.product) {
          finish(new Error("CDP version probe failed"));
        } else {
          finish();
        }
      } catch {
        finish(new Error("Invalid CDP version reply"));
      }
    }
    function failed() { finish(new Error("CDP WebSocket connection failed")); }
    function closed() { finish(new Error("CDP WebSocket closed before its version reply")); }
    function aborted() { finish(signal.reason); }
    socket.addEventListener("open", opened);
    socket.addEventListener("message", message);
    socket.addEventListener("error", failed);
    socket.addEventListener("close", closed);
    signal.addEventListener("abort", aborted, { once: true });
    if (signal.aborted) aborted();
  });
}

export async function connectBrowserPage(browser, profile, {
  timeoutMs = 60_000,
  requestTimeoutMs = 2_000,
  pollIntervalMs = 100,
  browserLog = () => "",
  readActivePort = (signal) => readFile(resolve(profile, "DevToolsActivePort"), { encoding: "utf8", signal }),
  fetchImpl = globalThis.fetch,
  WebSocketImpl = globalThis.WebSocket,
} = {}) {
  const started = performance.now();
  const deadline = started + timeoutMs;
  const controller = new AbortController();
  let lastCheck = "DevToolsActivePort has not been published";
  function exited(code, signal) {
    controller.abort(new Error(`Chromium exited before CDP readiness (code=${code}, signal=${signal})`));
  }
  function failed(error) {
    controller.abort(new Error(`Chromium launch failed: ${error.message}`));
  }
  browser.once("exit", exited);
  browser.once("error", failed);
  const timer = setTimeout(() => {
    controller.abort(new Error(`Chromium CDP readiness deadline exceeded (${timeoutMs}ms)`));
  }, timeoutMs);
  try {
    if (browser.exitCode !== null || browser.signalCode !== null) {
      exited(browser.exitCode, browser.signalCode);
    }
    while (!controller.signal.aborted && performance.now() < deadline) {
      try {
        const activePort = await readActivePort(controller.signal);
        const port = activePort.split("\n")[0].trim();
        if (!/^\d{1,5}$/.test(port) || Number(port) < 1 || Number(port) > 65535) {
          throw new Error("DevToolsActivePort is incomplete or invalid");
        }
        const signal = AbortSignal.any([
          controller.signal,
          AbortSignal.timeout(Math.max(1, Math.min(requestTimeoutMs, Math.ceil(deadline - performance.now())))),
        ]);
        const origin = `http://127.0.0.1:${port}`;
        const version = await fetchImpl(`${origin}/json/version`, { signal });
        if (!version.ok || !(await version.json()).webSocketDebuggerUrl) {
          throw new Error("DevTools version endpoint is not ready");
        }
        const response = await fetchImpl(`${origin}/json/list`, { signal });
        if (!response.ok) throw new Error("DevTools target endpoint is not ready");
        const targets = await response.json();
        const target = Array.isArray(targets) && targets.find((item) => item.type === "page" && item.webSocketDebuggerUrl);
        if (!target) throw new Error("DevTools has no inspectable page yet");
        const url = new URL(target.webSocketDebuggerUrl);
        if (url.protocol !== "ws:" || url.hostname !== "127.0.0.1" || url.port !== port) {
          throw new Error("DevTools page WebSocket is not on its loopback endpoint");
        }
        const socket = await probeSocket(url.href, signal, WebSocketImpl);
        if (controller.signal.aborted) {
          socket.close();
          throw controller.signal.reason;
        }
        return socket;
      } catch (error) {
        if (error.code === "ENOENT") {
          lastCheck = "DevToolsActivePort has not been published";
        } else if (error.code === "EACCES" || error.code === "EPERM") {
          throw error;
        } else {
          lastCheck = error.message;
        }
      }
      await delay(Math.min(pollIntervalMs, Math.max(1, deadline - performance.now())), undefined, {
        signal: controller.signal,
      });
    }
    throw controller.signal.reason ?? new Error(`Chromium CDP readiness deadline exceeded (${timeoutMs}ms)`);
  } catch (error) {
    const reason = controller.signal.aborted ? controller.signal.reason : error;
    throw new Error(
      `${reason.message}; elapsed=${Math.round(performance.now() - started)}ms; last check: ${lastCheck}\nChromium stderr:\n${browserLog() || "(empty)"}`,
      { cause: reason },
    );
  } finally {
    clearTimeout(timer);
    browser.removeListener("exit", exited);
    browser.removeListener("error", failed);
  }
}
