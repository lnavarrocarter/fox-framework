const data = document.querySelector("#data");
const renderButton = document.querySelector("#render");
const cancelButton = document.querySelector("#cancel");
let frame = document.querySelector("#preview");
const status = document.querySelector("#status");
const diagnostic = document.querySelector("#diagnostic");
const html = document.querySelector("#html");
let worker;
let request = 0;
let timeout;

function finish() {
  clearTimeout(timeout);
  renderButton.disabled = false;
  cancelButton.disabled = true;
}

function fail(error) {
  finish();
  data.disabled = false;
  frame.hidden = true;
  frame.removeAttribute("srcdoc");
  html.textContent = "";
  diagnostic.textContent = JSON.stringify(error, null, 2);
  diagnostic.hidden = false;
  status.textContent = "Render detenido. Corrige los datos o vuelve a intentar.";
  document.body.dataset.state = "error";
}

function stop(code) {
  request += 1;
  worker?.terminate();
  worker = undefined;
  fail({ code, span: null, resource: null });
}

function start() {
  const id = ++request;
  diagnostic.hidden = true;
  frame.hidden = true;
  html.textContent = "";
  renderButton.disabled = true;
  cancelButton.disabled = false;
  status.textContent = "Compilando/renderizando en el Worker…";
  document.body.dataset.state = "rendering";
  timeout = setTimeout(() => stop("host_deadline"), 15_000);
  if (!worker) {
    worker = new Worker(new URL("./worker.js", import.meta.url), { type: "module" });
    const activeWorker = worker;
    worker.onerror = (event) => {
      if (worker !== activeWorker) return;
      console.error("Fox Worker error", event.message);
      stop("worker_failure");
    };
    worker.onmessage = ({ data: result }) => {
      if (result.id !== request) return;
      if (result.source) document.querySelector("#source").textContent = result.source;
      if (result.contract) {
        document.querySelector("#contract").textContent = JSON.stringify(result.contract, null, 2);
      }
      if (!result.ok) {
        fail(result.diagnostic);
        return;
      }
      html.textContent = result.html;
      const next = frame.cloneNode(false);
      next.onload = () => {
        if (result.id !== request) return;
        finish();
        status.textContent = `Render WASM completado (${result.renderMs.toFixed(2)} ms en esta ejecución).`;
        document.body.dataset.state = "ready";
      };
      next.srcdoc = result.html;
      next.hidden = false;
      frame.replaceWith(next);
      frame = next;
    };
  }
  worker.postMessage({ id, content: data.value });
}

renderButton.addEventListener("click", start);
cancelButton.addEventListener("click", () => stop("host_cancelled"));
window.addEventListener("pagehide", () => worker?.terminate());

try {
  const response = await fetch("./data.json");
  if (!response.ok) throw new Error(`Data HTTP ${response.status}`);
  data.value = await response.text();
  data.disabled = false;
  start();
} catch (error) {
  console.error("Fox demo initialization failed", error);
  fail({ code: "demo_initialization_failure", span: null, resource: null });
}
