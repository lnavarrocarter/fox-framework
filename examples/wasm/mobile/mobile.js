const $ = (id) => document.getElementById(id);
let worker;
let sequence = 0;
const pending = new Map();
let manifest;
let report;
let touchRendered = false;

function stop() {
  worker?.terminate();
  worker = undefined;
  for (const { reject, timer } of pending.values()) {
    clearTimeout(timer);
    reject(new Error("host_cancelled"));
  }
  pending.clear();
}

function start() {
  worker = new Worker("./mobile-worker.js", { type: "module" });
  worker.onmessage = ({ data }) => {
    const request = pending.get(data.id);
    if (!request) return;
    pending.delete(data.id);
    clearTimeout(request.timer);
    request.resolve(data);
  };
  worker.onerror = () => stop();
}

function request(message) {
  if (!worker) start();
  return new Promise((resolve, reject) => {
    const id = ++sequence;
    const timer = setTimeout(() => {
      stop();
      reject(new Error("host_deadline"));
    }, 15000);
    pending.set(id, { resolve, reject, timer });
    worker.postMessage({ id, ...message });
  });
}

function stable(value) {
  if (Array.isArray(value)) return `[${value.map(stable).join(",")}]`;
  if (value && typeof value === "object") {
    return `{${Object.keys(value).sort().map((key) => `${JSON.stringify(key)}:${stable(value[key])}`).join(",")}}`;
  }
  return JSON.stringify(value);
}

async function json(name) {
  const response = await fetch(name, { cache: "no-store" });
  if (!response.ok) throw new Error("asset_load_failed");
  return response.json();
}

function equal(actual, expected) {
  if (stable(actual) !== stable(expected)) throw new Error("assertion_failed");
}

function outcome(reply) {
  return reply.ok ? { ok: true, html: reply.html } : { ok: false, diagnostic: reply.diagnostic };
}

async function integrity() {
  if (!globalThis.crypto?.subtle) return "unavailable-no-subtlecrypto";
  for (const [name, expected] of Object.entries(manifest.assets)) {
    const response = await fetch(name, { cache: "no-store" });
    if (!response.ok) throw new Error("asset_load_failed");
    const bytes = await response.arrayBuffer();
    const hash = [...new Uint8Array(await crypto.subtle.digest("SHA-256", bytes))]
      .map((b) => b.toString(16).padStart(2, "0")).join("");
    equal({ bytes: bytes.byteLength, sha256: hash }, expected);
  }
  return "verified-against-loaded-manifest-not-authenticity";
}

function show(reply) {
  $("preview").srcdoc = reply.ok ? reply.html : "";
}

async function run() {
  if ($("run").disabled) return;
  $("run").disabled = true;
  $("touch-render").disabled = true;
  $("download").disabled = true;
  document.body.dataset.state = "running";
  touchRendered = false;
  for (const id of ["physical", "touch-attested", "keyboard", "orientations"]) $(id).checked = false;
  $("device").value = "unattested";
  stop();
  $("status").textContent = "Running / Ejecutando";
  const started = performance.now();
  report = {
    schemaVersion: 1, issue: 81, acceptanceGate: "pending-owner-review",
    hardwareAttestation: "not-inferred", checks: [], browserAssetVerification: "not-run",
  };
  const check = async (name, action) => {
    try {
      await action();
      report.checks.push({ name, status: "pass" });
    } catch {
      report.checks.push({ name, status: "fail", diagnostic: "check_failed" });
      throw new Error("check_failed");
    } finally {
      $("results").textContent = report.checks.map((c) => `${c.name}: ${c.status}`).join("\n");
    }
  };
  try {
    manifest = await json("./manifest.json");
    report.artifactId = manifest.artifactId;
    report.sourceSha256 = manifest.sourceSha256;
    report.sourceCommit = manifest.sourceProvenance.sourceCommit;
    report.sourceState = manifest.sourceProvenance.sourceState;
    $("provenance").textContent = report.sourceState === "clean"
      ? `Externally attested clean source / Fuente limpia declarada externamente: ${report.sourceCommit}`
      : "UNVERIFIED SOURCE: SMOKE ONLY / FUENTE NO VERIFICADA: SOLO SMOKE";
    report.expectedAssetHashes = Object.fromEntries(Object.entries(manifest.assets).map(([k, v]) => [k, v.sha256]));
    await check("asset-integrity-capability", async () => {
      report.browserAssetVerification = await integrity();
    });
    const fixtures = await json("./fixtures.json");
    const nativeContract = await json("./native-contract.json");
    for (const fixture of fixtures) {
      await check(`native-parity-${fixture.name}`, async () => {
        const reply = await request({ content: fixture.name === "raw-limit" ? " ".repeat(1048577) : fixture.input });
        equal(outcome(reply), fixture.expected);
        if (!reply.ok) equal(Object.hasOwn(reply, "html"), false);
        if (fixture.name === "unicode") {
          equal(Boolean(reply.contract?.contentSchema), true);
          equal(reply.contract, nativeContract);
          equal(reply.source.includes("Input::title"), true);
          show(reply);
        }
        if (fixture.name === "escaped-empty") {
          equal(reply.html.includes("&lt;img"), true);
          equal(reply.html.includes("Más contenido próximamente"), true);
        }
      });
    }
    await check("recovery", async () => {
      equal(outcome(await request({ content: fixtures[0].input })), fixtures[0].expected);
    });
    await check("native-contract-composition-errors-limits-cancellation", async () => {
      const expected = await json("./native-composition.json");
      const reply = await request({ command: "composition" });
      equal(reply.proof, expected);
      equal(typeof reply.proof.language, "string");
    });
    await check("host-cancel-recreate", async () => {
      const abandoned = request({ content: fixtures[0].input }).then(() => "completed", (e) => e.message);
      stop();
      equal(await abandoned, "host_cancelled");
      const reply = await request({ content: fixtures[0].input });
      equal(outcome(reply), fixtures[0].expected);
      show(reply);
    });
    await check("current-viewport-shell", async () => {
      equal(document.documentElement.scrollWidth <= innerWidth, true);
    });
    report.automatedStatus = "pass";
  } catch {
    report.automatedStatus = "fail";
    report.diagnostic = "harness_failed";
  } finally {
    stop();
    report.elapsedMs = Math.min(300000, Math.round(performance.now() - started));
    $("status").textContent = `${report.automatedStatus} — physical acceptance pending / aceptación física pendiente`;
    $("run").disabled = false;
    $("touch-render").disabled = false;
    $("download").disabled = false;
    document.body.dataset.state = report.automatedStatus;
  }
}

function snapshot() {
  if (!report) return null;
  const version = (id) => /^\d{1,4}(?:\.\d{1,4}){0,3}$/.test($(id).value) ? $(id).value : null;
  return {
    ...report,
    operatorAttestation: {
      declaredDevice: $("device").value,
      physicalDevice: $("physical").checked,
      touchInteraction: $("touch-attested").checked,
      softwareKeyboard: $("keyboard").checked,
      portraitLandscape: $("orientations").checked,
      publicTextRendered: touchRendered,
      osVersion: version("os"), browserVersion: version("browser"),
    },
  };
}

$("run").onclick = run;
$("touch-render").onclick = async () => {
  touchRendered = false;
  if ($("touch").value !== "Fox é 🦊") {
    $("status").textContent = "Type exactly / Escribir exactamente: Fox é 🦊";
    return;
  }
  try {
    const reply = await request({ content: JSON.stringify({
      title: "Fox é 🦊", description: "Public keyboard fixture", features: [], url: "/",
    }) });
    touchRendered = reply.ok && reply.html.includes("<h1>Fox é 🦊</h1>");
    show(reply);
    $("status").textContent = touchRendered ? "Public text rendered / Texto público renderizado" : "Render failed";
  } catch {
    show({ ok: false });
    $("status").textContent = "Render failed / Falló render";
  } finally {
    stop();
  }
};
$("download").onclick = () => {
  const url = URL.createObjectURL(new Blob([JSON.stringify(snapshot(), null, 2)], { type: "application/json" }));
  const a = document.createElement("a");
  a.href = url;
  a.download = "fox-mobile-report-v1.json";
  document.body.append(a);
  a.click();
  a.remove();
  setTimeout(() => URL.revokeObjectURL(url), 60000);
};
// Read-only automation seam: never infer a device or set operator declarations.
globalThis.foxMobile = { run, snapshot };
