import { useCallback, useEffect, useRef, useState } from "react";
import { motion, AnimatePresence } from "motion/react";
import {
  CloudUpload,
  ExternalLink,
  FilePlus2,
  FolderSearch,
  KeyRound,
  Pause,
  Play,
  Square,
  Trash2,
  X,
} from "lucide-react";
import { open } from "@tauri-apps/plugin-dialog";
import { openUrl } from "@tauri-apps/plugin-opener";
import { useVirtualizer } from "@tanstack/react-virtual";

import {
  api,
  errorMessage,
  onUploadProgress,
  type SetupStatus,
  type UploadFileRow,
  type UploadProgressEvent,
  type UploadView,
} from "../api";
import { Button, Card, EmptyState, Field, Input, Pill, Progress, Stat } from "../components/ui";
import { bytes, eta, percent, rate, timestamp } from "../lib/format";
import { listItem } from "../lib/motion";

/** Faster while something is sending; the list barely changes otherwise. */
const POLL_ACTIVE_MS = 1500;
const POLL_IDLE_MS = 6000;
const ROW_HEIGHT = 30;

export function Uploads({
  setup,
  onRefreshSetup,
  onError,
}: {
  setup: SetupStatus | null;
  onRefreshSetup: () => Promise<unknown>;
  onError: (m: string) => void;
}) {
  const [uploads, setUploads] = useState<UploadView[]>([]);
  const [running, setRunning] = useState<ReadonlySet<number>>(new Set());
  const [progress, setProgress] = useState<Record<number, UploadProgressEvent>>({});
  const [loaded, setLoaded] = useState(false);

  // Running state comes from the backend, not from which promises this screen
  // happens to be holding. Leave the screen mid-upload and come back, and the
  // Pause button is still there — the transfer never depended on the view.
  const refresh = useCallback(async () => {
    try {
      const [list, ids] = await Promise.all([api.listUploads(), api.runningUploads()]);
      setUploads(list);
      setRunning(new Set(ids));
      setLoaded(true);
    } catch (e) {
      onError(errorMessage(e));
    }
  }, [onError]);

  const anyRunning = running.size > 0;
  useEffect(() => {
    refresh();
    const t = setInterval(refresh, anyRunning ? POLL_ACTIVE_MS : POLL_IDLE_MS);
    return () => clearInterval(t);
  }, [refresh, anyRunning]);

  useEffect(() => {
    const un = onUploadProgress((p) => setProgress((prev) => ({ ...prev, [p.upload_id]: p })));
    return () => {
      un.then((f) => f());
    };
  }, []);

  const start = async (id: number) => {
    setRunning((prev) => new Set(prev).add(id));
    try {
      const result = await api.startUpload(id);
      if (result.failures.length > 0) {
        const shown = result.failures
          .slice(0, 3)
          .map((f) => `${f.path}: ${f.error}`)
          .join("\n");
        const more = result.failures.length > 3 ? `\n…and ${result.failures.length - 3} more` : "";
        onError(`${result.failures.length} file(s) did not upload:\n${shown}${more}`);
      }
    } catch (e) {
      onError(errorMessage(e));
    } finally {
      setProgress((prev) => {
        const next = { ...prev };
        delete next[id];
        return next;
      });
      await refresh();
    }
  };

  const allowed = Boolean(setup?.can_upload);

  return (
    <div className="flex-1 overflow-auto p-3">
      <h1 className="t-display mb-3">Uploads</h1>

      <div className="grid gap-2.5 max-w-3xl pb-6">
        {!allowed ? (
          <PermissionCard setup={setup} onDone={onRefreshSetup} onError={onError} />
        ) : (
          <NewUpload
            onCreated={async (id) => {
              await refresh();
              void start(id);
            }}
          />
        )}

        {loaded && uploads.length === 0 && allowed && (
          <EmptyState
            icon={<CloudUpload size={38} />}
            title="Nothing uploaded yet"
            body="Pick a folder or some files above. Subfolders are recreated in Drive, and a paused upload continues mid-file — even after closing the app."
          />
        )}

        <AnimatePresence initial={false}>
          {uploads.map((u) => (
            <motion.div key={u.id} variants={listItem} initial="hidden" animate="visible" exit="exit">
              <UploadCard
                upload={u}
                isRunning={running.has(u.id)}
                progress={progress[u.id]}
                allowed={allowed}
                onStart={() => start(u.id)}
                onPause={() => api.pauseUpload(u.id).catch((e) => onError(errorMessage(e)))}
                onStop={async () => {
                  try {
                    await api.stopUpload(u.id);
                    await refresh();
                  } catch (e) {
                    onError(errorMessage(e));
                  }
                }}
                onRemove={async () => {
                  try {
                    await api.deleteUpload(u.id);
                    await refresh();
                  } catch (e) {
                    onError(errorMessage(e));
                  }
                }}
              />
            </motion.div>
          ))}
        </AnimatePresence>
      </div>
    </div>
  );
}

/**
 * Asked for once, in place. A sign-in from before uploads existed carries only
 * read access, and the honest fix is one more consent — explained before the
 * browser opens, so Google's permission screen is not a surprise.
 */
function PermissionCard({
  setup,
  onDone,
  onError,
}: {
  setup: SetupStatus | null;
  onDone: () => Promise<unknown>;
  onError: (m: string) => void;
}) {
  const [busy, setBusy] = useState(false);
  const signedIn = Boolean(setup?.signed_in);

  const allow = async () => {
    setBusy(true);
    try {
      await api.signIn();
      await onDone();
    } catch (e) {
      onError(errorMessage(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Card>
      <div className="flex items-start gap-2.5">
        <KeyRound size={16} className="mt-0.5 shrink-0 text-[var(--tint)]" aria-hidden />
        <div className="min-w-0 flex-1">
          <div className="t-title">
            {signedIn ? "Uploads need one more permission" : "Sign in with Google to upload"}
          </div>
          <p className="t-body text-[var(--fg-secondary)] mt-1">
            {signedIn
              ? "Your current sign-in can only read from Drive. Google will ask you to allow Spillway to see, edit and create files in your Drive — tick that box. Spillway only ever adds files; it never changes or deletes anything already there."
              : "Public links download without an account, but putting files into your Drive needs you to sign in."}
          </p>
          <div className="mt-3">
            <Button variant="primary" onClick={allow} loading={busy} disabled={!setup?.has_client}>
              {signedIn ? "Allow uploads" : "Sign in"}
            </Button>
            {!setup?.has_client && (
              <p className="t-caption mt-2">Finish Google setup first — use the account button at the bottom left.</p>
            )}
          </div>
        </div>
      </div>
    </Card>
  );
}

function NewUpload({ onCreated }: { onCreated: (id: number) => Promise<void> }) {
  const [root, setRoot] = useState("");
  // Hand-picked files. When non-empty they replace the folder: an upload is one
  // or the other, never both.
  const [files, setFiles] = useState<string[]>([]);
  const [dest, setDest] = useState("");
  const [name, setName] = useState("");
  const [busy, setBusy] = useState(false);
  const [rootError, setRootError] = useState<string | null>(null);
  const [destError, setDestError] = useState<string | null>(null);

  const browse = async () => {
    const picked = await open({ directory: true, title: "Which folder should go to Drive?" });
    if (typeof picked === "string") {
      setRoot(picked);
      setFiles([]);
      setRootError(null);
    }
  };

  const chooseFiles = async () => {
    const picked = await open({
      directory: false,
      multiple: true,
      title: "Which files should go to Drive?",
    });
    if (Array.isArray(picked) && picked.length > 0) {
      setFiles(picked);
      setRoot("");
      setRootError(null);
    }
  };

  const create = async () => {
    if (files.length === 0 && !root.trim()) {
      return setRootError("Choose a folder or some files to upload.");
    }
    setRootError(null);
    setDestError(null);
    setBusy(true);
    try {
      const id =
        files.length > 0
          ? await api.createFileUpload(files, dest.trim(), name.trim())
          : await api.createUpload(root.trim(), dest.trim(), name.trim());
      setRoot("");
      setFiles([]);
      setDest("");
      setName("");
      await onCreated(id);
    } catch (e) {
      // Almost every failure here is about the destination — a bad link, a
      // file instead of a folder, or no edit access — so that is where it shows.
      const msg = errorMessage(e);
      if (/on this computer|same drive|at least one file|no folder/i.test(msg)) setRootError(msg);
      else setDestError(msg);
    } finally {
      setBusy(false);
    }
  };

  return (
    <Card>
      <div className="t-title mb-3">New upload</div>
      <div className="grid gap-3">
        <div className="flex gap-2 items-start">
          <div className="flex-1 min-w-0">
            <Field
              label="What to upload"
              hint={
                files.length > 0
                  ? "Only these files go up. Pick a folder instead to send everything in it."
                  : "A folder sends everything inside it, subfolders included. Or choose individual files."
              }
              error={rootError ?? undefined}
            >
              {files.length > 0 ? (
                <SelectedFiles files={files} onClear={() => setFiles([])} />
              ) : (
                <Input value={root} onChange={setRoot} mono placeholder="Choose a folder or files…" />
              )}
            </Field>
          </div>
          <div className="pt-[22px] flex gap-2">
            <Button onClick={browse}>
              <FolderSearch size={13} aria-hidden />
              Folder
            </Button>
            <Button onClick={chooseFiles}>
              <FilePlus2 size={13} aria-hidden />
              Files
            </Button>
          </div>
        </div>

        <Field
          label="Destination in Google Drive"
          hint="Paste a link to a Drive folder you can edit. Leave empty for the top of My Drive."
          error={destError ?? undefined}
        >
          <Input
            value={dest}
            onChange={setDest}
            onEnter={create}
            mono
            placeholder="https://drive.google.com/drive/folders/…"
          />
        </Field>

        <Field label="Name" hint="Optional. Defaults to the folder’s name.">
          <Input value={name} onChange={setName} onEnter={create} />
        </Field>

        <div className="flex justify-end">
          <Button variant="primary" onClick={create} loading={busy}>
            <CloudUpload size={13} aria-hidden />
            Upload
          </Button>
        </div>
      </div>
    </Card>
  );
}

function fileName(path: string): string {
  return path.split(/[\\/]/).pop() ?? path;
}

/** The chosen files, named rather than listed — a camera card can be hundreds. */
function SelectedFiles({ files, onClear }: { files: string[]; onClear: () => void }) {
  const shown = files.slice(0, 2).map(fileName).join(", ");
  const more = files.length > 2 ? ` and ${files.length - 2} more` : "";
  return (
    <div
      className="flex items-center gap-2 h-8 px-2.5 rounded-[var(--r-md)] t-body"
      style={{ background: "var(--sunken)", boxShadow: "inset 0 0 0 1px var(--hairline)" }}
      title={files.join("\n")}
    >
      <span className="flex-1 min-w-0 truncate">
        <strong>{files.length.toLocaleString()}</strong> file{files.length === 1 ? "" : "s"} · {shown}
        {more}
      </span>
      <button
        onClick={onClear}
        aria-label="Clear chosen files"
        className="shrink-0 grid place-items-center hover:text-[var(--fg)]"
        style={{ color: "var(--fg-tertiary)" }}
      >
        <X size={13} aria-hidden />
      </button>
    </div>
  );
}

const PHASE: Record<UploadProgressEvent["phase"], string> = {
  comparing: "Comparing with Drive…",
  creating_folders: "Creating folders in Drive…",
  uploading: "Uploading",
};

function destUrl(id: string): string {
  return id === "root"
    ? "https://drive.google.com/drive/my-drive"
    : `https://drive.google.com/drive/folders/${encodeURIComponent(id)}`;
}

function UploadCard({
  upload: u,
  isRunning,
  progress,
  allowed,
  onStart,
  onPause,
  onStop,
  onRemove,
}: {
  upload: UploadView;
  isRunning: boolean;
  progress?: UploadProgressEvent;
  allowed: boolean;
  onStart: () => void;
  onPause: () => void;
  onStop: () => void;
  onRemove: () => void;
}) {
  const [confirm, setConfirm] = useState<"stop" | "remove" | null>(null);
  const [showFiles, setShowFiles] = useState(false);

  const finished = u.files > 0 && u.complete === u.files && !isRunning;
  const partial = !isRunning && !finished && u.sent > 0;
  const speed = isRunning ? (progress?.bytes_per_sec ?? 0) : 0;
  const remaining = Math.max(0, u.bytes - u.sent);

  const status = isRunning
    ? progress && progress.phase !== "uploading"
      ? PHASE[progress.phase]
      : `${u.complete.toLocaleString()} of ${u.files.toLocaleString()} files`
    : finished
      ? `Finished ${timestamp(u.last_run_at)}`
      : partial
        ? "Paused — resumes where it stopped"
        : u.files === 0
          ? "Not started"
          : "Ready";

  return (
    <Card>
      <div className="flex items-start justify-between gap-3 mb-3">
        <div className="min-w-0">
          <div className="flex items-center gap-2">
            <span className="t-title truncate">{u.name}</span>
            {finished && <Pill tone="green">Done</Pill>}
            {u.failed > 0 && <Pill tone="red">{u.failed} failed</Pill>}
          </div>
          <div className="t-caption truncate mono selectable" title={u.local_root}>
            {u.picked_files !== null
              ? `${u.picked_files.toLocaleString()} chosen file${u.picked_files === 1 ? "" : "s"} in ${u.local_root}`
              : u.local_root}
          </div>
          <div className="t-caption truncate">to {u.dest_name || "My Drive"}</div>
        </div>

        <div className="flex items-center gap-1 shrink-0">
          {isRunning ? (
            <Button onClick={onPause} title="Stop now; every file resumes where it left off">
              <Pause size={13} aria-hidden />
              Pause
            </Button>
          ) : (
            <Button
              variant="primary"
              onClick={onStart}
              disabled={!allowed}
              title="Send whatever the destination is missing"
            >
              <Play size={13} aria-hidden />
              {partial ? "Resume" : finished ? "Sync again" : "Start"}
            </Button>
          )}
          {(isRunning || partial) && (
            <Button
              variant="plain"
              onClick={() => setConfirm("stop")}
              title="Stop and discard partial progress"
              aria-label="Stop upload"
            >
              <Square size={13} aria-hidden />
            </Button>
          )}
          <Button
            variant="plain"
            onClick={() => void openUrl(destUrl(u.dest_id))}
            title="Open the destination in Google Drive"
            aria-label="Open destination in Google Drive"
          >
            <ExternalLink size={14} aria-hidden />
          </Button>
          <Button
            variant="plain"
            onClick={() => setConfirm("remove")}
            disabled={isRunning}
            title="Remove from this list"
            aria-label="Remove upload"
          >
            <Trash2 size={14} aria-hidden />
          </Button>
        </div>
      </div>

      <Progress value={percent(u.sent, u.bytes)} tone={finished ? "green" : isRunning ? "tint" : "amber"} />

      <div className="t-caption tnum flex items-center gap-1.5 mt-2">
        {isRunning && <span className="dot dot-amber breathing" aria-hidden />}
        {status}
        {isRunning && progress?.already_there ? (
          <span style={{ color: "var(--fg-tertiary)" }}>
            · {progress.already_there.toLocaleString()} already in Drive
          </span>
        ) : null}
      </div>

      <div className="grid grid-cols-4 gap-4 mt-3">
        <Stat label="Sent" value={bytes(u.sent)} />
        <Stat label="Total" value={bytes(u.bytes)} />
        <Stat label="Speed" value={rate(speed)} tone={isRunning ? "amber" : undefined} />
        <Stat label="Remaining" value={isRunning ? eta(remaining, speed) : "—"} />
      </div>

      {/* Destructive actions confirm, and the copy says exactly what survives. */}
      {confirm && (
        <div
          role="alertdialog"
          aria-label={confirm === "stop" ? "Confirm stop" : "Confirm removal"}
          className="mt-3 pt-3 border-t border-[color:var(--hairline)] flex items-center gap-3"
        >
          <span className="text-sm flex-1">
            {confirm === "stop"
              ? "Stop and discard partial progress? Files already in Drive stay there; half-sent files start over next time. Use Pause to keep them."
              : "Remove this upload from the list? Nothing is deleted from Drive or from this computer."}
          </span>
          <Button onClick={() => setConfirm(null)}>{confirm === "stop" ? "Keep going" : "Cancel"}</Button>
          <Button
            variant="danger"
            onClick={() => {
              setConfirm(null);
              if (confirm === "stop") onStop();
              else onRemove();
            }}
          >
            {confirm === "stop" ? "Stop upload" : "Remove"}
          </Button>
        </div>
      )}

      {u.files > 0 && (
        <div className="mt-3 pt-2 border-t border-[color:var(--hairline)]">
          <button
            onClick={() => setShowFiles((v) => !v)}
            aria-expanded={showFiles}
            className="t-caption hover:text-[var(--fg)] transition-colors duration-150"
          >
            {showFiles ? "Hide files" : `Show files (${u.files.toLocaleString()})`}
          </button>
          {showFiles && <UploadFiles uploadId={u.id} live={isRunning} />}
        </div>
      )}
    </Card>
  );
}

const FILE_STATE: Record<UploadFileRow["state"], { label: string; tone: string }> = {
  uploading: { label: "Uploading", tone: "var(--amber)" },
  pending: { label: "Waiting", tone: "var(--fg-tertiary)" },
  complete: { label: "In Drive", tone: "var(--green)" },
  failed: { label: "Failed", tone: "var(--red)" },
  skipped: { label: "Skipped", tone: "var(--fg-tertiary)" },
};

/** Per-file state, virtualized: an upload of a camera card is thousands of rows. */
function UploadFiles({ uploadId, live }: { uploadId: number; live: boolean }) {
  const [rows, setRows] = useState<UploadFileRow[]>([]);
  const parentRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    let cancelled = false;
    const load = () =>
      api
        .uploadFileRows(uploadId)
        .then((r) => !cancelled && setRows(r))
        .catch(() => {});
    load();
    const t = setInterval(load, live ? POLL_ACTIVE_MS : POLL_IDLE_MS);
    return () => {
      cancelled = true;
      clearInterval(t);
    };
  }, [uploadId, live]);

  const v = useVirtualizer({
    count: rows.length,
    getScrollElement: () => parentRef.current,
    estimateSize: () => ROW_HEIGHT,
    overscan: 12,
  });

  return (
    <div ref={parentRef} className="mt-2 max-h-72 overflow-auto rounded-[var(--r-md)]" style={{ background: "var(--sunken)" }}>
      <div style={{ height: v.getTotalSize(), position: "relative" }}>
        {v.getVirtualItems().map((item) => {
          const f = rows[item.index];
          const s = FILE_STATE[f.state] ?? FILE_STATE.pending;
          const pct = f.state === "complete" ? 100 : percent(f.sent, f.size);
          const showBar = (f.state === "uploading" || f.state === "failed" || f.state === "pending") && pct > 0 && pct < 100;
          return (
            <div
              key={item.key}
              className="absolute left-0 w-full flex items-center gap-3 px-3 overflow-hidden"
              style={{ height: ROW_HEIGHT, transform: `translateY(${item.start}px)` }}
              title={f.error ?? f.path}
            >
              {showBar && (
                <div
                  className="absolute left-0 bottom-0 pointer-events-none"
                  style={{
                    height: 2,
                    width: `${pct}%`,
                    background: f.state === "failed" ? "var(--red)" : "var(--tint)",
                  }}
                  aria-hidden
                />
              )}
              <span className="relative flex-1 min-w-0 truncate t-body selectable">{f.path}</span>
              <span className="relative tnum t-caption shrink-0 whitespace-nowrap">
                {showBar ? `${bytes(f.sent)} / ${bytes(f.size)}` : bytes(f.size)}
              </span>
              <span
                className="relative t-caption w-[70px] text-right shrink-0"
                style={{ color: s.tone }}
                role={f.state === "failed" ? "alert" : undefined}
              >
                {f.state === "uploading" ? `${Math.round(pct)}%` : s.label}
              </span>
            </div>
          );
        })}
      </div>
    </div>
  );
}
