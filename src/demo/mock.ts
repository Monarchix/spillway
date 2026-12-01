/**
 * Demo mode: the UI running in a plain browser with made-up data, for
 * screenshots and design work. Only loaded when Vite runs in demo mode
 * (`npm run demo`); a normal build never includes this file.
 *
 * Pick a state with the address: ?demo=<scenario>[&flag=1…]
 *   scenario: fresh | empty | full | running | finished
 *   flags:    perm=0     signed in, but without upload permission
 *             resume=1   a transfer was interrupted last time
 *             clip=1     a Drive link is on the clipboard
 *             warn=1     hard-drive destination, not enough space, outside the schedule
 *             scan=slow  the Add-link scan never finishes
 *
 * Everything here is invented. No real folder, account or path appears.
 */
import { mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import { emit } from "@tauri-apps/api/event";

import type {
  ControlStatus,
  FailureRow,
  FileRow,
  FolderRow,
  JobProgressEvent,
  JobView,
  LocalEntry,
  ScanPreview,
  Settings,
  SetupStatus,
  SpaceCheck,
  TreeNode,
  UploadFileRow,
  UploadProgressEvent,
  UploadView,
} from "../api";

const q = new URLSearchParams(location.search);
const scenario = q.get("demo") || "full";
const flag = (name: string) => q.get(name);

const GB = 1024 ** 3;
const MB = 1024 ** 2;
const HOME = "C:\\Users\\you";
const hasData = scenario === "full" || scenario === "running" || scenario === "finished";

const hoursAgo = (h: number) => new Date(Date.now() - h * 3_600_000).toISOString();

// ── Account ────────────────────────────────────────────────────────────────

function setup(): SetupStatus {
  if (scenario === "fresh") {
    return { has_client: false, signed_in: false, has_api_key: false, can_upload: false };
  }
  return { has_client: true, signed_in: true, has_api_key: true, can_upload: flag("perm") !== "0" };
}

// ── Library ────────────────────────────────────────────────────────────────

let jobs: JobView[] = hasData
  ? [
      {
        id: 1,
        name: "Project Assets",
        drive_id: "demo-folder-0001",
        root_path: `${HOME}\\Downloads\\Project Assets`,
        last_sync_at: hoursAgo(2),
        file_count: 1284,
        total_bytes: 86.4 * GB,
      },
      {
        id: 2,
        name: "Client Photos",
        drive_id: "demo-folder-0002",
        root_path: `${HOME}\\Pictures\\Client Photos`,
        last_sync_at: hoursAgo(26),
        file_count: 3120,
        total_bytes: 212.7 * GB,
      },
      {
        id: 3,
        name: "Conference Footage",
        drive_id: "demo-folder-0003",
        root_path: `${HOME}\\Videos\\Conference Footage`,
        last_sync_at: hoursAgo(190),
        file_count: 412,
        total_bytes: 640.2 * GB,
      },
      {
        id: 4,
        name: "Brand Guidelines",
        drive_id: "demo-folder-0004",
        root_path: `${HOME}\\Documents\\Brand Guidelines`,
        last_sync_at: null,
        file_count: 48,
        total_bytes: 1.2 * GB,
      },
    ]
  : [];

// ── Transfers ──────────────────────────────────────────────────────────────

const FOLDERS: { folder: string; files: number; size: number }[] = [
  { folder: "", files: 6, size: 0.2 * GB },
  { folder: "Audio", files: 96, size: 4.1 * GB },
  { folder: "Documents", files: 58, size: 0.4 * GB },
  { folder: "Footage/Day 1", files: 142, size: 31.6 * GB },
  { folder: "Footage/Day 2", files: 167, size: 36.9 * GB },
  { folder: "Stills/Raw", files: 610, size: 11.8 * GB },
  { folder: "Stills/Selects", files: 205, size: 1.4 * GB },
];

/** How far along each folder is, per scenario. */
const DONE: Record<string, number[]> = {
  full: [1, 1, 1, 1, 1, 1, 1],
  running: [1, 1, 1, 0.82, 0.31, 0.08, 0],
  finished: [1, 1, 1, 1, 0.97, 1, 0.99],
};

const startedAt = Date.now();
/** Bytes the pretend engine has moved since the page opened. */
const moved = () => (scenario === "running" ? ((Date.now() - startedAt) / 1000) * 92 * MB : 0);

function folderRows(): FolderRow[] {
  const ratios = DONE[scenario] ?? DONE.full;
  return FOLDERS.map((f, i) => {
    const r = ratios[i];
    const failed = scenario === "finished" ? (i === 4 ? 2 : i === 6 ? 1 : 0) : 0;
    const skipped = scenario === "finished" && i === 4 ? 3 : 0;
    const downloading = scenario === "running" ? (i === 3 ? 1 : i === 4 ? 2 : i === 5 ? 1 : 0) : 0;
    const complete = Math.max(0, Math.floor(f.files * r) - failed - skipped);
    return {
      folder: f.folder,
      files: f.files,
      size: f.size,
      done: Math.min(f.size, f.size * r + (downloading > 0 ? moved() / 4 : 0)),
      complete: r === 1 && failed + skipped === 0 ? f.files : complete,
      failed,
      downloading,
      skipped,
    };
  });
}

const IN_FLIGHT: { path: string; size: number; at: number; pace: number }[] = [
  { path: "Footage/Day 1/A-cam interview 04.mov", size: 6.4 * GB, at: 0.71, pace: 34 },
  { path: "Footage/Day 2/B-cam wide 01.mov", size: 4.8 * GB, at: 0.38, pace: 27 },
  { path: "Footage/Day 2/Drone pass 03.mp4", size: 2.2 * GB, at: 0.12, pace: 19 },
  { path: "Stills/Raw/IMG_0412.dng", size: 62 * MB, at: 0.55, pace: 12 },
];

const FAILED_FILES = [
  "Footage/Day 2/B-cam wide 07.mov",
  "Footage/Day 2/Timelapse sunset.mp4",
  "Stills/Selects/Cover option 3.psd",
];

function fileRows(folder: string | null, state: string | null): FileRow[] {
  const row = (path: string, size: number, st: string, done = 0): FileRow => ({
    path,
    size,
    state: st,
    done,
    drive_id: "demo-file",
  });
  if (state === "downloading") {
    if (scenario !== "running") return [];
    const secs = (Date.now() - startedAt) / 1000;
    return IN_FLIGHT.map((f) =>
      row(f.path, f.size, "downloading", Math.min(f.size * 0.98, f.size * f.at + secs * f.pace * MB)),
    );
  }
  if (state === "failed") {
    return scenario === "finished" ? FAILED_FILES.map((p, i) => row(p, (0.9 + i) * GB, "failed", i === 0 ? 0.4 * GB : 0)) : [];
  }
  if (state === "skipped") {
    return scenario === "finished"
      ? ["Proxy 01.mp4", "Proxy 02.mp4", "Proxy 03.mp4"].map((n) => row(`Footage/Day 2/${n}`, 210 * MB, "skipped"))
      : [];
  }
  if (folder === null) {
    return FOLDERS.flatMap((f) => fileRows(f.folder, null));
  }
  const prefix = folder ? `${folder}/` : "";
  const ext = folder.startsWith("Footage") ? "mov" : folder.startsWith("Stills") ? "dng" : folder === "Audio" ? "wav" : "pdf";
  const base = folder.startsWith("Footage") ? "Clip" : folder.startsWith("Stills") ? "IMG" : folder === "Audio" ? "Take" : "Notes";
  const index = FOLDERS.findIndex((f) => f.folder === folder);
  const ratio = (DONE[scenario] ?? DONE.full)[index] ?? 1;
  return Array.from({ length: 14 }, (_, i) => {
    const size = (ext === "mov" ? 1.8 * GB : ext === "dng" ? 58 * MB : ext === "wav" ? 44 * MB : 3 * MB) * (1 + (i % 5) * 0.17);
    const st = i / 14 < ratio ? "complete" : "pending";
    return row(`${prefix}${base} ${String(i + 1).padStart(2, "0")}.${ext}`, size, st, st === "complete" ? size : 0);
  });
}

function failures(): FailureRow[] {
  if (scenario !== "finished") return [];
  return [
    {
      path: FAILED_FILES[0],
      error: "Google has paused downloads of this file for a while because many people fetched it today. It usually opens again within 24 hours.",
      retryable: true,
      at: hoursAgo(1),
    },
    {
      path: FAILED_FILES[1],
      error: "Google has paused downloads of this file for a while because many people fetched it today. It usually opens again within 24 hours.",
      retryable: true,
      at: hoursAgo(1),
    },
    {
      path: FAILED_FILES[2],
      error: "The owner has turned off downloading for this file. Ask them to allow it, or leave it unticked.",
      retryable: false,
      at: hoursAgo(1),
    },
  ];
}

function space(): SpaceCheck {
  const warn = flag("warn") === "1";
  return {
    free_bytes: warn ? 12 * GB : 900 * GB,
    needed_bytes: 48 * GB,
    enough: !warn,
    temp_free_bytes: null,
    temp_needed_bytes: 0,
    temp_enough: true,
    dest_drive: warn ? "hdd" : "ssd",
    temp_set: false,
  };
}

let beat = 0;
function jobProgress(jobId: number): JobProgressEvent {
  const rows = folderRows();
  const total = rows.reduce((n, f) => n + f.size, 0);
  const done = rows.reduce((n, f) => n + f.done, 0);
  const running = scenario === "running";
  return {
    job_id: jobId,
    total_files: rows.reduce((n, f) => n + f.files, 0),
    done_files: rows.reduce((n, f) => n + f.complete, 0),
    total_bytes: total,
    done_bytes: done,
    local_total: 0,
    local_done: 0,
    // A believable wobble, so the sparkline is not a flat line.
    bytes_per_sec: running ? (84 + Math.sin(++beat / 5) * 11 + Math.sin(beat / 1.7) * 5 + (beat % 23 === 0 ? -22 : 0)) * MB : 0,
    active_files: running ? 4 : 0,
    moving_files: 0,
    waiting_files: 0,
  };
}

// ── Add link ───────────────────────────────────────────────────────────────

function file(path: string, size: number, kind: TreeNode["kind"], junk = false): TreeNode {
  return { path, name: path.split("/").pop() ?? path, isFolder: false, size, fileCount: 1, kind, junk, children: [] };
}
function folder(path: string, children: TreeNode[]): TreeNode {
  return {
    path,
    name: path.split("/").pop() ?? path,
    isFolder: true,
    size: children.reduce((n, c) => n + c.size, 0),
    fileCount: children.reduce((n, c) => n + c.fileCount, 0),
    kind: "folder",
    junk: false,
    children,
  };
}

function previewTree(): TreeNode {
  const clips = (dir: string, n: number, base: number) =>
    Array.from({ length: n }, (_, i) => file(`${dir}/Clip ${String(i + 1).padStart(2, "0")}.mov`, (base + (i % 4) * 0.45) * GB, "video"));
  const top = folder("Project Assets", [
    folder("Project Assets/Audio", [
      file("Project Assets/Audio/Interview room tone.wav", 48 * MB, "audio"),
      file("Project Assets/Audio/Voiceover take 3.wav", 126 * MB, "audio"),
      file("Project Assets/Audio/Music bed.wav", 88 * MB, "audio"),
    ]),
    folder("Project Assets/Documents", [
      file("Project Assets/Documents/Shot list.pdf", 2.4 * MB, "document"),
      file("Project Assets/Documents/Schedule.xlsx", 0.4 * MB, "document"),
      file("Project Assets/Documents/Release forms.zip", 18 * MB, "archive"),
    ]),
    folder("Project Assets/Footage", [
      folder("Project Assets/Footage/Day 1", clips("Project Assets/Footage/Day 1", 5, 1.6)),
      folder("Project Assets/Footage/Day 2", [
        ...clips("Project Assets/Footage/Day 2", 4, 2.3),
        file("Project Assets/Footage/Day 2/._Clip 01.mov", 4096, "other", true),
        file("Project Assets/Footage/Day 2/.DS_Store", 6148, "other", true),
      ]),
    ]),
    folder("Project Assets/Stills", [
      file("Project Assets/Stills/Cover option 1.psd", 412 * MB, "image"),
      file("Project Assets/Stills/Cover option 2.psd", 398 * MB, "image"),
      file("Project Assets/Stills/Team portrait.jpg", 14 * MB, "image"),
      file("Project Assets/Stills/Location scout.jpg", 9 * MB, "image"),
    ]),
  ]);
  return { ...folder("", [top]), name: "" };
}

function preview(): ScanPreview {
  const tree = previewTree();
  return {
    drive_id: "demo-folder-0001",
    resource_key: null,
    folders: 7,
    files: tree.fileCount,
    bytes: tree.size,
    google_docs: 3,
    skipped: 1,
    errors: [],
    tree,
  };
}

/** Pretend the Audio folder and Day 1 are on disk already, one of them half-copied. */
function localEntries(): LocalEntry[] {
  const out: LocalEntry[] = [];
  const walk = (n: TreeNode) => {
    if (!n.isFolder) {
      if (n.path.includes("/Audio/") || n.path.includes("/Day 1/")) {
        const partial = n.path.endsWith("Clip 05.mov");
        out.push({ rel: n.path, name: n.name, size: partial ? Math.floor(n.size / 3) : n.size });
      }
    }
    n.children.forEach(walk);
  };
  walk(previewTree());
  return out;
}

// ── Uploads ────────────────────────────────────────────────────────────────

function uploads(): UploadView[] {
  if (!hasData) return [];
  const sent = scenario === "running" ? 41.2 * GB + moved() / 3 : 0;
  const list: UploadView[] = [
    {
      id: 1,
      name: "Client Photos",
      local_root: `${HOME}\\Pictures\\Client Photos`,
      picked_files: null,
      dest_id: "demo-dest-0001",
      dest_name: "Deliveries",
      last_run_at: hoursAgo(0.2),
      files: 840,
      bytes: 96.3 * GB,
      complete: scenario === "running" ? 312 : 840,
      sent: scenario === "running" ? sent : 96.3 * GB,
      failed: 0,
    },
    {
      id: 2,
      name: "Conference Footage",
      local_root: `${HOME}\\Videos\\Conference Footage`,
      picked_files: null,
      dest_id: "demo-dest-0002",
      dest_name: "Archive 2026",
      last_run_at: hoursAgo(30),
      files: 412,
      bytes: 640.2 * GB,
      complete: 187,
      sent: 301.5 * GB,
      failed: 2,
    },
    {
      id: 3,
      name: "Invoices",
      local_root: `${HOME}\\Documents\\Invoices`,
      picked_files: 12,
      dest_id: "root",
      dest_name: "",
      last_run_at: null,
      files: 0,
      bytes: 0,
      complete: 0,
      sent: 0,
      failed: 0,
    },
  ];
  return list.filter((u) => !removedUploads.has(u.id));
}
const removedUploads = new Set<number>();

function uploadProgress(): UploadProgressEvent {
  const u = uploads()[0];
  return {
    upload_id: 1,
    phase: "uploading",
    total_files: u.files,
    done_files: u.complete,
    total_bytes: u.bytes,
    done_bytes: u.sent,
    bytes_per_sec: (31 + Math.sin(Date.now() / 1400) * 4) * MB,
    active_files: 3,
    already_there: 118,
  };
}

function uploadFileRows(id: number): UploadFileRow[] {
  const states: UploadFileRow["state"][] =
    id === 2
      ? ["complete", "complete", "failed", "complete", "pending", "failed", "pending", "pending"]
      : scenario === "running"
        ? ["complete", "complete", "uploading", "uploading", "uploading", "pending", "pending", "pending"]
        : ["complete"];
  return Array.from({ length: 40 }, (_, i) => {
    const state = states[Math.min(i, states.length - 1)] ?? "pending";
    const size = (id === 2 ? 1.4 * GB : 96 * MB) * (1 + (i % 4) * 0.2);
    return {
      path: id === 2 ? `Day ${1 + (i % 3)}/Session ${String(i + 1).padStart(2, "0")}.mp4` : `Selects/IMG_${String(1200 + i)}.jpg`,
      size,
      state,
      sent: state === "complete" ? size : state === "uploading" ? size * (0.2 + i * 0.15) : state === "failed" ? size * 0.4 : 0,
      error: state === "failed" ? "Drive closed the connection part-way through. The next run continues from where it stopped." : null,
    };
  });
}

// ── Settings ───────────────────────────────────────────────────────────────

let settings: Settings = {
  file_concurrency: 4,
  segment_concurrency: 4,
  segment_size_mb: 16,
  split_threshold_mb: 64,
  export_pdf: false,
  rate_limit_mbps: 0,
  download_order: "name",
  schedule_enabled: false,
  schedule_start_hour: 1,
  schedule_end_hour: 7,
  keep_awake: true,
  notify_on_finish: true,
  proxy_mode: "system",
  proxy_host: "",
  proxy_port: 0,
  proxy_username: "",
  proxy_has_password: false,
  temp_dir: "",
  moves_at_once: 1,
};

let control: ControlStatus = { enabled: true, allow_destructive: false, port: 47821 };

const LOG = [
  "09:12:04  INFO  sync started: Project Assets (1,284 files, 86.4 GB)",
  "09:12:05  INFO  plan: 4 files at once, 4 chunks each, 16 MB chunks",
  "09:12:41  INFO  done: Audio/Take 01.wav (44.0 MB)",
  "09:13:02  INFO  done: Audio/Take 02.wav (51.5 MB)",
  "09:14:37  WARN  retry 1 of 5: Footage/Day 1/Clip 03.mov (connection reset)",
  "09:15:10  INFO  done: Footage/Day 1/Clip 03.mov (2.4 GB)",
  "09:31:55  WARN  download quota reached for Footage/Day 2/B-cam wide 07.mov; will try again later",
  "09:48:20  INFO  sync finished: 1,281 downloaded, 3 failed",
].join("\n");

// ── Wiring ─────────────────────────────────────────────────────────────────

const never = () => new Promise<never>(() => {});
const later = <T,>(value: T, ms: number) => new Promise<T>((resolve) => setTimeout(() => resolve(value), ms));

export function installDemo(): void {
  mockWindows("main");

  if (flag("clip") === "1") {
    // The app reads the clipboard when the window regains focus.
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: {
        readText: async () => "https://drive.google.com/drive/folders/demo-folder-0005",
        writeText: async () => {},
      },
    });
    setTimeout(() => window.dispatchEvent(new Event("focus")), 500);
  }

  mockIPC(
    (cmd, args) => {
      const a = (args ?? {}) as Record<string, unknown>;
      switch (cmd) {
        case "setup_status":
          return setup();
        case "list_jobs":
          return jobs;
        case "interrupted_jobs":
          return flag("resume") === "1" && hasData
            ? [{ id: 2, name: "Client Photos", resumable_bytes: 148.3 * GB }]
            : [];
        case "job_failures":
          return a.jobId === 1 ? failures() : [];
        case "check_space":
          return space();
        case "get_job_priorities":
          return scenario === "running" ? ["Footage/Day 2"] : [];
        case "job_folder_rows":
          return folderRows();
        case "job_file_rows":
          return fileRows((a.folder as string | null) ?? null, (a.fileState as string | null) ?? null);
        case "active_paths":
          return [];
        case "sync_job": {
          const id = a.jobId as number;
          if (scenario === "running") {
            const tick = () => void emit("job-progress", jobProgress(id));
            // A minute of history up front, so the speed graph is there at once.
            for (let i = 0; i < 40; i++) setTimeout(tick, 20 + i * 12);
            setInterval(tick, 1000);
            return never();
          }
          return later(
            {
              downloaded: 0,
              skipped: 1281,
              moved: 0,
              deduped: 0,
              redownloaded: 0,
              gone: [],
              failures: failures().map((f) => ({ path: f.path, error: f.error })),
            },
            300,
          );
        }
        case "delete_job":
          jobs = jobs.filter((j) => j.id !== a.jobId);
          return null;
        case "verify_job":
          return later(
            {
              checked: 1284,
              ok: 1282,
              deep: false,
              damaged: [
                { rel_path: "Footage/Day 1/Clip 09.mov", damage: "wrong_size", expected_size: 2.1 * GB, actual_size: 0.7 * GB },
                { rel_path: "Stills/Raw/IMG_0033.dng", damage: "missing", expected_size: 58 * MB, actual_size: 0 },
              ],
            },
            250,
          );
        case "preview_link":
          if (flag("scan") === "slow") {
            let n = 0;
            setInterval(() => {
              n += 1;
              void emit("scan-progress", { folders: 3 + n, files: 140 + n * 61, bytes: (9 + n * 2.3) * GB, google_docs: Math.min(n, 3) });
            }, 300);
            return never();
          }
          return later(preview(), 150);
        case "scan_local_folder":
          return later(localEntries(), 150);
        case "create_job":
          return 1;
        case "get_settings":
          return settings;
        case "set_settings":
          settings = { ...(a.settings as Settings), proxy_password: undefined };
          return null;
        case "test_proxy":
          return later("Reached Google in 212 ms through the system proxy.", 200);
        case "control_status":
          return control;
        case "set_control":
          control = { enabled: Boolean(a.enabled), allow_destructive: Boolean(a.allowDestructive), port: a.enabled ? 47821 : null };
          return control;
        case "data_folder":
          return `${HOME}\\AppData\\Roaming\\Spillway`;
        case "recent_log":
          return LOG;
        case "list_uploads":
          return uploads();
        case "running_uploads":
          return scenario === "running" ? [1] : [];
        case "upload_file_rows":
          return uploadFileRows(a.uploadId as number);
        case "start_upload":
          return never();
        case "delete_upload":
          removedUploads.add(a.uploadId as number);
          return null;
        case "save_api_key":
        case "save_client_credentials":
        case "sign_in":
        case "sign_out":
          return later(null, 150);
        default:
          return null;
      }
    },
    { shouldMockEvents: true },
  );

  if (scenario === "running") {
    setInterval(() => void emit("upload-progress", uploadProgress()), 1000);
    setTimeout(() => void emit("upload-progress", uploadProgress()), 300);
  }
  // A finished run leaves its totals on screen.
  if (scenario === "finished") {
    setInterval(() => void emit("job-progress", jobProgress(1)), 700);
  }
  if (flag("warn") === "1") {
    setTimeout(() => void emit("schedule-window", false), 600);
  }
}
