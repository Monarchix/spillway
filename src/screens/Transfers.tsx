import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { motion, AnimatePresence } from "motion/react";
import { open } from "@tauri-apps/plugin-dialog";
import { Activity, CalendarClock, Clock, FolderInput, HardDrive, Pause, Play, RotateCw } from "lucide-react";

import {
  api,
  errorMessage,
  onJobProgress,
  onDestinationProgress,
  onScanProgress,
  onScheduleWindow,
  type FailureRow,
  type FileRow,
  type FolderRow,
  type JobProgressEvent,
  type JobView,
  type SpaceCheck,
} from "../api";
import { Button, Card, EmptyState, Progress, Stat } from "../components/ui";
import {
  buildRows,
  ContextMenu,
  FileList,
  PlainFileRows,
  ROW_HEIGHT,
  type ListRow,
  type RowActions,
} from "../components/FileList";
import { bytes, eta, percent, rate, timestamp } from "../lib/format";
import { SpeedTracker } from "../lib/speed";
import { listItem } from "../lib/motion";

/** How often a job with retryable failures tries again on its own. */
const RETRY_INTERVAL_MS = 90 * 60 * 1000;

/** Poll intervals. Faster while bytes are moving, slower when nothing changes. */
const POLL_ACTIVE_MS = 1200;
const POLL_IDLE_MS = 6000;

type Chip = "all" | "downloading" | "failed" | "skipped";

const CHIPS: { id: Chip; label: string }[] = [
  { id: "all", label: "All" },
  { id: "downloading", label: "Active" },
  { id: "failed", label: "Failed" },
  { id: "skipped", label: "Skipped" },
];

type Sort = "name" | "size" | "progress" | "issues";

const SORTS: { id: Sort; label: string }[] = [
  { id: "name", label: "Name" },
  { id: "size", label: "Largest" },
  { id: "progress", label: "Least done" },
  { id: "issues", label: "Most issues" },
];

/**
 * Folder order.
 *
 * Alphabetical is the right default — it matches Explorer and is the only order
 * you can predict. The others answer questions you actually have partway
 * through a long job: what is left, what is big, what is broken.
 */
function sortFolders(rows: readonly FolderRow[], by: Sort): FolderRow[] {
  const out = [...rows];
  const ratio = (f: FolderRow) => (f.size > 0 ? f.done / f.size : 1);
  switch (by) {
    case "size":
      return out.sort((a, b) => b.size - a.size);
    case "progress":
      return out.sort((a, b) => ratio(a) - ratio(b));
    case "issues":
      return out.sort((a, b) => b.failed - a.failed || b.size - a.size);
    default:
      return out.sort((a, b) => a.folder.localeCompare(b.folder));
  }
}

export function Transfers({
  jobs,
  activeJob,
  running,
  onSelect,
  onStart,
  onPause,
  onRefresh,
  onError,
}: {
  jobs: JobView[];
  activeJob: number | null;
  running: ReadonlySet<number>;
  onSelect: (id: number) => void;
  onStart: (id: number) => void;
  onPause: (id: number) => void;
  onRefresh: () => Promise<unknown>;
  onError: (m: string) => void;
}) {
  const [progress, setProgress] = useState<JobProgressEvent | null>(null);
  const [folders, setFolders] = useState<FolderRow[]>([]);
  const [children, setChildren] = useState<Record<string, FileRow[]>>({});
  const [expanded, setExpanded] = useState<Set<string>>(new Set());
  const [priorities, setPriorities] = useState<Set<string>>(new Set());
  const [inFlight, setInFlight] = useState<FileRow[]>([]);
  const [flat, setFlat] = useState<FileRow[] | null>(null);
  const [chip, setChip] = useState<Chip>("all");
  const [history, setHistory] = useState<number[]>([]);
  // Enumeration runs before any bytes move. Without showing it, a multi-minute
  // scan is indistinguishable from a hang.
  const [scan, setScan] = useState<{ folders: number; files: number; bytes: number } | null>(null);
  const [failures, setFailures] = useState<FailureRow[]>([]);
  const [space, setSpace] = useState<SpaceCheck | null>(null);
  const [autoRetry, setAutoRetry] = useState(true);
  const [nextRetry, setNextRetry] = useState<number | null>(null);
  const [filter, setFilter] = useState("");
  const [windowOpen, setWindowOpen] = useState(true);
  const [sort, setSort] = useState<Sort>("name");
  const [speeds, setSpeeds] = useState<Map<string, number>>(new Map());
  // Set while "Change folder" is pausing and copying. Start is hidden then: a
  // run begun mid-copy would write into the folder being left behind.
  const [moving, setMoving] = useState<{ done: number; total: number } | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  const job = jobs.find((j) => j.id === activeJob) ?? jobs[0];
  // Everything below keys off the job actually on screen, not off `activeJob`.
  //
  // Reaching Transfers from the sidebar never sets `activeJob`, so it is null on
  // the most ordinary route into this screen. The header fell back to `jobs[0]`
  // and rendered a name and a Start button, while every fetch below bailed out
  // on the null — a job with thousands of tracked files displayed as "Nothing
  // tracked yet".
  const jobId = job?.id ?? null;
  const isRunning = job ? running.has(job.id) : false;
  const retryable = failures.filter((f) => f.retryable).length;

  // One tracker for the whole screen. Per-file speed is differentiated from
  // successive polls rather than pushed from the engine — adding per-file events
  // to a path that already moves 125 MB/s is not worth a number in a column.
  const tracker = useRef(new SpeedTracker());

  const needle = filter.trim().toLowerCase();
  // A search or a state chip switches the list from folders to a flat result:
  // grouping is what you want when browsing, and in the way when looking for
  // one thing.
  const flatMode = needle.length > 0 || chip !== "all";

  // Recorded failures and free space, refreshed whenever a run ends.
  useEffect(() => {
    if (!job) return;
    let cancelled = false;
    api.jobFailures(job.id).then((f) => !cancelled && setFailures(f)).catch(() => {});
    api.checkSpace(job.id).then((s) => !cancelled && setSpace(s)).catch(() => {});
    api.getJobPriorities(job.id).then((p) => !cancelled && setPriorities(new Set(p))).catch(() => {});
    return () => {
      cancelled = true;
    };
  }, [job?.id, isRunning]);

  /**
   * Try the locked files again on a timer.
   *
   * Drive's per-file cap clears on its own clock, so the alternative is the user
   * pressing Resume every couple of hours for a day. Only armed when something
   * failed for a reason that waiting can actually fix.
   */
  useEffect(() => {
    if (!autoRetry || isRunning || moving || !job || retryable === 0) {
      setNextRetry(null);
      return;
    }
    const due = Date.now() + RETRY_INTERVAL_MS;
    setNextRetry(due);
    const timer = setTimeout(() => onStart(job.id), RETRY_INTERVAL_MS);
    return () => clearTimeout(timer);
  }, [autoRetry, isRunning, moving !== null, job?.id, retryable, onStart]);

  useEffect(() => {
    const un = onJobProgress((p) => {
      if (jobId !== null && p.job_id !== jobId) return;
      setProgress(p);
      setScan(null); // bytes are moving; the scan is over
      setHistory((h) => [...h.slice(-59), p.bytes_per_sec]);
    });
    return () => {
      un.then((f) => f());
    };
  }, [jobId]);

  useEffect(() => {
    const un = onDestinationProgress((p) => {
      if (jobId !== null && p.job_id !== jobId) return;
      setMoving({ done: p.done_bytes, total: p.total_bytes });
    });
    return () => {
      un.then((f) => f());
    };
  }, [jobId]);

  /**
   * Send the rest of this job somewhere else without losing what is already
   * down. The backend pauses, copies (never moves) the downloaded files and the
   * half-done parts, then repoints the job; a job that was running is started
   * again so it carries on at the new folder.
   */
  const changeFolder = async () => {
    if (!job || moving) return;
    const picked = await open({
      directory: true,
      title: `New folder for ${job.name}`,
      defaultPath: job.root_path,
    });
    if (typeof picked !== "string") return;
    const wasRunning = isRunning;
    setNotice(null);
    setMoving({ done: 0, total: 0 });
    try {
      const message = await api.changeDestination(job.id, picked);
      setNotice(message);
      await onRefresh();
      if (wasRunning) onStart(job.id);
    } catch (e) {
      onError(errorMessage(e));
    } finally {
      setMoving(null);
    }
  };

  useEffect(() => {
    const un = onScanProgress((p) => setScan(p));
    return () => {
      un.then((f) => f());
    };
  }, []);

  useEffect(() => {
    const un = onScheduleWindow(setWindowOpen);
    return () => {
      un.then((f) => f());
    };
  }, []);

  // Clear stale readings when the job stops, so a finished run does not keep
  // advertising the speed it had at the instant it ended.
  useEffect(() => {
    if (!isRunning) {
      setScan(null);
      setHistory([]);
      setSpeeds(new Map());
      tracker.current.reset();
    }
  }, [isRunning]);

  // Switching jobs must not inherit the previous one's figures. Without this,
  // picking an idle job showed the bytes and speed of the one before it.
  useEffect(() => {
    setProgress(null);
    setFolders([]);
    setChildren({});
    setExpanded(new Set());
    setInFlight([]);
    setFlat(null);
    setHistory([]);
    setScan(null);
    setSpeeds(new Map());
    tracker.current.reset();
  }, [jobId]);

  // Read inside the poll without making these dependencies — re-creating the
  // timer every time a folder opens would restart the interval and stutter the
  // bars. Assigned during render, so the poll always sees the current value.
  const expandedRef = useRef(expanded);
  const flatModeRef = useRef(flatMode);
  const chipRef = useRef(chip);
  expandedRef.current = expanded;
  flatModeRef.current = flatMode;
  chipRef.current = chip;

  // The data pump. One timer, one pass — folder totals always, the handful of
  // in-flight rows always, and file rows only for folders actually open.
  useEffect(() => {
    if (jobId === null) return;
    let cancelled = false;
    const id = jobId;

    const tick = async () => {
      try {
        const [folderRows, active] = await Promise.all([
          api.jobFolderRows(id),
          api.jobFileRows(id, undefined, "downloading"),
        ]);
        if (cancelled) return;
        setFolders(folderRows);
        setInFlight(active);
        setSpeeds(tracker.current.update(active));

        const open = [...expandedRef.current];
        if (open.length > 0) {
          const fetched = await Promise.all(open.map((f) => api.jobFileRows(id, f)));
          if (cancelled) return;
          // Merged, not replaced. A folder opened while this request was in
          // flight fetches its own rows immediately, and replacing the whole map
          // would throw those away and leave it blank until the next tick.
          setChildren((c) => ({
            ...c,
            ...Object.fromEntries(open.map((f, i) => [f, fetched[i]])),
          }));
        }

        if (flatModeRef.current) {
          const rows = await api.jobFileRows(
            id,
            undefined,
            chipRef.current === "all" ? undefined : chipRef.current,
          );
          if (!cancelled) setFlat(rows);
        }
      } catch {
        // A poll that fails is not worth a dialog; the next one is 1.2s away.
      }
    };

    tick();
    const timer = setInterval(tick, isRunning ? POLL_ACTIVE_MS : POLL_IDLE_MS);
    return () => {
      cancelled = true;
      clearInterval(timer);
    };
  }, [jobId, isRunning]);

  const toggleFolder = useCallback(
    (folder: string) => {
      setExpanded((prev) => {
        const next = new Set(prev);
        if (next.has(folder)) {
          next.delete(folder);
        } else {
          next.add(folder);
          // Fetch immediately rather than waiting for the next tick, so the
          // folder does not open onto an empty gap.
          if (jobId !== null) {
            api
              .jobFileRows(jobId, folder)
              .then((rows) => setChildren((c) => ({ ...c, [folder]: rows })))
              .catch(() => {});
          }
        }
        return next;
      });
    },
    [jobId],
  );

  const actions: RowActions = useMemo(
    () => ({
      onReveal: (p) => job && api.revealFile(job.id, p).catch((e) => onError(errorMessage(e))),
      onOpenInDrive: (p) =>
        job && api.openInDrive(job.id, p).catch((e) => onError(errorMessage(e))),
      onOpen: (p) => job && api.openFile(job.id, p).catch((e) => onError(errorMessage(e))),
      onCopyPath: (p) => {
        void navigator.clipboard.writeText(p);
      },
      onCancel: (p) => {
        if (!job) return;
        api.cancelFile(job.id, p).catch((e) => onError(errorMessage(e)));
      },
      onRetry: (p) => {
        if (!job) return;
        api.retryFile(job.id, p).catch((e) => onError(errorMessage(e)));
      },
      onPrioritize: (folder) => {
        if (!job) return;
        const next = new Set(priorities);
        // A second click un-prioritizes: the icon in the row is the only state
        // shown, so the action that produced it has to be its own undo.
        next.has(folder) ? next.delete(folder) : next.add(folder);
        setPriorities(next);
        api.setJobPriorities(job.id, [...next]).catch((e) => onError(errorMessage(e)));
      },
    }),
    [job?.id, priorities, onError],
  );

  if (jobs.length === 0) {
    return (
      <EmptyState
        icon={<Activity size={38} />}
        title="Nothing transferring"
        body="Add a Drive link and start a sync — progress, speed and per-file status show up here."
      />
    );
  }

  // Bytes copied out of the library count towards the bars and the totals.
  //
  // They are real work — a cross-volume dedup moves gigabytes and takes minutes —
  // and reporting only the downloaded half is what made a healthy run read
  // "0 B of 0 B" with the progress bar pinned at zero. The two halves are still
  // named separately below so "Downloaded" never takes credit for a disk copy.
  const downloaded = progress?.done_bytes ?? 0;
  const copied = progress?.local_done ?? 0;
  const copyTotal = progress?.local_total ?? 0;
  const done = downloaded + copied;
  const total = (progress?.total_bytes ?? 0) + copyTotal;
  const remaining = Math.max(0, total - done);
  const isCopying = copyTotal > 0;

  // Cancelled and failed rows are the ones a plan will never pick up again:
  // `build_plan` drops skipped paths outright, which is what makes Resume look
  // broken after an accidental cancel.
  const stuck = folders.reduce((n, f) => n + f.failed + f.skipped, 0);

  const retryAll = async () => {
    if (!job) return;
    try {
      await api.retryAllFiles(job.id);
      // Repaint from the database rather than waiting up to six seconds for the
      // idle poll, so the button visibly does something.
      const [folderRows, fails] = await Promise.all([
        api.jobFolderRows(job.id),
        api.jobFailures(job.id),
      ]);
      setFolders(folderRows);
      setFailures(fails);
      // Requeueing without starting leaves the user one unexplained click from
      // a job that still looks stalled.
      if (!isRunning) onStart(job.id);
    } catch (e) {
      onError(errorMessage(e));
    }
  };

  const rows: ListRow[] = flatMode
    ? (flat ?? [])
        .filter((r) => (needle ? r.path.toLowerCase().includes(needle) : true))
        .map((file) => ({ kind: "file" as const, file, nested: false }))
    : buildRows(sortFolders(folders, sort), expanded, children, priorities);

  const trackedCount = folders.reduce((n, f) => n + f.files, 0);

  const status = moving
    ? moving.total > 0
      ? `Copying to the new folder… ${bytes(moving.done)} of ${bytes(moving.total)}`
      : "Stopping, then copying to the new folder…"
    : !isRunning
    ? progress
      ? "Finished"
      : "Idle"
    : scan
      ? "Reading Drive…"
      : progress
        ? `${progress.done_files.toLocaleString()} of ${progress.total_files.toLocaleString()} items`
        : "Starting…";

  return (
    <div className="flex-1 min-h-0 flex flex-col px-4 py-3 gap-2.5">
      <ContextMenu />

      <div className="flex items-center justify-between gap-3">
        <h1 className="t-display">Transfers</h1>
        {jobs.length > 1 && (
          <select
            value={job.id}
            onChange={(e) => onSelect(Number(e.target.value))}
            className="h-8 px-2 rounded-[var(--r-md)] t-label"
            style={{ background: "var(--fill)", color: "var(--fg)", border: "none", maxWidth: 320 }}
            aria-label="Select job"
          >
            {jobs.map((j) => (
              <option key={j.id} value={j.id}>
                {j.name}
              </option>
            ))}
          </select>
        )}
      </div>

      <Card>
        <div className="flex items-center justify-between gap-3 mb-3">
          <div className="min-w-0">
            <div className="t-title truncate">{job.name}</div>
            <div className="t-caption tnum flex items-center gap-1.5">
              {isRunning && <span className="dot dot-amber breathing" aria-hidden />}
              {status}
            </div>
            <div className="t-caption truncate" title={job.root_path}>
              {notice ?? `Saving to ${job.root_path}`}
            </div>
          </div>

          {/* Cancelling is permanent by design, so a queue emptied by mistake had
              no way back short of deleting the job and starting over. Shown only
              when there is something stuck, and it says how much. */}
          {stuck > 0 && !moving && (
            <Button
              onClick={retryAll}
              title={`Put ${stuck} cancelled or failed ${stuck === 1 ? "file" : "files"} back in the queue`}
            >
              <RotateCw size={13} aria-hidden />
              Try again ({stuck})
            </Button>
          )}

          <Button
            onClick={changeFolder}
            disabled={moving !== null}
            title={`Saving to ${job.root_path}. Pick a new folder: what is downloaded so far is copied there (the old folder is kept) and the transfer carries on.`}
          >
            <FolderInput size={13} aria-hidden />
            Change folder
          </Button>

          {moving ? null : isRunning ? (
            <Button onClick={() => onPause(job.id)} title="Stop now; progress is kept for resume">
              <Pause size={13} aria-hidden />
              Pause
            </Button>
          ) : (
            <Button
              variant="primary"
              onClick={() => onStart(job.id)}
              title="Check Drive and fetch whatever is missing"
            >
              <Play size={13} aria-hidden />
              {progress ? "Resume" : "Start"}
            </Button>
          )}
        </div>

        <Progress value={percent(done, total)} tone={isRunning ? "tint" : "green"} />

        <div className="grid grid-cols-5 gap-4 mt-3.5">
          <Stat label={isCopying ? "Transferred" : "Downloaded"} value={bytes(done)} />
          <Stat label="Total" value={bytes(total)} />
          <Stat
            label="Speed"
            value={rate(isRunning ? (progress?.bytes_per_sec ?? 0) : 0)}
            tone={isRunning ? "amber" : undefined}
          />
          <Stat
            label="Remaining"
            value={isRunning ? eta(remaining, progress?.bytes_per_sec ?? 0) : "—"}
          />
          <Stat
            label={isCopying ? "Working on" : "Connections"}
            value={String(
              isRunning
                ? (progress?.active_files ?? 0) -
                    (progress?.moving_files ?? 0) -
                    (progress?.waiting_files ?? 0)
                : 0,
            )}
          />
        </div>

        {/* Finished files waiting for, or in, the copy out of the temp folder.
            Without this a file sat at 100% for minutes and looked stuck. */}
        {isRunning && (progress?.moving_files ?? 0) + (progress?.waiting_files ?? 0) > 0 && (
          <div className="mt-3 t-caption tnum">
            {plural(progress?.moving_files ?? 0, "finished file")} moving from the temp folder
            {(progress?.waiting_files ?? 0) > 0 &&
              ` · ${plural(progress?.waiting_files ?? 0, "more")} waiting to move`}
          </div>
        )}

        {/* A run that finds the same files in another job copies them off disk
            instead of pulling them again. That is a different — and much faster —
            thing than downloading, and the numbers above are unreadable without
            saying which one is happening. */}
        {isCopying && (
          <div className="mt-3 t-caption tnum">
            {bytes(copied)} of {bytes(copyTotal)} copied from a local copy already in your
            library
            {downloaded > 0 ? ` · ${bytes(downloaded)} downloaded from Drive` : " · nothing to download"}
          </div>
        )}

        {scan ? (
          <div className="mt-3 t-caption tnum">
            {scan.folders.toLocaleString()} folders · {scan.files.toLocaleString()} files ·{" "}
            {bytes(scan.bytes)} found so far
          </div>
        ) : (
          <Sparkline values={history} />
        )}
      </Card>

      {/* The schedule paused things by itself; without saying so, a stopped job
          at 7 a.m. looks like a bug. */}
      {!windowOpen && (
        <Card>
          <div className="flex items-start gap-2.5">
            <CalendarClock size={15} className="mt-0.5 shrink-0" style={{ color: "var(--amber)" }} aria-hidden />
            <div className="min-w-0">
              <div className="t-label" style={{ color: "var(--amber)" }}>
                Outside the transfer window
              </div>
              <p className="t-caption mt-0.5">
                Paused until the window opens again, when they pick up automatically. Progress is
                kept. Change or turn off the schedule in Settings to run now.
              </p>
            </div>
          </div>
        </Card>
      )}

      {/* Many chunks written at once to a spinning or USB drive keep it
          seeking: 20 MB/s on a drive that copies at 120. Said before it
          crawls rather than left for the user to discover overnight. */}
      {space &&
        !space.temp_set &&
        (space.dest_drive === "hdd" || space.dest_drive === "usb") && (
          <Card>
            <div className="flex items-start gap-2.5">
              <HardDrive size={15} className="mt-0.5 shrink-0" style={{ color: "var(--amber)" }} aria-hidden />
              <div className="min-w-0">
                <div className="t-label" style={{ color: "var(--amber)" }}>
                  {space.dest_drive === "hdd"
                    ? "This job downloads straight to a hard drive"
                    : "This job downloads straight to a USB drive"}
                </div>
                <p className="t-caption mt-0.5">
                  {space.dest_drive === "hdd"
                    ? "Many pieces written at once make it seek instead of write, which can cut the speed to a fifth."
                    : "If it is a hard drive, many pieces written at once make it seek instead of write, which can cut the speed to a fifth."}{" "}
                  Set a Temp folder on an internal SSD in Settings, then pause and start the job:
                  files download there and go to this drive in one straight copy each.
                </p>
              </div>
            </div>
          </Card>
        )}

      {space && !space.temp_enough && space.temp_free_bytes !== null && (
        <Card>
          <div className="flex items-start gap-2.5">
            <HardDrive size={15} className="mt-0.5 shrink-0" style={{ color: "var(--red)" }} aria-hidden />
            <div className="min-w-0">
              <div className="t-label" style={{ color: "var(--red)" }}>
                Not enough space in the temp folder
              </div>
              <p className="t-caption mt-0.5">
                The biggest files that can be in the temp folder at once need{" "}
                {bytes(space.temp_needed_bytes)}, and its drive has {bytes(space.temp_free_bytes)}{" "}
                free. Free up space there, lower "Files at once" or "Files moved at once", or pick
                another temp folder in Settings.
              </p>
            </div>
          </div>
        </Card>
      )}

      {space && !space.enough && (
        <Card>
          {/* Checked before the volume fills, not discovered eight hours in when
              every remaining file starts failing with an opaque I/O error. */}
          <div className="flex items-start gap-2.5">
            <HardDrive size={15} className="mt-0.5 shrink-0" style={{ color: "var(--red)" }} aria-hidden />
            <div className="min-w-0">
              <div className="t-label" style={{ color: "var(--red)" }}>
                Not enough space
              </div>
              <p className="t-caption mt-0.5">
                {bytes(space.needed_bytes)} still to download, {bytes(space.free_bytes)} free. Free
                up space or deselect folders — otherwise this fills the drive and every remaining
                file fails.
              </p>
            </div>
          </div>
        </Card>
      )}

      {failures.length > 0 && (
        <IssuesPanel
          failures={failures}
          retryable={retryable}
          autoRetry={autoRetry}
          onToggleAutoRetry={() => setAutoRetry((v) => !v)}
          nextRetry={nextRetry}
          onRetryNow={() => job && !moving && onStart(job.id)}
          disabled={isRunning}
        />
      )}

      {/* In flight, pinned. On a job this size the four files actually moving
          are otherwise somewhere around row 6,000. */}
      {inFlight.length > 0 && !flatMode && (
        <Card pad={false}>
          <div className="px-3.5 py-2 t-label" style={{ borderBottom: "1px solid var(--hairline)" }}>
            In flight
          </div>
          <div style={{ maxHeight: ROW_HEIGHT * 5, overflowY: "auto" }}>
            <PlainFileRows files={inFlight} speeds={speeds} actions={actions} />
          </div>
        </Card>
      )}

      <Card className="flex-1 min-h-0 flex flex-col" pad={false}>
        <div
          className="flex items-center gap-2 px-3.5 py-2"
          style={{ borderBottom: "1px solid var(--hairline)" }}
        >
          <div className="flex gap-1 shrink-0" role="tablist" aria-label="Filter by state">
            {CHIPS.map((c) => (
              <button
                key={c.id}
                role="tab"
                aria-selected={chip === c.id}
                onClick={() => setChip(c.id)}
                className="px-2 h-6 rounded-full t-caption transition-colors duration-150"
                style={{
                  background: chip === c.id ? "var(--tint)" : "var(--fill)",
                  color: chip === c.id ? "white" : "var(--fg-secondary)",
                }}
              >
                {c.label}
              </button>
            ))}
          </div>

          <input
            value={filter}
            onChange={(e) => setFilter(e.target.value)}
            placeholder="Search files…"
            spellCheck={false}
            className="flex-1 min-w-0 h-7 px-2 rounded-[var(--r-sm)] t-caption outline-none"
            style={{ background: "var(--fill)", color: "var(--fg)", border: "none", userSelect: "text" }}
            aria-label="Search files"
          />

          {!flatMode && (
            <select
              value={sort}
              onChange={(e) => setSort(e.target.value as Sort)}
              className="h-6 px-1.5 rounded-[var(--r-sm)] t-caption shrink-0"
              style={{ background: "var(--fill)", color: "var(--fg-secondary)", border: "none" }}
              aria-label="Sort folders"
            >
              {SORTS.map((s) => (
                <option key={s.id} value={s.id}>
                  {s.label}
                </option>
              ))}
            </select>
          )}

          <span className="t-caption tnum shrink-0">
            {flatMode
              ? `${rows.length.toLocaleString()} shown`
              : `${folders.length.toLocaleString()} folders · ${trackedCount.toLocaleString()} files`}
          </span>
        </div>

        <FileList
          rows={rows}
          speeds={speeds}
          actions={actions}
          onToggleFolder={toggleFolder}
          empty={
            flatMode
              ? "Nothing matches."
              : "Nothing tracked yet. Press Start and this fills in as files are planned."
          }
        />

        <div
          className="px-3.5 py-1.5 t-caption"
          style={{ borderTop: "1px solid var(--hairline)", color: "var(--fg-tertiary)" }}
        >
          Right-click a row for Show in Explorer, Cancel, and Download next. Double-click a
          finished file to open it.
        </div>
      </Card>
    </div>
  );
}

/** Throughput over the last minute. One sparkline does not justify a chart library. */
function Sparkline({ values }: { values: number[] }) {
  if (values.length < 2) return <div className="h-9 mt-3" />;
  const max = Math.max(...values, 1);
  const pts = values.map((v, i) => `${(i / (values.length - 1)) * 100},${100 - (v / max) * 100}`);
  const area = `0,100 ${pts.join(" ")} 100,100`;

  return (
    <div className="mt-3">
      <svg
        viewBox="0 0 100 100"
        preserveAspectRatio="none"
        className="w-full h-9"
        role="img"
        aria-label={`Throughput, currently ${rate(values[values.length - 1])}`}
      >
        <defs>
          <linearGradient id="spark" x1="0" y1="0" x2="0" y2="1">
            <stop offset="0%" stopColor="var(--tint)" stopOpacity="0.28" />
            <stop offset="100%" stopColor="var(--tint)" stopOpacity="0" />
          </linearGradient>
        </defs>
        <polygon points={area} fill="url(#spark)" />
        <polyline
          points={pts.join(" ")}
          fill="none"
          stroke="var(--tint)"
          strokeWidth={1.5}
          strokeLinejoin="round"
          vectorEffect="non-scaling-stroke"
        />
      </svg>
    </div>
  );
}

/**
 * What went wrong, kept between runs.
 *
 * Failures used to live in a banner you could dismiss, after which the only
 * record was the log file. They are split by whether waiting helps: a quota lock
 * clears on Google's clock, a permission refusal never will, and treating those
 * the same either wastes requests or hides a problem you could fix.
 */
function IssuesPanel({
  failures,
  retryable,
  autoRetry,
  onToggleAutoRetry,
  nextRetry,
  onRetryNow,
  disabled,
}: {
  failures: FailureRow[];
  retryable: number;
  autoRetry: boolean;
  onToggleAutoRetry: () => void;
  nextRetry: number | null;
  onRetryNow: () => void;
  disabled: boolean;
}) {
  const [open, setOpen] = useState(false);
  const permanent = failures.length - retryable;

  return (
    <Card pad={false}>
      <div className="flex items-center gap-3 px-3.5 py-2.5">
        <div className="min-w-0 flex-1">
          <div className="t-label" style={{ color: "var(--red)" }}>
            {failures.length.toLocaleString()} issue{failures.length === 1 ? "" : "s"}
          </div>
          <div className="t-caption mt-0.5">
            {retryable > 0 && `${retryable} will likely clear on their own`}
            {retryable > 0 && permanent > 0 && " · "}
            {permanent > 0 && `${permanent} need attention`}
          </div>
        </div>

        {retryable > 0 && (
          <label className="flex items-center gap-1.5 t-caption shrink-0" title="Try locked files again every 90 minutes">
            <input type="checkbox" checked={autoRetry} onChange={onToggleAutoRetry} />
            Auto-retry
          </label>
        )}
        <Button size="sm" onClick={onRetryNow} disabled={disabled}>
          <RotateCw size={12} aria-hidden />
          Retry now
        </Button>
        <Button size="sm" variant="plain" onClick={() => setOpen((v) => !v)}>
          {open ? "Hide" : "Show"}
        </Button>
      </div>

      {autoRetry && nextRetry && retryable > 0 && (
        <div
          className="px-3.5 pb-2.5 t-caption flex items-center gap-1.5"
          style={{ color: "var(--fg-secondary)" }}
        >
          <Clock size={12} aria-hidden />
          Next automatic attempt around{" "}
          {new Date(nextRetry).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })}
        </div>
      )}

      <AnimatePresence initial={false}>
        {open && (
          <motion.div
            variants={listItem}
            initial="hidden"
            animate="visible"
            exit="exit"
            style={{ borderTop: "1px solid var(--hairline)" }}
            className="max-h-56 overflow-auto"
          >
            {failures.map((f) => (
              <div key={f.path} className="px-3.5 py-2" style={{ borderBottom: "1px solid var(--hairline)" }}>
                <div className="flex items-baseline gap-2">
                  <span className="t-body truncate flex-1 selectable" title={f.path}>
                    {f.path}
                  </span>
                  <span
                    className="t-caption shrink-0"
                    style={{ color: f.retryable ? "var(--amber)" : "var(--red)" }}
                  >
                    {f.retryable ? "Will retry" : "Blocked"}
                  </span>
                  <span className="t-caption tnum shrink-0">{timestamp(f.at)}</span>
                </div>
                <p className="t-caption mt-0.5 selectable">{f.error}</p>
              </div>
            ))}
          </motion.div>
        )}
      </AnimatePresence>
    </Card>
  );
}

/** "1 finished file", "3 finished files"; "more" stays "more". */
function plural(n: number, noun: string): string {
  return `${n} ${n === 1 || noun === "more" ? noun : `${noun}s`}`;
}
