import { useCallback, useEffect, useState } from "react";
import { motion, AnimatePresence, LayoutGroup } from "motion/react";
import {
  FolderDown,
  Plus,
  SlidersHorizontal,
  Activity,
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
import { Button, ErrorBanner, Notice } from "./components/ui";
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
          className="flex items-center gap-2 px-4 shrink-0"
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
          <div className="px-2 pt-1 flex flex-col gap-0.5">
            {NAV.map(({ id, label, icon: Icon }) => {
              const active = screen === id;
              return (
                <button
                  key={id}
                  onClick={() => setScreen(id)}
                  aria-current={active ? "page" : undefined}
                  className="pressable nav-item relative flex items-center gap-2.5 h-8 px-2.5 rounded-[var(--r-md)] t-label"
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
                  <Icon
                    size={15}
                    className="relative shrink-0"
                    style={{ color: active ? "var(--tint)" : "var(--fg-secondary)" }}
                    aria-hidden
                  />
                  <span className="relative flex-1 text-left">{label}</span>
                  {/* A transfer keeps running when you look elsewhere; the
                      count says so from every screen. */}
                  {id === "transfers" && running.size > 0 && (
                    <span
                      className="relative tnum t-caption px-1.5 rounded-full"
                      style={{
                        color: "var(--amber-text)",
                        background: "color-mix(in srgb, var(--amber) 16%, transparent)",
                      }}
                      aria-label={`${running.size} running`}
                    >
                      {running.size}
                    </span>
                  )}
                </button>
              );
            })}
          </div>
        </LayoutGroup>

        <StatusFooter
          jobs={jobs}
          running={running}
          setup={setup}
          connected={connected}
          onOpen={setScreen}
        />
      </nav>

      <main className="flex-1 min-w-0 flex flex-col overflow-hidden">
        {/* Notices share the page frame: same edges, same width as the screen
            under them. */}
        <AnimatePresence>
          {error && (
            <Framed>
              <ErrorBanner message={error} onDismiss={() => setError(null)} />
            </Framed>
          )}
        </AnimatePresence>

        <AnimatePresence>
          {interrupted.length > 0 && (
            <Framed>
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
            </Framed>
          )}
          {clipboardLink && screen !== "add" && (
            <Framed>
              <ClipboardBanner
                link={clipboardLink}
                onUse={() => {
                  setClipboardLink(null);
                  setScreen("add");
                }}
                onDismiss={() => setClipboardLink(null)}
              />
            </Framed>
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

/** Puts a notice on the same frame as the screens: 24 px edges, 1,080 px wide. */
function Framed({ children }: { children: React.ReactNode }) {
  return (
    <div className="px-6 pt-3 shrink-0">
      <div className="mx-auto max-w-[1080px]">{children}</div>
    </div>
  );
}

/**
 * Bottom of the sidebar: what Spillway is doing, and how it is connected to
 * Google. Each line is one click from its details.
 */
function StatusFooter({
  jobs,
  running,
  setup,
  connected,
  onOpen,
}: {
  jobs: JobView[];
  running: ReadonlySet<number>;
  setup: SetupStatus | null;
  connected: boolean;
  onOpen: (s: Screen) => void;
}) {
  const active = jobs.filter((j) => running.has(j.id));
  const activity =
    active.length > 0
      ? {
          dot: "dot-amber breathing",
          title: "Downloading",
          body: active.length === 1 ? active[0].name : `${active.length} folders`,
          to: "transfers" as Screen,
          hint: "Open Transfers",
        }
      : {
          dot: connected ? "dot-green" : "",
          title: "Ready",
          body:
            jobs.length > 0
              ? `${jobs.length} ${jobs.length === 1 ? "folder" : "folders"} in the library`
              : "Nothing in the library yet",
          to: "library" as Screen,
          hint: "Open Library",
        };

  // Not being connected on a fresh install is a step still to do, not a
  // fault, so it is amber rather than red.
  const account = setup?.signed_in
    ? { dot: "dot-green", title: "Google account", body: "Private and public folders" }
    : connected
      ? { dot: "dot-green", title: "Public links", body: "API key only" }
      : { dot: "dot-amber", title: "Not connected", body: "Connect to Google Drive" };

  return (
    <div className="mt-auto p-2 grid gap-0.5">
      <button
        onClick={() => onOpen(activity.to)}
        className="pressable nav-item flex items-center gap-2.5 w-full px-2.5 py-1.5 rounded-[var(--r-md)] text-left"
        title={activity.hint}
      >
        <span className={`dot ${activity.dot}`} aria-hidden />
        <span className="min-w-0 flex-1">
          <span className="t-label block truncate">{activity.title}</span>
          <span className="t-caption block truncate tnum">{activity.body}</span>
        </span>
      </button>
      <button
        onClick={() => onOpen("setup")}
        className="pressable nav-item flex items-center gap-2.5 w-full px-2.5 py-1.5 rounded-[var(--r-md)] text-left"
        title="Sign-in, API key and Google setup"
      >
        <span className={`dot ${account.dot}`} aria-hidden />
        <span className="min-w-0 flex-1">
          <span className="t-label block truncate">{account.title}</span>
          <span className="t-caption block truncate">{account.body}</span>
        </span>
      </button>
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
    <Notice
      tone="amber"
      title={jobs.length === 1 ? "A transfer was interrupted" : `${jobs.length} transfers were interrupted`}
      onDismiss={onDismiss}
    >
      Nothing was lost. Every finished chunk is still on disk and a resume picks up from there.
      <div className="mt-2 grid gap-1.5">
        {jobs.map((j) => (
          <div key={j.id} className="flex items-center gap-3">
            <span className="t-body truncate" style={{ color: "var(--fg)", fontWeight: 500 }}>
              {j.name}
            </span>
            <span className="tnum flex-1 truncate">{bytes(j.resumable_bytes)} already downloaded</span>
            <Button size="sm" variant="primary" onClick={() => onResume(j.id)}>
              Resume
            </Button>
          </div>
        ))}
      </div>
    </Notice>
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
    <Notice
      tone="tint"
      title="A Drive link is on your clipboard"
      actions={
        <Button size="sm" variant="primary" onClick={onUse}>
          Add it
        </Button>
      }
      onDismiss={onDismiss}
    >
      <span className="block truncate selectable">{link}</span>
    </Notice>
  );
}
