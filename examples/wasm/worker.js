import init, { DemoRenderer } from "./pkg/fox_wasm_demo.js";

let compiled;

async function renderer() {
  if (!compiled) {
    compiled = (async () => {
      await init();
      const response = await fetch(new URL("./page.fox", import.meta.url));
      if (!response.ok) throw new Error(`Template HTTP ${response.status}`);
      const source = await response.text();
      return { engine: new DemoRenderer(source), source };
    })().catch((error) => {
      compiled = undefined;
      throw error;
    });
  }
  return compiled;
}

self.onmessage = async ({ data: { id, content } }) => {
  try {
    const { engine, source } = await renderer();
    const started = performance.now();
    const result = JSON.parse(engine.render(content));
    self.postMessage({
      id, ...result, source,
      contract: JSON.parse(engine.contract()),
      renderMs: performance.now() - started,
    });
  } catch (error) {
    let diagnostic = { code: "wasm_host_failure", span: null, resource: null };
    if (typeof error === "string") {
      try {
        const parsed = JSON.parse(error);
        if (typeof parsed.code === "string") diagnostic = parsed;
        else console.error("Unrecognized WASM diagnostic", error);
      } catch (parseError) {
        console.error("Invalid WASM diagnostic", parseError);
      }
    } else {
      console.error("Fox Worker failed", error);
    }
    self.postMessage({ id, ok: false, diagnostic });
  }
};
