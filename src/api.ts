/**
 * Typed wrappers over the Tauri command surface.
 *
 * Every call the UI makes goes through here, so the shape of the Rust API is
 * described in exactly one place.
 */
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

export interface SetupStatus {
  has_client: boolean;
  signed_in: boolean;
  has_api_key: boolean;
  /** Signed in and granted write access. Older sign-ins are read-only. */
  can_upload: boolean;
}

export interface UploadView {
  id: number;
  name: string;
  local_root: string;
  /** Count of hand-picked files, or null when the whole folder is uploaded. */
  picked_files: number | null;
  dest_id: string;
  dest_name: string;
  last_run_at: string | null;
  files: number;
  bytes: number;
  complete: number;
  /** Confirmed by Drive, including partial progress of unfinished files. */
  sent: number;
  failed: number;
}

export type UploadPhase = "comparing" | "creating_folders" | "uploading";

export interface UploadProgressEvent {
  upload_id: number;
  phase: UploadPhase;
  total_files: number;
  done_files: number;
  total_bytes: number;
  done_bytes: number;
  bytes_per_sec: number;
  active_files: number;
  already_there: number;
}

export interface UploadFileRow {
  path: string;
  size: number;
  state: "pending" | "uploading" | "complete" | "failed" | "skipped";
  sent: number;
  error: string | null;
}

export interface UploadResult {
  failures: { path: string; error: string }[];
  /** Ended by Pause or Stop rather than by running out of files. */
  interrupted: boolean;
}

export interface JobView {
  id: number;
  name: string;
  drive_id: string;
  root_path: string;
  last_sync_at: string | null;
  file_count: number;
  total_bytes: number;
}

export type MediaKind =
  | "folder"
  | "video"
  | "image"
  | "audio"
  | "document"
  | "archive"
  | "other";

/** Mirrors `drive::tree::TreeNode`, which serializes as camelCase. */
export interface TreeNode {
  path: string;
  name: string;
  isFolder: boolean;
  size: number;
  fileCount: number;
  kind: MediaKind;
  /** Sidecar files other systems leave behind (`._foo`, `.DS_Store`). */
  junk: boolean;
  children: TreeNode[];
}

export interface ScanPreview {
  drive_id: string;
  resource_key: string | null;
  folders: number;
  files: number;
  bytes: number;
  google_docs: number;
  skipped: number;
  errors: string[];
  tree: TreeNode;
}

export interface ScanProgressEvent {
  folders: number;
  files: number;
  bytes: number;
  google_docs: number;
}

export interface JobProgressEvent {
  job_id: number;
  total_files: number;
  done_files: number;
  total_bytes: number;
  done_bytes: number;
  /** Bytes copied from a copy the library already holds instead of fetched from Drive. */
  local_total: number;
  local_done: number;
  bytes_per_sec: number;
  active_files: number;
  /** Of `active_files`, those downloaded and copying out of the temp folder now… */
  moving_files: number;
  /** …and those waiting for their turn to. */
  waiting_files: number;
}

export interface SyncResult {
  downloaded: number;
  skipped: number;
  moved: number;
  deduped: number;
  redownloaded: number;
  gone: string[];
  failures: { path: string; error: string }[];
}

export interface Settings {
  file_concurrency: number;
  segment_concurrency: number;
  segment_size_mb: number;
  split_threshold_mb: number;
  export_pdf: boolean;
  /** Megabits per second, matching how an internet plan is sold. 0 is uncapped. */
  rate_limit_mbps: number;
  /** Which files are taken first. */
  download_order: DownloadOrder;
  schedule_enabled: boolean;
  schedule_start_hour: number;
  schedule_end_hour: number;
  keep_awake: boolean;
  notify_on_finish: boolean;
  proxy_mode: ProxyMode;
  proxy_host: string;
  proxy_port: number;
  proxy_username: string;
  /** Write-only: sent when changed, never returned. Empty keeps the stored one. */
  proxy_password?: string;
  /** Whether a password is stored, without revealing it. */
  proxy_has_password: boolean;
  /** Download here first, then move into place. Empty downloads straight to the destination. */
  temp_dir: string;
  /** How many finished files are moved out of the temp folder at once. */
  moves_at_once: number;
}

export type ProxyMode = "system" | "socks5" | "none";

export type DownloadOrder = "name" | "largest_first" | "smallest_first";

export type FileState =
  | "pending"
  | "downloading"
  | "complete"
  | "failed"
  | "skipped";

export interface FileRow {
  path: string;
  size: number;
  state: string;
  /** Bytes on disk, summed from this file's segment journal. */
  done: number;
  drive_id: string;
}

/** One folder's totals, aggregated in SQL so a poll stays small. */
export interface FolderRow {
  /** `/`-separated, relative to the job root. Empty string is the root itself. */
  folder: string;
  files: number;
  size: number;
  done: number;
  complete: number;
  failed: number;
  downloading: number;
  skipped: number;
}

export interface InterruptedJob {
  id: number;
  name: string;
  /** Bytes already on disk that a resume keeps rather than fetches again. */
  resumable_bytes: number;
}

export type Damage = "missing" | "wrong_size" | "corrupt";

export interface DamagedFile {
  rel_path: string;
  damage: Damage;
  expected_size: number;
  actual_size: number;
}

export interface RepairReport {
  checked: number;
  ok: number;
  damaged: DamagedFile[];
  /** True when checksums were compared rather than sizes alone. */
  deep: boolean;
}

export interface VerifyProgressEvent {
  job_id: number;
  checked: number;
  total: number;
}

export interface FailureRow {
  path: string;
  error: string;
  /** True when waiting could plausibly change the outcome — a lock, not a refusal. */
  retryable: boolean;
  at: string;
}

export interface SpaceCheck {
  free_bytes: number;
  needed_bytes: number;
  enough: boolean;
  /** Free space on the temp folder's drive; null when no temp folder is set. */
  temp_free_bytes: number | null;
  /** Room the temp folder needs: the biggest files that can sit in it at once. */
  temp_needed_bytes: number;
  temp_enough: boolean;
  /** What the destination is on. */
  dest_drive: "ssd" | "hdd" | "usb" | "unknown";
  /** Whether a temp folder is set (its drive may still be unplugged). */
  temp_set: boolean;
}

/** One file found on disk by the "what do I already have" scan. */
export interface LocalEntry {
  /** Relative to the scanned root, `/`-separated to match Drive paths. */
  rel: string;
  name: string;
  size: number;
}

/** The local control endpoint used by the Claude bridge. Never carries the token. */
export interface ControlStatus {
  enabled: boolean;
  allow_destructive: boolean;
  port: number | null;
}

export const api = {
  setupStatus: () => invoke<SetupStatus>("setup_status"),
  saveClientCredentials: (clientId: string, clientSecret: string) =>
    invoke<void>("save_client_credentials", { clientId, clientSecret }),
  saveApiKey: (apiKey: string) => invoke<void>("save_api_key", { apiKey }),
  signIn: () => invoke<void>("sign_in"),
  signOut: () => invoke<void>("sign_out"),

  listJobs: () => invoke<JobView[]>("list_jobs"),
  previewLink: (link: string) => invoke<ScanPreview>("preview_link", { link }),
  createJob: (link: string, name: string, root: string, excluded: string[]) =>
    invoke<number>("create_job", { link, name, root, excluded }),
  setJobExclusions: (jobId: number, excluded: string[]) =>
    invoke<void>("set_job_exclusions", { jobId, excluded }),
  getJobExclusions: (jobId: number) => invoke<string[]>("get_job_exclusions", { jobId }),
  syncJob: (jobId: number) => invoke<SyncResult>("sync_job", { jobId }),
  pauseJob: (jobId: number) => invoke<void>("pause_job", { jobId }),
  deleteJob: (jobId: number) => invoke<void>("delete_job", { jobId }),
  relocateJob: (jobId: number, newRoot: string) =>
    invoke<string>("relocate_job", { jobId, newRoot }),
  /** Pauses if running, copies what is downloaded so far, keeps the old folder. */
  changeDestination: (jobId: number, newRoot: string) =>
    invoke<string>("change_destination", { jobId, newRoot }),

  controlStatus: () => invoke<ControlStatus>("control_status"),
  /** Applies at once; the switches are remembered across launches. */
  setControl: (enabled: boolean, allowDestructive: boolean) =>
    invoke<ControlStatus>("set_control", { enabled, allowDestructive }),

  getSettings: () => invoke<Settings>("get_settings"),
  setSettings: (settings: Settings) => invoke<void>("set_settings", { settings }),
  /** Reach Google through the proposed route without saving it. */
  testProxy: (settings: Settings) => invoke<string>("test_proxy", { settings }),
  /**
   * `folder` of undefined returns the whole job; a name returns its children.
   * `fileState` narrows further — used to poll just the files in flight.
   */
  jobFileRows: (jobId: number, folder?: string, fileState?: FileState) =>
    invoke<FileRow[]>("job_file_rows", {
      jobId,
      folder: folder ?? null,
      fileState: fileState ?? null,
    }),
  jobFolderRows: (jobId: number) => invoke<FolderRow[]>("job_folder_rows", { jobId }),
  scanLocalFolder: (root: string) => invoke<LocalEntry[]>("scan_local_folder", { root }),
  jobFailures: (jobId: number) => invoke<FailureRow[]>("job_failures", { jobId }),
  checkSpace: (jobId: number) => invoke<SpaceCheck>("check_space", { jobId }),
  dataFolder: () => invoke<string>("data_folder"),
  recentLog: (lines = 400) => invoke<string>("recent_log", { lines }),

  cancelFile: (jobId: number, relPath: string) =>
    invoke<void>("cancel_file", { jobId, relPath }),
  retryFile: (jobId: number, relPath: string) =>
    invoke<void>("retry_file", { jobId, relPath }),
  /** Requeue every cancelled or failed file at once. Resolves with how many. */
  retryAllFiles: (jobId: number) => invoke<number>("retry_all_files", { jobId }),
  activePaths: (jobId: number) => invoke<string[]>("active_paths", { jobId }),
  setJobPriorities: (jobId: number, paths: string[]) =>
    invoke<void>("set_job_priorities", { jobId, paths }),
  getJobPriorities: (jobId: number) => invoke<string[]>("get_job_priorities", { jobId }),
  revealFile: (jobId: number, relPath: string) =>
    invoke<void>("reveal_file", { jobId, relPath }),
  revealFolder: (path: string) => invoke<void>("reveal_folder", { path }),
  openInDrive: (jobId: number, relPath: string) =>
    invoke<void>("open_in_drive", { jobId, relPath }),
  openFile: (jobId: number, relPath: string) =>
    invoke<void>("open_file", { jobId, relPath }),
  createUpload: (localRoot: string, destLink: string, name: string) =>
    invoke<number>("create_upload", { localRoot, destLink, name }),
  createFileUpload: (files: string[], destLink: string, name: string) =>
    invoke<number>("create_file_upload", { files, destLink, name }),
  listUploads: () => invoke<UploadView[]>("list_uploads"),
  startUpload: (uploadId: number) => invoke<UploadResult>("start_upload", { uploadId }),
  pauseUpload: (uploadId: number) => invoke<void>("pause_upload", { uploadId }),
  stopUpload: (uploadId: number) => invoke<void>("stop_upload", { uploadId }),
  deleteUpload: (uploadId: number) => invoke<void>("delete_upload", { uploadId }),
  uploadFileRows: (uploadId: number) =>
    invoke<UploadFileRow[]>("upload_file_rows", { uploadId }),
  runningUploads: () => invoke<number[]>("running_uploads"),
  interruptedJobs: () => invoke<InterruptedJob[]>("interrupted_jobs"),
  verifyJob: (jobId: number, deep: boolean) =>
    invoke<RepairReport>("verify_job", { jobId, deep }),
};

export const onScanProgress = (fn: (p: ScanProgressEvent) => void): Promise<UnlistenFn> =>
  listen<ScanProgressEvent>("scan-progress", (e) => fn(e.payload));

export interface DestinationProgressEvent {
  job_id: number;
  done_bytes: number;
  total_bytes: number;
  files: number;
}

export const onDestinationProgress = (
  fn: (p: DestinationProgressEvent) => void,
): Promise<UnlistenFn> =>
  listen<DestinationProgressEvent>("destination-progress", (e) => fn(e.payload));

export const onJobProgress = (fn: (p: JobProgressEvent) => void): Promise<UnlistenFn> =>
  listen<JobProgressEvent>("job-progress", (e) => fn(e.payload));

export const onUploadProgress = (fn: (p: UploadProgressEvent) => void): Promise<UnlistenFn> =>
  listen<UploadProgressEvent>("upload-progress", (e) => fn(e.payload));

export const onVerifyProgress = (fn: (p: VerifyProgressEvent) => void): Promise<UnlistenFn> =>
  listen<VerifyProgressEvent>("verify-progress", (e) => fn(e.payload));

/** Fires when the scheduled window opens or closes. `true` means transfers may run. */
export const onScheduleWindow = (fn: (allowed: boolean) => void): Promise<UnlistenFn> =>
  listen<boolean>("schedule-window", (e) => fn(e.payload));

/** Job ids the schedule paused at the boundary and is now handing back. */
/** Something other than this window (the Claude bridge) changed the job list. */
export const onJobsChanged = (fn: () => void): Promise<UnlistenFn> =>
  listen<null>("jobs-changed", () => fn());

export const onScheduleResume = (fn: (jobIds: number[]) => void): Promise<UnlistenFn> =>
  listen<number[]>("schedule-resume", (e) => fn(e.payload));

/** Tauri rejects with a plain string from our commands; anything else is a bug. */
export const errorMessage = (e: unknown): string =>
  typeof e === "string" ? e : e instanceof Error ? e.message : "Something went wrong.";
