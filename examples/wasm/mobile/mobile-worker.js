import init, { composition_proof } from "./pkg/fox_wasm_demo.js";
import "./worker.js";

const render = self.onmessage;
self.onmessage = async (event) => {
  if (event.data.command !== "composition") return render(event);
  try {
    await init();
    self.postMessage({ id: event.data.id, proof: JSON.parse(composition_proof()) });
  } catch {
    self.postMessage({ id: event.data.id, ok: false, diagnostic: { code: "composition_host_failure" } });
  }
};
