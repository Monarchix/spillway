import { useCallback, useEffect, useState } from "react";
import { motion, AnimatePresence, LayoutGroup } from "motion/react";
import {
  FolderDown,
  Plus,
  SlidersHorizontal,
  Activity,
  KeyRound,
  Play,
  X,
  CloudUpload,
} from "lucide-react";

import {
  api,
  errorMessage,
  onJobsChanged,
  onScheduleResume,
  type InterruptedJob,
  type JobView,
  type SetupStatus,
} from "./api";
import { Library } from "./screens/Library";
import { AddLink } from "./screens/AddLink";
import { Transfers } from "./screens/Transfers";
import { SettingsScreen } from "./screens/Settings";
import { Uploads } from "./screens/Uploads";
import { Setup } from "./screens/Setup";
import { Button, Card, ErrorBanner } from "./components/ui";
import { bytes } from "./lib/format";
import { settle } from "./lib/motion";

type Screen = "library" | "add" | "transfers" | "uploads" | "settings" | "setup";

/** Named for their contents, not vague umbrellas — specificity is predictability. */
const NAV: { id: Screen; label: string; icon: typeof FolderDown }[] = [
  { id: "library", label: "Library", icon: FolderDown },
  { id: "add", label: "Add link", icon: Plus },
  { id: "transfers", label: "Transfers", icon: Activity },
  { id: "uploads", label: "Uploads", icon: CloudUpload },
  { id: "settings", label: "Settings", icon: SlidersHorizontal },
];

export default function App() {
  const [screen, setScreen] = useState<Screen>("library");
  const [jobs, setJobs] = useState<JobView[]>([]);
  const [setup, setSetup] = useState<SetupStatus | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [activeJob, setActiveJob] = useState<number | null>(null);
  // Which jobs are mid-sync. Lives here rather than in a screen so Library and
  // Transfers agree, and so navigating between them does not lose the state.
  const [running, setRunning] = useState<ReadonlySet<number>>(new Set());
  // Jobs that were mid-transfer when the app last stopped — a crash, an update,
  // or a machine that went to sleep. Offered rather than resumed automatically:
  // starting a 700 GB transfer because the app happened to launch is not a
  // decision the app gets to make.
  const [interrupted, setInterrupted] = useState<InterruptedJob[]>([]);

  const refresh = useCallback(async () => {
    try {
      const [j, s] = await Promise.all([api.listJobs(), api.setupStatus()]);
      setJobs(j);
      setSetup(s);
      return s;
    } catch (e) {
      setError(errorMessage(e));
      return null;
    }
  }, []);

  useEffect(() => {
    // First run opens on the wizard. Nothing else works without credentials, so
    // offering the other screens would only produce errors.
    refresh().then((s) => {
      if (s && !s.signed_in && !s.has_api_key) setScreen("setup");
    });
    // Also resets the stranded `downloading` rows, so this must run once at
    // startup whether or not anything is offered to the user.
    api.interruptedJobs().then(setInterrupted).catch(() => {});
  }, [refresh]);

  /**
   * Offer to add a Drive link sitting on the clipboard.
   *
   * Checked when the window regains focus, which is exactly when you have come
   * back from copying one. Nothing is read in the background, and nothing is
   * added without a click.
   */
  const [clipboardLink, setClipboardLink] = useState<string | null>(null);
  useEffect(() => {
    const check = async () => {
      if (document.visibilityState !== "visible") return;
      try {
        const text = (await navigator.clipboard.readText()).trim();
        setClipboardLink(
          /^https:\/\/(drive|docs)\.google\.com\//.test(text) ? text : null,
        );
      } catch {
        // No clipboard permission is a fine reason to skip a convenience.
      }
    };
    window.addEventListener("focus", check);
    return () => window.removeEventListener("focus", check);
  }, []);

  /**
   * Run a sync and keep the UI honest about it.
   *
   * One place owns this so "Download" on the add screen, "Sync" in the library,
   * and "Start" on the transfers screen are all literally the same action.
   */
  const startSync = useCallback(
    async (id: number) => {
      setRunning((prev) => new Set(prev).add(id));
      try {
        const result = await api.syncJob(id);
        if (result.failures.length > 0) {
          const shown = result.failures
            .slice(0, 3)
            .map((f) => `${f.path}: ${f.error}`)
            .join("\n");
          const more =
            result.failures.length > 3
              ? `\n…and ${result.failures.length - 3} more (Settings → Activity log)`
              : "";
          setError(`${result.failures.length} file(s) failed:\n${shown}${more}`);
        }
        await refresh();
      } catch (e) {
        setError(errorMessage(e));
      } finally {
        setRunning((prev) => {
          const next = new Set(prev);
          next.delete(id);
          return next;
        });
      }
    },
    [refresh],
  );

  // The schedule paused these at the boundary and is handing them back now that
  // the window is open again. Routed through startSync like every other start,
  // so the running-state bookkeeping stays in one place.
  useEffect(() => {
    const un = onScheduleResume((ids) => ids.forEach((id) => void startSync(id)));
    return () => {
      un.then((f) => f());
    };
  }, [startSync]);

  // The Claude bridge can add or remove jobs; reload the list when it does.
  useEffect(() => {
    const un = onJobsChanged(() => void refresh());
    return () => {
      un.then((f) => f());
    };
  }, [refresh]);

  const pauseSync = useCallback(
    async (id: number) => {
      try {
        await api.pauseJob(id);
      } catch (e) {
        setError(errorMessage(e));
      }
    },
    [],
  );

  const connected = Boolean(setup && (setup.signed_in || setup.has_api_key));

  return (
    <div className="h-full flex" style={{ background: "var(--bg)" }}>
      <nav
        className="shrink-0 flex flex-col chrome"
        style={{ width: "var(--sidebar-w)", borderRight: "1px solid var(--hairline)" }}
        aria-label="Main"
      >
        <div
          className="flex items-center gap-2 px-3.5 shrink-0"
          style={{ height: "var(--chrome-h)" }}
          data-tauri-drag-region
        >
          <div
            className="grid place-items-center rounded-[7px] shrink-0"
            style={{
              width: 22,
              height: 22,
              background: "linear-gradient(180deg, var(--tint-hover), var(--tint))",
              boxShadow: "0 1px 3px color-mix(in srgb, var(--tint) 45%, transparent)",
            }}
            aria-hidden
          >
            <FolderDown size={13} color="white" strokeWidth={2.4} />
          </div>
          <span className="t-title">Spillway</span>
        </div>

        <LayoutGroup id="nav">
          <div className="px-2 flex flex-col gap-0.5">
            {NAV.map(({ id, label, icon: Icon }) => {
              const active = screen === id;
              return (
                <button
                  key={id}
                  onClick={() => setScreen(id)}
                  aria-current={active ? "page" : undefined}
                  className="pressable relative flex items-center gap-2.5 h-8 px-2.5 rounded-[var(--r-md)] t-label"
                  style={{ color: active ? "var(--tint)" : "var(--fg)" }}
                >
                  {/* The selection is one element that moves between rows, so
                      switching tabs reads as travel rather than a swap. */}
                  {active && (
                    <motion.div
                      layoutId="nav-active"
                      className="absolute inset-0 rounded-[var(--r-md)]"
                      style={{ background: "var(--tint-quiet)" }}
                      transition={settle}
                    />
                  )}
                  <Icon size={15} className="relative shrink-0" aria-hidden />
                  <span className="relative">{label}</span>
                </button>
              );
            })}
          </div>
        </LayoutGroup>

        <div className="mt-auto p-2">
          <button
            onClick={() => setScreen("setup")}
            className="pressable flex items-center gap-2.5 w-full h-8 px-2.5 rounded-[var(--r-md)] t-label"
          >
            <KeyRound size={15} className="shrink-0" aria-hidden />
            <span className="flex-1 text-left truncate">
              {setup?.signed_in ? "Google account" : connected ? "Public links" : "Not connected"}
            </span>
            <span className={`dot ${connected ? "dot-green" : "dot-red"}`} aria-hidden />
          </button>
        </div>
      </nav>

      <main className="flex-1 min-w-0 flex flex-col overflow-hidden">
        <AnimatePresence>
          {error && (
            <div className="px-4 pt-3 shrink-0">
              <ErrorBanner message={error} onDismiss={() => setError(null)} />
            </div>
          )}
        </AnimatePresence>

        <AnimatePresence>
          {interrupted.length > 0 && (
            <div className="px-4 pt-3 shrink-0">
              <ResumeBanner
                jobs={interrupted}
                onResume={(id) => {
                  setInterrupted((prev) => prev.filter((j) => j.id !== id));
                  setActiveJob(id);
                  setScreen("transfers");
                  void startSync(id);
                }}
                onDismiss={() => setInterrupted([])}
              />
            </div>
          )}
          {clipboardLink && screen !== "add" && (
            <div className="px-4 pt-3 shrink-0">
              <ClipboardBanner
                link={clipboardLink}
                onUse={() => {
                  setClipboardLink(null);
                  setScreen("add");
                }}
                onDismiss={() => setClipboardLink(null)}
              />
            </div>
          )}
        </AnimatePresence>

        {/* Screens cross-fade in place. They are peers, not a hierarchy, so
            nothing should slide in from a direction that implies depth. */}
        <AnimatePresence mode="wait" initial={false}>
          <motion.div
            key={screen}
            initial={{ opacity: 0, y: 6 }}
            animate={{ opacity: 1, y: 0 }}
            exit={{ opacity: 0, y: -4, transition: { duration: 0.12 } }}
            transition={settle}
            className="flex-1 min-h-0 flex flex-col"
          >
            {screen === "library" && (
              <Library
                jobs={jobs}
                running={running}
                onRefresh={refresh}
                onError={setError}
                onSync={startSync}
                onAdd={() => setScreen("add")}
                onOpenTransfers={(id) => {
                  setActiveJob(id);
                  setScreen("transfers");
                }}
              />
            )}
            {screen === "add" && (
              <AddLink
                connected={connected}
                onError={setError}
                onCreated={async (id) => {
                  await refresh();
                  setActiveJob(id);
                  setScreen("transfers");
                  // The button says Download, so it downloads. Creating the job
                  // and then sitting idle is what made this look frozen.
                  void startSync(id);
                }}
                onNeedsSetup={() => setScreen("setup")}
              />
            )}
            {screen === "transfers" && (
              <Transfers
                jobs={jobs}
                activeJob={activeJob}
                running={running}
                onSelect={setActiveJob}
                onStart={startSync}
                onPause={pauseSync}
                onRefresh={refresh}
                onError={setError}
              />
            )}
            {screen === "uploads" && (
              <Uploads setup={setup} onRefreshSetup={refresh} onError={setError} />
            )}
            {screen === "settings" && <SettingsScreen onError={setError} />}
            {screen === "setup" && (
              <Setup
                status={setup}
                onError={setError}
                onDone={async () => {
                  await refresh();
                  setScreen("library");
                }}
              />
            )}
          </motion.div>
        </AnimatePresence>
      </main>
    </div>
  );
}

/** What was left half-done, and what resuming would save re-fetching. */
function ResumeBanner({
  jobs,
  onResume,
  onDismiss,
}: {
  jobs: InterruptedJob[];
  onResume: (id: number) => void;
  onDismiss: () => void;
}) {
  return (
    <Card>
      <div className="flex items-start gap-3">
        <div className="min-w-0 flex-1">
          <div className="t-label" style={{ color: "var(--amber)" }}>
            {jobs.length === 1 ? "A transfer was interrupted" : `${jobs.length} transfers were interrupted`}
          </div>
          <p className="t-caption mt-0.5">
            Nothing was lost — every finished chunk is still on disk and a resume picks up from
            there.
          </p>
          <div className="mt-2 grid gap-1">
            {jobs.map((j) => (
              <div key={j.id} className="flex items-center gap-2">
                <span className="t-body truncate flex-1">{j.name}</span>
                <span className="t-caption tnum shrink-0">
                  {bytes(j.resumable_bytes)} already downloaded
                </span>
                <Button size="sm" variant="primary" onClick={() => onResume(j.id)}>
                  <Play size={12} aria-hidden />
                  Resume
                </Button>
              </div>
            ))}
          </div>
        </div>
        <Button variant="plain" onClick={onDismiss} title="Dismiss">
          <X size={14} aria-hidden />
        </Button>
      </div>
    </Card>
  );
}

/** A Drive link on the clipboard, offered once rather than acted on. */
function ClipboardBanner({
  link,
  onUse,
  onDismiss,
}: {
  link: string;
  onUse: () => void;
  onDismiss: () => void;
}) {
  return (
    <Card>
      <div className="flex items-center gap-3">
        <div className="min-w-0 flex-1">
          <div className="t-label">A Drive link is on your clipboard</div>
          <div className="t-caption truncate mono">{link}</div>
        </div>
        <Button variant="primary" onClick={onUse}>
          Add it
        </Button>
        <Button variant="plain" onClick={onDismiss} title="Dismiss">
          <X size={14} aria-hidden />
        </Button>
      </div>
    </Card>
  );
}
