import { useState } from "react";
import {
  FolderDown,
  FolderOpen,
  RefreshCw,
  ShieldCheck,
  Trash2,
  FolderInput,
} from "lucide-react";
import { open } from "@tauri-apps/plugin-dialog";

import {
  api,
  errorMessage,
  onVerifyProgress,
  type Damage,
  type JobView,
  type RepairReport,
  type VerifyProgressEvent,
} from "../api";
import { useEffect } from "react";
import { Button, Card, EmptyState } from "../components/ui";
import { bytes, timestamp } from "../lib/format";

/** Plain-language damage labels. "wrong_size" is a database value, not English. */
const DAMAGE: Record<Damage, string> = {
  missing: "not on disk",
  wrong_size: "wrong size",
  corrupt: "corrupt",
};

export function Library({
  jobs,
  running,
  onRefresh,
  onError,
  onSync,
  onAdd,
  onOpenTransfers,
}: {
  jobs: JobView[];
  running: ReadonlySet<number>;
  onRefresh: () => Promise<unknown>;
  onError: (m: string) => void;
  onSync: (id: number) => void;
  onAdd: () => void;
  onOpenTransfers: (id: number) => void;
}) {
  const [busy, setBusy] = useState<number | null>(null);
  const [confirmDelete, setConfirmDelete] = useState<number | null>(null);
  const [issues, setIssues] = useState<Record<number, number>>({});
  const [verifying, setVerifying] = useState<number | null>(null);
  const [verifyProgress, setVerifyProgress] = useState<VerifyProgressEvent | null>(null);
  const [reports, setReports] = useState<Record<number, RepairReport>>({});

  useEffect(() => {
    const un = onVerifyProgress(setVerifyProgress);
    return () => {
      un.then((f) => f());
    };
  }, []);

  /**
   * Compare the manifest against the disk.
   *
   * Size-only by default. A deep pass hashes every byte, which on a library this
   * size is hours of disk work for a check that catches very little the cheap
   * one misses — so it is a deliberate choice, not the default.
   */
  const verify = async (job: JobView) => {
    setVerifying(job.id);
    setVerifyProgress(null);
    try {
      const report = await api.verifyJob(job.id, false);
      setReports((r) => ({ ...r, [job.id]: report }));
      if (report.damaged.length > 0) await onRefresh();
    } catch (e) {
      onError(errorMessage(e));
    } finally {
      setVerifying(null);
      setVerifyProgress(null);
    }
  };

  // A job with twelve broken files looked identical to a clean one from here.
  useEffect(() => {
    let cancelled = false;
    Promise.all(
      jobs.map((j) => api.jobFailures(j.id).then((f) => [j.id, f.length] as const).catch(() => [j.id, 0] as const)),
    ).then((pairs) => {
      if (!cancelled) setIssues(Object.fromEntries(pairs));
    });
    return () => {
      cancelled = true;
    };
  }, [jobs, running]);

  // Syncing is owned by the app shell so this button, Download on the add
  // screen, and Start on the transfers screen are one action with one state.
  const sync = (id: number) => {
    onOpenTransfers(id);
    onSync(id);
  };

  const relocate = async (job: JobView) => {
    const picked = await open({ directory: true, title: `New folder for ${job.name}` });
    if (typeof picked !== "string") return;
    setBusy(job.id);
    try {
      await api.relocateJob(job.id, picked);
      await onRefresh();
    } catch (e) {
      onError(errorMessage(e));
    } finally {
      setBusy(null);
    }
  };

  const remove = async (id: number) => {
    try {
      await api.deleteJob(id);
      setConfirmDelete(null);
      await onRefresh();
    } catch (e) {
      onError(errorMessage(e));
    }
  };

  if (jobs.length === 0) {
    return (
      <EmptyState
        icon={<FolderDown size={40} />}
        title="No folders yet"
        body="Paste a Google Drive link and Spillway will pull the whole folder — subfolders and all — onto your disk as real files."
        action={
          <Button variant="primary" onClick={onAdd}>
            Add a Drive link
          </Button>
        }
      />
    );
  }

  return (
    <div className="flex-1 overflow-auto p-3">
      <div className="flex items-center justify-between mb-3">
        <h1 className="t-display">Library</h1>
        <Button variant="primary" onClick={onAdd}>
          Add link
        </Button>
      </div>

      <div className="grid gap-2">
        {jobs.map((job) => (
          <Card key={job.id}>
            <div className="flex items-center gap-3">
              <div className="min-w-0 flex-1">
                <div className="t-title truncate">{job.name}</div>
                <div className="t-caption truncate selectable mono">
                  {job.root_path}
                </div>
              </div>

              <div className="hidden sm:flex items-center gap-6 shrink-0">
                <div className="text-right">
                  <div className="tnum text-sm font-medium">{job.file_count.toLocaleString()}</div>
                  <div className="t-caption">files</div>
                </div>
                <div className="text-right">
                  <div className="tnum text-sm font-medium">{bytes(job.total_bytes)}</div>
                  <div className="t-caption">on disk</div>
                </div>
                <div className="text-right w-28">
                  <div className="tnum text-sm font-medium">{timestamp(job.last_sync_at)}</div>
                  <div className="t-caption">last sync</div>
                </div>
                {issues[job.id] > 0 && (
                  <div className="text-right">
                    <div className="tnum text-sm font-medium" style={{ color: "var(--red)" }}>
                      {issues[job.id]}
                    </div>
                    <div className="t-caption">issues</div>
                  </div>
                )}
              </div>

              <div className="flex items-center gap-1 shrink-0">
                <Button
                  variant={running.has(job.id) ? "secondary" : "primary"}
                  onClick={() => sync(job.id)}
                  loading={busy === job.id || running.has(job.id)}
                  disabled={running.has(job.id)}
                  title="Check Drive and download whatever is missing"
                >
                  <RefreshCw size={13} aria-hidden />
                  {running.has(job.id) ? "Syncing" : "Sync"}
                </Button>
                <Button
                  variant="plain"
                  onClick={() => api.revealFolder(job.root_path).catch((e) => onError(errorMessage(e)))}
                  title="Open folder"
                >
                  <FolderOpen size={14} aria-hidden />
                </Button>
                <Button variant="plain" onClick={() => relocate(job)} title="Move output folder">
                  <FolderInput size={14} aria-hidden />
                </Button>
                <Button
                  variant="plain"
                  onClick={() => verify(job)}
                  loading={verifying === job.id}
                  disabled={running.has(job.id) || verifying !== null}
                  title="Check the downloaded files are still on disk and intact"
                >
                  <ShieldCheck size={14} aria-hidden />
                </Button>
                <Button
                  variant="plain"
                  onClick={() => setConfirmDelete(job.id)}
                  title="Remove from library"
                >
                  <Trash2 size={14} aria-hidden />
                </Button>
              </div>
            </div>

            {verifying === job.id && verifyProgress && (
              <div className="mt-3 pt-3 border-t border-[color:var(--hairline)] t-caption tnum">
                Checking {verifyProgress.checked.toLocaleString()} of{" "}
                {verifyProgress.total.toLocaleString()}…
              </div>
            )}

            {/* The report says what was queued, because "3 damaged" without
                saying they will be fetched again leaves you wondering what to do. */}
            {reports[job.id] && (
              <div
                role="status"
                className="mt-3 pt-3 border-t border-[color:var(--hairline)] text-sm"
              >
                {reports[job.id].damaged.length === 0 ? (
                  <span style={{ color: "var(--green)" }}>
                    All {reports[job.id].checked.toLocaleString()} files present and the right size
                    {reports[job.id].deep ? ", checksums match" : ""}.
                  </span>
                ) : (
                  <>
                    <span style={{ color: "var(--amber)" }}>
                      {reports[job.id].damaged.length.toLocaleString()} of{" "}
                      {reports[job.id].checked.toLocaleString()} need re-downloading
                    </span>
                    <span className="t-caption"> — queued for the next sync.</span>
                    <ul className="mt-1.5 max-h-32 overflow-auto">
                      {reports[job.id].damaged.slice(0, 50).map((d) => (
                        <li key={d.rel_path} className="t-caption flex gap-2">
                          <span className="truncate flex-1 selectable">{d.rel_path}</span>
                          <span className="shrink-0" style={{ color: "var(--fg-tertiary)" }}>
                            {DAMAGE[d.damage]}
                          </span>
                        </li>
                      ))}
                    </ul>
                  </>
                )}
              </div>
            )}

            {/* Destructive actions confirm, and the copy states exactly what
                survives — removing a job never touches downloaded files. */}
            {confirmDelete === job.id && (
              <div
                role="alertdialog"
                aria-label="Confirm removal"
                className="mt-3 pt-3 border-t border-[color:var(--hairline)] flex items-center gap-3"
              >
                <span className="text-sm flex-1">
                  Remove <strong>{job.name}</strong> from the library? Your downloaded files stay on
                  disk — only the sync record is deleted.
                </span>
                <Button onClick={() => setConfirmDelete(null)}>Cancel</Button>
                <Button variant="danger" onClick={() => remove(job.id)}>
                  Remove
                </Button>
              </div>
            )}
          </Card>
        ))}
      </div>
    </div>
  );
}
