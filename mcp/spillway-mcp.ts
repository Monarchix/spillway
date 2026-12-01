/**
 * Spillway MCP server.
 *
 * A thin stdio client of the control endpoint inside the running Spillway app. It
 * holds no state of its own and never opens the app's database: every tool is
 * one call to the live app, so what Claude does is what the window shows.
 *
 * The app writes its port and a per-launch token to `%APPDATA%\Spillway\control.json`
 * while "Claude control" is switched on in Settings. The token is read on every
 * call (so an app restart needs no reconnect) and is never printed, logged or
 * returned in a tool result.
 *
 * Runs directly on Node 22.18+ (type stripping); there is no build step and no
 * dependency. Set SPILLWAY_DATA_DIR to point at a different data folder.
 */
import { readFile } from "node:fs/promises";
import { join } from "node:path";
import { createInterface } from "node:readline";

const PROTOCOL_VERSION = "2025-06-18";
const SERVER_INFO = { name: "spillway", version: "0.1.1" };

/** How long one tool call waits on a background operation before handing back its id. */
const DEFAULT_WAIT_SECONDS = 20;
// Under the 60 s many MCP clients allow a tool call, so the series is not cut off.
const MAX_WATCH_SECONDS = 55;

type Json = null | boolean | number | string | Json[] | { [key: string]: Json };
type Props = Record<string, { type: string; description: string; items?: { type: string } }>;

interface Tool {
  name: string;
  /** The control endpoint method this tool calls. */
  method: string;
  description: string;
  props?: Props;
  required?: string[];
  /** Starts a background operation; the call waits briefly for it to finish. */
  long?: boolean;
}

const jobId = { job_id: { type: "integer", description: "Job id from spillway_list_jobs." } };
const uploadId = { upload_id: { type: "integer", description: "Upload id from spillway_uploads." } };
const confirm = {
  confirm: {
    type: "boolean",
    description: "Pass true ONLY after the user has said yes to exactly this action in chat.",
  },
};
const wait = {
  wait_seconds: {
    type: "integer",
    description: `Seconds to wait for the operation to finish (default ${DEFAULT_WAIT_SECONDS}, max 25). If it is still running you get an op_id to check with spillway_operation.`,
  },
};

export const TOOLS: Tool[] = [
  // ----------------------------------------------------------------- reading
  {
    name: "spillway_status",
    method: "status",
    description:
      "Overview of the running Spillway app: version, which jobs/uploads are running, sign-in status (booleans only, never credentials), transfer schedule, temp folder, data folder.",
  },
  {
    name: "spillway_list_jobs",
    method: "list_jobs",
    description:
      "All download jobs: id, name, Drive folder id, destination folder, last sync, completed file count and bytes, and whether each is running.",
  },
  {
    name: "spillway_job_detail",
    method: "job_detail",
    description:
      "One job in full: files by state (pending/downloading/complete/failed/skipped, with bytes), excluded and priority folders, recorded failures, and live progress.",
    props: jobId,
    required: ["job_id"],
  },
  {
    name: "spillway_progress",
    method: "progress",
    description:
      "Live counters for running jobs (or one job): files and bytes done/total, bytes copied from existing local copies (dedup) vs downloaded, speed, active/moving/waiting files, plus the in-flight file rows. With sample_seconds it also measures each file's speed over that long.",
    props: {
      job_id: { type: "integer", description: "Only this job. Omit for every running job." },
      sample_seconds: {
        type: "integer",
        description: "Measure per-file speed over this many seconds (0-10, default 0).",
      },
    },
  },
  {
    name: "spillway_watch",
    method: "progress",
    description:
      "Poll progress for a while and return the series, so you can see speed and movement over time without many calls. Returns compact samples, not full rows.",
    props: {
      job_id: { type: "integer", description: "Job to watch. Omit for every running job." },
      seconds: { type: "integer", description: `How long to watch (1-${MAX_WATCH_SECONDS}, default 30).` },
      interval_seconds: { type: "integer", description: "Gap between samples (2-30, default 5)." },
    },
  },
  {
    name: "spillway_folder_rows",
    method: "folder_rows",
    description: "Per-folder totals for a job: files, size, bytes done, and counts complete/failed/downloading/skipped.",
    props: jobId,
    required: ["job_id"],
  },
  {
    name: "spillway_file_rows",
    method: "file_rows",
    description:
      "Files of a job with state, size and bytes on disk, in-flight ones first. Filter by folder, state (pending, downloading, complete, failed, skipped) or a name search; paged.",
    props: {
      ...jobId,
      folder: { type: "string", description: "Only this folder (Drive-relative, '' for the top)." },
      state: { type: "string", description: "pending | downloading | complete | failed | skipped" },
      search: { type: "string", description: "Case-insensitive part of the file path." },
      limit: { type: "integer", description: "Rows per page (default 200, max 2000)." },
      offset: { type: "integer", description: "Rows to skip." },
    },
    required: ["job_id"],
  },
  {
    name: "spillway_failures",
    method: "failures",
    description: "Files that failed in a job's last full run, with the error and whether waiting could plausibly fix it.",
    props: jobId,
    required: ["job_id"],
  },
  {
    name: "spillway_check_space",
    method: "check_space",
    description: "Free space where a job lands (and in the temp folder) against what it still has to fetch; also whether the destination is a slow hard/USB drive.",
    props: jobId,
    required: ["job_id"],
  },
  {
    name: "spillway_plan_summary",
    method: "plan_summary",
    description:
      "What the planner decided for recent runs, read from the log: how many files to download from Drive, copy from an existing local copy (dedup), skip, move. Use this when 'it is not downloading' - dedup copies look different from downloads.",
    props: { job_id: { type: "integer", description: "Only this job." }, max: { type: "integer", description: "How many plans (default 5)." } },
  },
  {
    name: "spillway_logs",
    method: "logs",
    description: "Tail of Spillway's log (%APPDATA%\\Spillway\\spillway.log.<date>), with anything credential-like masked. Filter by text and level.",
    props: {
      lines: { type: "integer", description: "How many lines (default 100, max 1000)." },
      grep: { type: "string", description: "Only lines containing this text (case-insensitive)." },
      level: { type: "string", description: "ERROR | WARN | INFO | DEBUG" },
      date: { type: "string", description: "A specific day, YYYY-MM-DD. Default: newest." },
    },
  },
  {
    name: "spillway_settings_get",
    method: "settings_get",
    description:
      "All settings: connections, segment sizes, rate limit, download order, schedule, keep-awake, notifications, proxy (no password), temp folder, files moved at once.",
  },
  {
    name: "spillway_library",
    method: "library",
    description: "The library: every download job and every upload with their totals.",
  },
  {
    name: "spillway_uploads",
    method: "uploads",
    description: "Uploads to Google Drive with progress totals.",
  },
  {
    name: "spillway_upload_files",
    method: "upload_files",
    description: "Files of an upload with state and bytes sent.",
    props: uploadId,
    required: ["upload_id"],
  },
  {
    name: "spillway_operation",
    method: "operation",
    description:
      "Check (and optionally wait for) a background operation started by another tool: change_destination, verify_job, preview_link, relocate_job, start_upload.",
    props: { op_id: { type: "integer", description: "Operation id." }, ...wait },
    required: ["op_id"],
  },
  {
    name: "spillway_operations",
    method: "operations",
    description: "Recent background operations and their state.",
  },

  // -------------------------------------------------------- running a job
  {
    name: "spillway_start_job",
    method: "start_job",
    description:
      "Start or resume a job, exactly as the window's Start button does, so the app shows it running. Resumes partial files. Dedups against files other jobs already hold. Refuses if already running or outside the transfer schedule.",
    props: jobId,
    required: ["job_id"],
  },
  {
    name: "spillway_pause_job",
    method: "pause_job",
    description: "Pause a running job. Partial downloads are kept and resume later.",
    props: jobId,
    required: ["job_id"],
  },
  {
    name: "spillway_pause_all",
    method: "pause_all",
    description: "Pause every running download and upload (the tray's 'Pause all transfers').",
  },
  {
    name: "spillway_retry_file",
    method: "retry_file",
    description: "Put one cancelled or failed file back in the queue for the next start.",
    props: { ...jobId, rel_path: { type: "string", description: "The file's path inside the job, with '/'." } },
    required: ["job_id", "rel_path"],
  },
  {
    name: "spillway_retry_all_files",
    method: "retry_all_files",
    description: "Put every cancelled or failed file of a job back in the queue; returns how many. Then call spillway_start_job.",
    props: jobId,
    required: ["job_id"],
  },
  {
    name: "spillway_cancel_file",
    method: "cancel_file",
    description:
      "Stop one file and mark it skipped; its partial download is discarded. Needs the user's yes first.",
    props: { ...jobId, rel_path: { type: "string", description: "The file's path inside the job." }, ...confirm },
    required: ["job_id", "rel_path", "confirm"],
  },

  // ------------------------------------------------------ jobs and settings
  {
    name: "spillway_create_job",
    method: "create_job",
    description:
      "Add a download job for a Drive folder link. It does not start; call spillway_start_job. root must be a full path like H:\\Downloads\\Project.",
    props: {
      link: { type: "string", description: "Google Drive folder link." },
      root: { type: "string", description: "Destination folder, full path." },
      name: { type: "string", description: "Label (default 'Drive folder')." },
      excluded: { type: "array", items: { type: "string" }, description: "Folders to skip, Drive-relative." },
    },
    required: ["link", "root"],
  },
  {
    name: "spillway_preview_link",
    method: "preview_link",
    description: "Scan a Drive link without downloading: file/folder counts, size, errors, and the top of the folder tree. Can take minutes for a big folder.",
    props: { link: { type: "string", description: "Google Drive folder link." }, ...wait },
    required: ["link"],
    long: true,
  },
  {
    name: "spillway_set_exclusions",
    method: "set_exclusions",
    description: "Replace the folders a job skips (Drive-relative). The next run plans against the new set.",
    props: { ...jobId, excluded: { type: "array", items: { type: "string" }, description: "Complete list." } },
    required: ["job_id", "excluded"],
  },
  {
    name: "spillway_set_priorities",
    method: "set_priorities",
    description: "Replace the folders a job takes first on its next planning pass.",
    props: { ...jobId, paths: { type: "array", items: { type: "string" }, description: "Complete list." } },
    required: ["job_id", "paths"],
  },
  {
    name: "spillway_change_destination",
    method: "change_destination",
    description:
      "Point a job at a new folder (the window's Change folder). Pauses it, COPIES finished files and partial downloads into the new folder (same-size files already there are kept untouched), never deletes the old folder, repoints the job, and restarts it if it was running. Needs the user's yes first. Runs as a background operation.",
    props: { ...jobId, new_root: { type: "string", description: "New destination, full path (a local drive letter, not a network path)." }, ...confirm, ...wait },
    required: ["job_id", "new_root", "confirm"],
    long: true,
  },
  {
    name: "spillway_verify_job",
    method: "verify_job",
    description:
      "Check files on disk against the manifest and re-queue damaged ones. deep=true compares checksums (reads every byte; hours on a big library). The job must be paused. Background operation.",
    props: { ...jobId, deep: { type: "boolean", description: "Compare checksums (slow)." }, ...wait },
    required: ["job_id"],
    long: true,
  },
  {
    name: "spillway_settings_set",
    method: "settings_set",
    description:
      "Change some settings and leave the rest. 'changes' is an object using the names from spillway_settings_get, e.g. {\"file_concurrency\": 4, \"temp_dir\": \"D:\\\\Spillway temp\", \"rate_limit_mbps\": 0}. Unknown names are rejected. The proxy password cannot be set here. Applies from the next Start for running jobs.",
    props: { changes: { type: "object", description: "Setting name -> new value." } },
    required: ["changes"],
  },
  {
    name: "spillway_pause_upload",
    method: "pause_upload",
    description: "Pause a running upload.",
    props: uploadId,
    required: ["upload_id"],
  },
  {
    name: "spillway_stop_upload",
    method: "stop_upload",
    description: "Stop a running upload.",
    props: uploadId,
    required: ["upload_id"],
  },

  // ----------------------------------------------------------- destructive
  {
    name: "spillway_delete_job",
    method: "delete_job",
    description:
      "DESTRUCTIVE. Remove a job's tracking record and its temp parts; downloaded files stay. Refused unless the user has switched on 'Allow destructive actions' in Spillway's Settings AND you pass confirm after they said yes.",
    props: { ...jobId, ...confirm },
    required: ["job_id", "confirm"],
  },
  {
    name: "spillway_relocate_job",
    method: "relocate_job",
    description:
      "DESTRUCTIVE. Move a job's folder to a new place and DELETE the original (the old Library 'Move output folder'). For a safe copy use spillway_change_destination instead. Same two-step permission as spillway_delete_job.",
    props: { ...jobId, new_root: { type: "string", description: "New destination, full path." }, ...confirm, ...wait },
    required: ["job_id", "new_root", "confirm"],
    long: true,
  },
  {
    name: "spillway_create_upload",
    method: "create_upload",
    description:
      "OUTWARD-FACING. Register a local folder to upload to Google Drive. Same two-step permission as spillway_delete_job.",
    props: {
      local_root: { type: "string", description: "Local folder, full path." },
      dest_link: { type: "string", description: "Drive folder link; empty for the top of My Drive." },
      name: { type: "string", description: "Label." },
      ...confirm,
    },
    required: ["local_root", "confirm"],
  },
  {
    name: "spillway_start_upload",
    method: "start_upload",
    description: "OUTWARD-FACING. Send an upload's files to Google Drive. Same two-step permission as spillway_delete_job. Background operation.",
    props: { ...uploadId, ...confirm, ...wait },
    required: ["upload_id", "confirm"],
    long: true,
  },
  {
    name: "spillway_delete_upload",
    method: "delete_upload",
    description: "DESTRUCTIVE. Forget an upload record (nothing in Drive or on disk is touched). Same two-step permission as spillway_delete_job.",
    props: { ...uploadId, ...confirm },
    required: ["upload_id", "confirm"],
  },
];

// ------------------------------------------------------------------ endpoint

export class BridgeError extends Error {}

interface Endpoint {
  port: number;
  token: string;
}

function dataDir(): string {
  if (process.env.SPILLWAY_DATA_DIR) return process.env.SPILLWAY_DATA_DIR;
  // Matches app_state::data_dir on macOS; Windows keeps %APPDATA%\Spillway.
  if (process.platform === "darwin" && process.env.HOME) {
    return join(process.env.HOME, "Library", "Application Support", "Spillway");
  }
  return join(process.env.APPDATA ?? ".", "Spillway");
}

async function readEndpoint(): Promise<Endpoint> {
  let raw: string;
  try {
    raw = await readFile(join(dataDir(), "control.json"), "utf8");
  } catch {
    throw new BridgeError(
      "Spillway is not accepting control: it is not running, or 'Allow Claude control' is off. " +
        "Ask the user to open Spillway and switch it on in Settings > Claude control.",
    );
  }
  try {
    const parsed = JSON.parse(raw) as Partial<Endpoint>;
    if (typeof parsed.port === "number" && typeof parsed.token === "string") {
      return { port: parsed.port, token: parsed.token };
    }
  } catch {
    // fall through to the error below
  }
  throw new BridgeError("Spillway's control.json is unreadable. Ask the user to switch Claude control off and on in Settings.");
}

/** One call to the app. Throws BridgeError with a message that is safe to show. */
export async function rpc(method: string, params: Record<string, Json> = {}): Promise<Json> {
  const { port, token } = await readEndpoint();
  let response: Response;
  try {
    response = await fetch(`http://127.0.0.1:${port}/rpc`, {
      method: "POST",
      headers: { "content-type": "application/json", authorization: `Bearer ${token}` },
      body: JSON.stringify({ method, params }),
      signal: AbortSignal.timeout(60_000),
      // The endpoint never redirects; one that did would be sending the token elsewhere.
      redirect: "error",
    });
  } catch {
    throw new BridgeError(
      "Could not reach Spillway. If it was restarted, its control switch may be off; ask the user to check Settings > Claude control.",
    );
  }
  if (response.status === 401 || response.status === 403) {
    throw new BridgeError("Spillway refused the request (stale token?). Try again; if it persists the app was restarted with control off.");
  }
  if (!response.ok) throw new BridgeError(`Spillway answered HTTP ${response.status}.`);
  const body = (await response.json()) as { ok: boolean; result?: Json; error?: string };
  if (!body.ok) throw new BridgeError(body.error ?? "Spillway reported an error.");
  return body.result ?? null;
}

// ------------------------------------------------------------------- calling

function asRecord(v: unknown): Record<string, Json> {
  return v && typeof v === "object" && !Array.isArray(v) ? (v as Record<string, Json>) : {};
}

/** Follow a background operation for a short while, then hand back what we have. */
async function settle(started: Json, waitSeconds: number): Promise<Json> {
  const op = asRecord(asRecord(started).op_id !== undefined ? started : asRecord(started).operation);
  if (typeof op.op_id !== "number") return started;
  const finished = await rpc("operation", { op_id: op.op_id, wait_seconds: Math.min(25, waitSeconds) });
  return { started: asRecord(started), operation: finished };
}

function validate(tool: Tool, args: Record<string, Json>): string | null {
  const props = tool.props ?? {};
  for (const key of tool.required ?? []) {
    if (args[key] === undefined || args[key] === null) return `'${key}' is required`;
  }
  for (const [key, value] of Object.entries(args)) {
    const spec = props[key];
    if (!spec) return `unknown argument '${key}'`;
    const kind = Array.isArray(value) ? "array" : value === null ? "null" : typeof value;
    const ok =
      spec.type === "integer" ? Number.isInteger(value) : spec.type === "number" ? kind === "number" : kind === spec.type;
    if (!ok) return `'${key}' must be ${spec.type}`;
  }
  return null;
}

async function watch(args: Record<string, Json>): Promise<Json> {
  const seconds = Math.min(MAX_WATCH_SECONDS, Math.max(1, Number(args.seconds ?? 30)));
  const gap = Math.min(30, Math.max(2, Number(args.interval_seconds ?? 5)));
  const params: Record<string, Json> = args.job_id === undefined ? {} : { job_id: args.job_id };
  const samples: Json[] = [];
  const end = Date.now() + seconds * 1000;
  for (;;) {
    let now: { jobs?: Array<Record<string, Json>> };
    try {
      now = (await rpc("progress", params)) as typeof now;
    } catch (e) {
      // Keep what was seen so far; a single failed poll should not discard it.
      if (samples.length === 0) throw e;
      return { samples, stopped: e instanceof BridgeError ? e.message : "poll failed" };
    }
    samples.push({
      at: new Date().toISOString(),
      jobs: (now.jobs ?? []).map((j) => {
        const rows = Array.isArray(j.in_flight) ? (j.in_flight as Array<Record<string, Json>>) : [];
        return {
          job_id: j.job_id,
          running: j.running,
          progress: j.progress,
          in_flight: rows.map((r) => ({ path: r.path, state: r.state, done: r.done, size: r.size })),
        };
      }),
    });
    if (Date.now() + gap * 1000 > end) break;
    await new Promise((resolve) => setTimeout(resolve, gap * 1000));
  }
  return { samples };
}

export async function callTool(name: string, rawArgs: unknown): Promise<Json> {
  const tool = TOOLS.find((t) => t.name === name);
  if (!tool) throw new BridgeError(`unknown tool '${name}'`);
  const args = asRecord(rawArgs);
  const problem = validate(tool, args);
  if (problem) throw new BridgeError(`${name}: ${problem}`);

  if (tool.name === "spillway_watch") return watch(args);

  const { wait_seconds, ...params } = args;
  const waitSeconds = typeof wait_seconds === "number" ? wait_seconds : DEFAULT_WAIT_SECONDS;
  const result = await rpc(tool.method, tool.method === "operation" ? args : params);
  return tool.long ? settle(result, waitSeconds) : result;
}

// ---------------------------------------------------------------------- MCP

function schemaFor(tool: Tool) {
  return {
    type: "object",
    properties: tool.props ?? {},
    required: tool.required ?? [],
    additionalProperties: false,
  };
}

interface Request {
  jsonrpc: "2.0";
  id?: number | string;
  method: string;
  params?: Record<string, unknown>;
}

export async function handle(req: Request): Promise<Record<string, unknown> | null> {
  // A request without an id is a notification: it gets no answer, and it must
  // not be able to run a tool whose result nobody will see.
  if (req.id === undefined && req.method === "tools/call") return null;
  const reply = (result: unknown) => ({ jsonrpc: "2.0", id: req.id, result });
  const fail = (code: number, message: string) => ({ jsonrpc: "2.0", id: req.id, error: { code, message } });

  switch (req.method) {
    case "initialize":
      return reply({
        protocolVersion: PROTOCOL_VERSION,
        capabilities: { tools: {} },
        serverInfo: SERVER_INFO,
        instructions:
          "Controls the running Spillway Google Drive downloader. Everything acts on the live app the user can see. " +
          "Never ask for or print credentials. Destructive tools need the user's yes in chat and a switch in Spillway's Settings.",
      });
    case "ping":
      return reply({});
    case "tools/list":
      return reply({
        tools: TOOLS.map((t) => ({ name: t.name, description: t.description, inputSchema: schemaFor(t) })),
      });
    case "tools/call": {
      const name = String(req.params?.name ?? "");
      try {
        const result = await callTool(name, req.params?.arguments);
        return reply({ content: [{ type: "text", text: JSON.stringify(result, null, 2) }] });
      } catch (e) {
        const message = e instanceof BridgeError ? e.message : "Unexpected bridge error.";
        return reply({ isError: true, content: [{ type: "text", text: message }] });
      }
    }
    default:
      // Notifications (no id) get no answer; anything else is unsupported.
      return req.id === undefined ? null : fail(-32601, `method not found: ${req.method}`);
  }
}

function main() {
  const lines = createInterface({ input: process.stdin });
  lines.on("line", (line) => {
    if (!line.trim()) return;
    const send = (m: unknown) => process.stdout.write(JSON.stringify(m) + "\n");
    let req: Request;
    try {
      req = JSON.parse(line) as Request;
    } catch {
      send({ jsonrpc: "2.0", id: null, error: { code: -32700, message: "parse error" } });
      return;
    }
    if (!req || typeof req !== "object" || typeof req.method !== "string") {
      send({ jsonrpc: "2.0", id: null, error: { code: -32600, message: "invalid request" } });
      return;
    }
    handle(req)
      .then((res) => {
        if (res) send(res);
      })
      .catch(() => send({ jsonrpc: "2.0", id: req.id ?? null, error: { code: -32603, message: "internal error" } }));
  });
}

if (import.meta.main) main();
