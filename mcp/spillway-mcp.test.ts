/**
 * Tests for the Spillway MCP server, run against a fake control endpoint.
 *
 *   node --test mcp/
 *
 * The real endpoint's own checks (token, Host, Origin) are tested in Rust; here
 * we check that the bridge speaks MCP correctly, sends the token the app wrote,
 * maps every tool to the right method, and never leaks the token.
 */
import { spawn, type ChildProcessWithoutNullStreams } from "node:child_process";
import { createServer, type IncomingHttpHeaders, type Server } from "node:http";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, before, describe, test } from "node:test";
import assert from "node:assert/strict";

const TOKEN = "t0ken-that-must-never-be-printed-0123456789";
const SERVER = join(import.meta.dirname, "spillway-mcp.ts");

interface Seen {
  method: string;
  params: Record<string, unknown>;
  headers: IncomingHttpHeaders;
}

let fake: Server;
let port = 0;
let dir = "";
const seen: Seen[] = [];
/** What the fake app answers per method; default is `{ok: true, result: {}}`. */
const answers = new Map<string, (params: Record<string, unknown>) => unknown>();

before(async () => {
  dir = await mkdtemp(join(tmpdir(), "spillway-mcp-"));
  fake = createServer((req, res) => {
    let body = "";
    req.on("data", (c) => (body += c));
    req.on("end", () => {
      const { method, params } = JSON.parse(body) as { method: string; params: Record<string, unknown> };
      seen.push({ method, params, headers: req.headers });
      if (req.headers.authorization !== `Bearer ${TOKEN}`) {
        res.writeHead(401).end();
        return;
      }
      const answer = answers.get(method);
      const payload = answer ? answer(params) : { ok: true, result: { method } };
      res.writeHead(200, { "content-type": "application/json" }).end(JSON.stringify(payload));
    });
  });
  await new Promise<void>((resolve) => fake.listen(0, "127.0.0.1", resolve));
  port = (fake.address() as { port: number }).port;
  await writeFile(join(dir, "control.json"), JSON.stringify({ port, token: TOKEN, pid: 1 }));
});

after(async () => {
  fake.close();
  await rm(dir, { recursive: true, force: true });
});

/** A running bridge process and a way to talk to it. */
function start(env: Record<string, string> = {}) {
  const child: ChildProcessWithoutNullStreams = spawn(process.execPath, [SERVER], {
    env: { ...process.env, SPILLWAY_DATA_DIR: dir, ...env },
  });
  let out = "";
  let err = "";
  child.stdout.on("data", (c) => (out += c));
  child.stderr.on("data", (c) => (err += c));
  let id = 0;
  const pending = new Map<number, (m: any) => void>();
  child.stdout.on("data", () => {
    for (const line of out.split("\n").filter(Boolean)) {
      try {
        const m = JSON.parse(line);
        pending.get(m.id)?.(m);
      } catch {
        // partial line; wait for the rest
      }
    }
  });
  const call = (method: string, params: Record<string, unknown> = {}) =>
    new Promise<any>((resolve) => {
      const n = ++id;
      pending.set(n, resolve);
      child.stdin.write(JSON.stringify({ jsonrpc: "2.0", id: n, method, params }) + "\n");
    });
  const tool = async (name: string, args: Record<string, unknown> = {}) => {
    const res = await call("tools/call", { name, arguments: args });
    const text = res.result.content[0].text as string;
    return { isError: Boolean(res.result.isError), text, json: res.result.isError ? null : JSON.parse(text) };
  };
  return { child, call, tool, stdout: () => out, stderr: () => err, stop: () => child.kill() };
}

describe("protocol", () => {
  test("initialize announces tools, and the transport carries nothing but JSON lines", async () => {
    const b = start();
    const res = await b.call("initialize", { protocolVersion: "2025-06-18", capabilities: {}, clientInfo: { name: "t", version: "1" } });
    assert.equal(res.result.serverInfo.name, "spillway");
    assert.deepEqual(Object.keys(res.result.capabilities), ["tools"]);
    for (const line of b.stdout().split("\n").filter(Boolean)) JSON.parse(line);
    b.stop();
  });

  test("a notification gets no reply and an unknown method gets an error", async () => {
    const b = start();
    b.child.stdin.write(JSON.stringify({ jsonrpc: "2.0", method: "notifications/initialized" }) + "\n");
    const res = await b.call("nonsense");
    assert.equal(res.error.code, -32601);
    assert.equal(b.stdout().split("\n").filter(Boolean).length, 1);
    b.stop();
  });

  test("a malformed line gets an error and does not kill the bridge", async () => {
    const b = start();
    b.child.stdin.write("null\n");
    b.child.stdin.write("[1]\n");
    b.child.stdin.write("{not json\n");
    const res = await b.call("ping");
    assert.deepEqual(res.result, {});
    const errors = b.stdout().split("\n").filter(Boolean).map((l) => JSON.parse(l)).filter((m) => m.error);
    assert.equal(errors.length, 3);
    b.stop();
  });

  test("a tools/call without an id is neither run nor answered", async () => {
    seen.length = 0;
    const b = start();
    b.child.stdin.write(JSON.stringify({ jsonrpc: "2.0", method: "tools/call", params: { name: "spillway_pause_all", arguments: {} } }) + "\n");
    await b.call("ping");
    assert.equal(seen.length, 0);
    assert.equal(b.stdout().split("\n").filter(Boolean).length, 1);
    b.stop();
  });

  test("tools/list has unique names, valid schemas and a description for every tool", async () => {
    const b = start();
    const { result } = await b.call("tools/list");
    const names = result.tools.map((t: any) => t.name);
    assert.equal(new Set(names).size, names.length);
    for (const t of result.tools) {
      assert.match(t.name, /^spillway_[a-z_]+$/);
      assert.ok(t.description.length > 20, t.name);
      assert.equal(t.inputSchema.type, "object");
      assert.equal(t.inputSchema.additionalProperties, false);
      for (const r of t.inputSchema.required) assert.ok(r in t.inputSchema.properties, `${t.name}.${r}`);
    }
    b.stop();
  });

  test("every destructive tool requires confirm and says so", async () => {
    const b = start();
    const { result } = await b.call("tools/list");
    const risky = result.tools.filter((t: any) => /^(DESTRUCTIVE|OUTWARD)/.test(t.description) || t.name === "spillway_cancel_file");
    assert.ok(risky.length >= 6);
    for (const t of risky) assert.ok(t.inputSchema.required.includes("confirm"), t.name);
    b.stop();
  });

  test("no tool can take, set or return a credential", async () => {
    const b = start();
    const { result } = await b.call("tools/list");
    const blob = JSON.stringify(result.tools);
    assert.ok(!/refresh_token|client_secret|api_key|proxy_password/i.test(blob.replace(/proxy password cannot be set/gi, "")), "schema mentions a secret");
    b.stop();
  });
});

describe("calling the app", () => {
  test("sends the token from control.json as a bearer header, to loopback, as JSON", async () => {
    seen.length = 0;
    const b = start();
    const r = await b.tool("spillway_list_jobs");
    assert.equal(r.json.method, "list_jobs");
    const s = seen.at(-1)!;
    assert.equal(s.headers.authorization, `Bearer ${TOKEN}`);
    assert.equal(s.headers.host, `127.0.0.1:${port}`);
    assert.equal(s.headers.origin, undefined);
    b.stop();
  });

  test("arguments reach the app under the same names", async () => {
    seen.length = 0;
    const b = start();
    await b.tool("spillway_file_rows", { job_id: 7, state: "failed", limit: 5 });
    assert.deepEqual(seen.at(-1)!.params, { job_id: 7, state: "failed", limit: 5 });
    await b.tool("spillway_settings_set", { changes: { file_concurrency: 6 } });
    assert.deepEqual(seen.at(-1)!.params, { changes: { file_concurrency: 6 } });
    b.stop();
  });

  test("a bad argument is refused before anything is sent", async () => {
    seen.length = 0;
    const b = start();
    for (const [name, args, msg] of [
      ["spillway_job_detail", {}, /job_id' is required/],
      ["spillway_job_detail", { job_id: "7" }, /must be integer/],
      ["spillway_job_detail", { job_id: 7, extra: 1 }, /unknown argument/],
      ["spillway_delete_job", { job_id: 7 }, /confirm' is required/],
    ] as const) {
      const r = await b.tool(name, args);
      assert.ok(r.isError, name);
      assert.match(r.text, msg);
    }
    assert.equal(seen.length, 0);
    b.stop();
  });

  test("an app-side error comes back as a tool error with the app's message", async () => {
    answers.set("start_job", () => ({ ok: false, error: "This job is already running." }));
    const b = start();
    const r = await b.tool("spillway_start_job", { job_id: 1 });
    assert.ok(r.isError);
    assert.equal(r.text, "This job is already running.");
    answers.delete("start_job");
    b.stop();
  });

  test("a long operation that is still running hands back its id, and finishes on the next check", async () => {
    let polls = 0;
    answers.set("change_destination", () => ({ ok: true, result: { op_id: 9, state: "running" } }));
    answers.set("operation", () => ({
      ok: true,
      result: ++polls < 2 ? { op_id: 9, state: "running" } : { op_id: 9, state: "done", result: { message: "Now saving to H:\\x" } },
    }));
    seen.length = 0;
    const b = start();
    const first = await b.tool("spillway_change_destination", { job_id: 1, new_root: "H:\\x", confirm: true, wait_seconds: 5 });
    assert.equal(first.json.started.op_id, 9);
    assert.equal(first.json.operation.state, "running");
    const second = await b.tool("spillway_operation", { op_id: 9, wait_seconds: 5 });
    assert.equal(second.json.state, "done");
    assert.equal(second.json.result.message, "Now saving to H:\\x");
    // wait_seconds is for the bridge; the app sees it only on the operation poll.
    assert.deepEqual(seen.find((s) => s.method === "change_destination")!.params, { job_id: 1, new_root: "H:\\x", confirm: true });
    assert.equal(seen.filter((s) => s.method === "operation")[0]!.params.wait_seconds, 5);
    answers.delete("change_destination");
    answers.delete("operation");
    b.stop();
  });

  test("watch returns a series of compact samples", async () => {
    answers.set("progress", () => ({
      ok: true,
      result: { jobs: [{ job_id: 3, running: true, progress: { done_bytes: 1 }, in_flight: [{ path: "a.mp4", state: "downloading", done: 5, size: 9, drive_id: "SECRETISH" }] }] },
    }));
    const b = start();
    const r = await b.tool("spillway_watch", { job_id: 3, seconds: 3, interval_seconds: 2 });
    assert.ok(r.json.samples.length >= 2, String(r.json.samples.length));
    assert.deepEqual(r.json.samples[0].jobs[0].in_flight[0], { path: "a.mp4", state: "downloading", done: 5, size: 9 });
    answers.delete("progress");
    b.stop();
  });
});

describe("when the app is not reachable", () => {
  test("a missing control.json says how to switch control on", async () => {
    const empty = await mkdtemp(join(tmpdir(), "spillway-mcp-empty-"));
    const b = start({ SPILLWAY_DATA_DIR: empty });
    const r = await b.tool("spillway_status");
    assert.ok(r.isError);
    assert.match(r.text, /Settings > Claude control/);
    b.stop();
    await rm(empty, { recursive: true, force: true });
  });

  test("a dead port is reported without leaking the token", async () => {
    const stale = await mkdtemp(join(tmpdir(), "spillway-mcp-stale-"));
    await writeFile(join(stale, "control.json"), JSON.stringify({ port: 1, token: TOKEN, pid: 1 }));
    const b = start({ SPILLWAY_DATA_DIR: stale });
    const r = await b.tool("spillway_status");
    assert.ok(r.isError);
    assert.ok(!r.text.includes(TOKEN));
    assert.ok(!b.stdout().includes(TOKEN) && !b.stderr().includes(TOKEN));
    b.stop();
    await rm(stale, { recursive: true, force: true });
  });

  test("a wrong token is reported as a refusal, not echoed", async () => {
    const bad = await mkdtemp(join(tmpdir(), "spillway-mcp-bad-"));
    await writeFile(join(bad, "control.json"), JSON.stringify({ port, token: "wrong-token-value", pid: 1 }));
    const b = start({ SPILLWAY_DATA_DIR: bad });
    const r = await b.tool("spillway_status");
    assert.ok(r.isError);
    assert.match(r.text, /refused/);
    assert.ok(!r.text.includes("wrong-token-value"));
    b.stop();
    await rm(bad, { recursive: true, force: true });
  });
});
