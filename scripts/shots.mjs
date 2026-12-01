// Screenshots of every screen and state, from demo mode (made-up data).
//   npm run demo            (in another terminal; serves http://localhost:1431)
//   npm run shots -- <out folder> [name filter]
//
// Drives the Edge that ships with Windows over the DevTools protocol, using
// only what Node 22+ has built in, so there is nothing extra to install.
import { spawn } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const out = process.argv[2] ?? "docs/design/screenshots/after";
const only = process.argv[3];
const BASE = process.env.DEMO_URL ?? "http://localhost:1431/";
mkdirSync(out, { recursive: true });

const N = { width: 1280, height: 820 };
const NARROW = { width: 940, height: 600 };
const WIDE = { width: 1680, height: 1000 };
const TALL = { width: 1280, height: 3400 };

// Steps run inside the page. A number is a pause in milliseconds.
const nav = (label) => `__h.nav(${JSON.stringify(label)})`;
const click = (re) => `__h.click(${JSON.stringify(re)})`;
const type = (index, value) => `__h.type('input[type=text]', ${index}, ${JSON.stringify(value)})`;
const LINK = "https://drive.google.com/drive/folders/demo-folder-0001";
const DEST = "C:\\Users\\you\\Downloads\\Project Assets";

const start = [nav("Transfers"), 300, click("^(Start|Resume)$"), 1800];
const scanned = [nav("Add link"), 300, type(0, LINK), 100, click("^Scan$"), 900];

/** name, scenario (+flags), steps, size, theme */
const SHOTS = [
  ["01-library-empty", "empty", []],
  ["02-library-full", "full", []],
  ["03-library-syncing", "running", [...start, nav("Library"), 600]],
  ["04-library-confirm-remove", "full", [click("^Remove from library$"), 300]],
  ["05-library-verify-report", "full", [click("^Check the downloaded files"), 900]],
  ["06-add-empty", "full", [nav("Add link")]],
  ["07-add-error", "full", [nav("Add link"), 300, click("^Scan$"), 400]],
  ["08-add-scanning", "full&scan=slow", [nav("Add link"), 300, type(0, LINK), 100, click("^Scan$"), 1500]],
  ["09-add-scanned", "full", scanned],
  ["10-add-checked", "full", [...scanned, type(2, DEST), 200, click("^Search destination$"), 900]],
  ["11-transfers-empty", "empty", [nav("Transfers")]],
  ["12-transfers-idle", "full", [nav("Transfers"), 600]],
  ["13-transfers-running", "running", start],
  ["14-transfers-finished-failed", "finished", [nav("Transfers"), 1200, click("^Show$"), 500]],
  ["15-transfers-only-failed", "finished", [nav("Transfers"), 1200, `__h.tab("Failed")`, 900]],
  ["16-transfers-warnings", "full&warn=1", [nav("Transfers"), 1200]],
  ["17-uploads-permission", "full&perm=0", [nav("Uploads"), 500]],
  ["18-uploads-empty", "empty", [nav("Uploads"), 500]],
  ["19-uploads-running", "running", [nav("Uploads"), 1600]],
  ["20-uploads-full", "full", [nav("Uploads"), 700, `__h.clickNth("^Show files", 1)`, 700, `__h.scrollTo("Conference Footage")`, 300]],
  ["21-uploads-confirm-stop", "full", [nav("Uploads"), 700, click("^Stop and discard"), 300, `__h.scrollTo("Conference Footage")`, 300]],
  ["22-settings-top", "full", [nav("Settings"), 500]],
  ["23-settings-all", "full", [nav("Settings"), 500, click("^SOCKS5"), 200, click("^Show log$"), 500], TALL],
  ["24-settings-unsaved", "full", [nav("Settings"), 500, `__h.type('input[type=range]', 0, '9')`, 400]],
  ["25-setup-first-run", "fresh", [400]],
  ["26-setup-connected", "full", [`__h.account()`, 500]],
  ["27-banner-error", "finished", [nav("Transfers"), 1000, click("^(Start|Resume)$"), 1200]],
  ["28-banner-resume", "full&resume=1", [600]],
  ["29-banner-clipboard", "full&clip=1", [1200]],
  ["40-dark-library", "full", [], N, "dark"],
  ["41-dark-add-scanned", "full", scanned, N, "dark"],
  ["42-dark-transfers-running", "running", start, N, "dark"],
  ["43-dark-transfers-failed", "finished", [nav("Transfers"), 1200, click("^Show$"), 500], N, "dark"],
  ["44-dark-uploads", "running", [nav("Uploads"), 1600], N, "dark"],
  ["45-dark-settings", "full", [nav("Settings"), 500], N, "dark"],
  ["46-dark-setup", "fresh", [400], N, "dark"],
  ["50-narrow-library", "full", [], NARROW],
  ["51-narrow-transfers", "running", start, NARROW],
  ["52-narrow-uploads", "running", [nav("Uploads"), 1600], NARROW],
  ["53-narrow-add-scanned", "full", scanned, NARROW],
  ["60-wide-library", "full", [], WIDE],
  ["61-wide-transfers", "running", start, WIDE],
  ["62-wide-uploads", "running", [nav("Uploads"), 1600], WIDE],
];

const HELPERS = `window.__h = {
  text(b) { return (b.innerText || "").trim(); },
  find(re) {
    const r = new RegExp(re, "i");
    const all = [...document.querySelectorAll("main button")];
    return all.filter((b) => r.test(this.text(b)) || r.test(b.getAttribute("title") || "") || r.test(b.getAttribute("aria-label") || ""));
  },
  click(re) { this.clickNth(re, 0); },
  clickNth(re, n) {
    const b = this.find(re)[n];
    if (!b) throw new Error("no button matches " + re);
    b.click();
  },
  nav(label) {
    const b = [...document.querySelectorAll('nav[aria-label="Main"] button')].find((x) => this.text(x).split("\\n")[0] === label);
    if (!b) throw new Error("no nav item " + label);
    b.click();
  },
  account() {
    const all = document.querySelectorAll('nav[aria-label="Main"] button');
    all[all.length - 1].click();
  },
  tab(label) {
    const b = [...document.querySelectorAll('[role="tab"]')].find((x) => this.text(x) === label);
    if (!b) throw new Error("no tab " + label);
    b.click();
  },
  type(sel, index, value) {
    const el = document.querySelectorAll(sel)[index];
    if (!el) throw new Error("no field " + sel + " #" + index);
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set.call(el, value);
    el.dispatchEvent(new Event("input", { bubbles: true }));
  },
  scrollTo(text) {
    const el = [...document.querySelectorAll("main .card")].find((c) => c.innerText.includes(text));
    if (el) el.scrollIntoView({ block: "start" });
  },
};`;

// ── A very small DevTools client ───────────────────────────────────────────

const EDGE = [
  process.env.EDGE_PATH,
  "C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe",
  "C:/Program Files/Microsoft/Edge/Application/msedge.exe",
].find((p) => p && existsSync(p));
if (!EDGE) throw new Error("Microsoft Edge was not found. Set EDGE_PATH to msedge.exe or chrome.exe.");

try {
  await fetch(BASE);
} catch {
  console.error(`Nothing is answering at ${BASE}. Run "npm run demo" in another terminal first.`);
  process.exit(1);
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const profile = mkdtempSync(join(tmpdir(), "spillway-shots-"));
const edge = spawn(EDGE, [
  "--headless=new",
  "--remote-debugging-port=0",
  `--user-data-dir=${profile}`,
  "--no-first-run",
  "--no-default-browser-check",
  "--disable-extensions",
  "about:blank",
]);

const portFile = join(profile, "DevToolsActivePort");
for (let i = 0; i < 100 && !existsSync(portFile); i++) await sleep(100);
const [port, path] = readFileSync(portFile, "utf8").trim().split("\n");

const ws = new WebSocket(`ws://127.0.0.1:${port}${path}`);
await new Promise((resolve, reject) => {
  ws.onopen = resolve;
  ws.onerror = reject;
});
let nextId = 0;
const pending = new Map();
ws.onmessage = (e) => {
  const msg = JSON.parse(e.data);
  const p = pending.get(msg.id);
  if (!p) return;
  pending.delete(msg.id);
  if (msg.error) p.reject(new Error(msg.error.message));
  else p.resolve(msg.result);
};
const send = (method, params = {}, sessionId) =>
  new Promise((resolve, reject) => {
    const id = ++nextId;
    pending.set(id, { resolve, reject });
    ws.send(JSON.stringify({ id, method, params, sessionId }));
  });

let failed = 0;
for (const [name, demo, steps, size = N, theme = "light"] of SHOTS) {
  if (only && !name.includes(only)) continue;
  const { targetId } = await send("Target.createTarget", { url: "about:blank" });
  const { sessionId } = await send("Target.attachToTarget", { targetId, flatten: true });
  const page = (method, params) => send(method, params, sessionId);
  await page("Emulation.setDeviceMetricsOverride", { ...size, deviceScaleFactor: 1, mobile: false });
  await page("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value: theme }] });
  await page("Page.enable");
  await page("Page.navigate", { url: `${BASE}?demo=${demo}` });
  await sleep(1100);
  await page("Runtime.evaluate", { expression: HELPERS });
  try {
    for (const step of steps) {
      if (typeof step === "number") {
        await sleep(step);
        continue;
      }
      const r = await page("Runtime.evaluate", { expression: step, awaitPromise: true });
      if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description ?? "step failed");
    }
  } catch (e) {
    failed++;
    console.warn(`${name}: step skipped (${String(e.message).split("\n")[0]})`);
  }
  await sleep(700);
  const { data } = await page("Page.captureScreenshot", { format: "png" });
  writeFileSync(join(out, `${name}.png`), Buffer.from(data, "base64"));
  console.log(`saved ${name}`);
  await send("Target.closeTarget", { targetId });
}

ws.close();
edge.kill();
await sleep(400);
try {
  rmSync(profile, { recursive: true, force: true });
} catch {
  // Edge can hold the folder for a moment; it is in the temp folder either way.
}
if (failed > 0) console.warn(`${failed} shot(s) had a step that did not run.`);
