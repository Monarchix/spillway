import { useEffect, useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { Eye, EyeOff, FolderOpen } from "lucide-react";

import { api, errorMessage, type ControlStatus, type Settings } from "../api";
import { applyTheme, storedTheme, type Theme } from "../lib/theme";
import { Button, Field, Input, Page } from "../components/ui";
import { Choice, Divider, Figure, Group, Section, Slider, Toggle } from "../components/extra";

const SECTIONS = [
  { id: "s-speed", label: "Speed" },
  { id: "s-schedule", label: "Schedule" },
  { id: "s-storage", label: "Storage" },
  { id: "s-network", label: "Network" },
  { id: "s-claude", label: "Claude control" },
  { id: "s-look", label: "Appearance" },
  { id: "s-log", label: "Activity log" },
];

/** The password field reads "" after typing and deleting; that is not a change. */
const fingerprint = (s: Settings) => JSON.stringify({ ...s, proxy_password: s.proxy_password || "" });

export function SettingsScreen({ onError }: { onError: (m: string) => void }) {
  const [settings, setSettings] = useState<Settings | null>(null);
  // What is actually saved, kept apart from the form being edited. The
  // password hint compares the two: a password saved for one proxy is not
  // "saved" for an address typed in afterwards.
  const [stored, setStored] = useState<Settings | null>(null);
  const [saved, setSaved] = useState(false);

  useEffect(() => {
    api
      .getSettings()
      .then((s) => {
        setSettings(s);
        setStored(s);
      })
      .catch((e) => onError(errorMessage(e)));
  }, [onError]);

  if (!settings) return null;

  const update = (patch: Partial<Settings>) => {
    setSettings({ ...settings, ...patch });
    setSaved(false);
  };

  const save = async () => {
    try {
      await api.setSettings(settings);
      // Re-read rather than keep what was typed: the password must not linger
      // in the form after it has gone to the credential store, and the stored
      // flag comes back from the source of truth.
      const fresh = await api.getSettings();
      setSettings(fresh);
      setStored(fresh);
      setSaved(true);
    } catch (e) {
      onError(errorMessage(e));
    }
  };

  const dirty = stored !== null && fingerprint(settings) !== fingerprint(stored);

  // What actually determines whether a 1 Gbps line gets filled.
  const maxConnections = settings.file_concurrency * settings.segment_concurrency;

  const jump = (id: string) =>
    document.getElementById(id)?.scrollIntoView({ behavior: "smooth", block: "start" });

  return (
    <Page
      title="Settings"
      meta={
        dirty ? (
          <span className="flex items-center gap-1.5 h-6" style={{ color: "var(--amber-text)" }}>
            <span className="dot dot-amber" aria-hidden />
            Unsaved changes
          </span>
        ) : saved ? (
          <span role="status" className="flex items-center h-6" style={{ color: "var(--green-text)" }}>
            Saved
          </span>
        ) : (
          <nav aria-label="Settings sections" className="flex items-center gap-0.5 -ml-1.5 flex-wrap">
            {SECTIONS.map((sec) => (
              <button
                key={sec.id}
                onClick={() => jump(sec.id)}
                className="pressable btn-plain t-caption h-6 px-1.5 rounded-[var(--r-sm)]"
              >
                {sec.label}
              </button>
            ))}
          </nav>
        )
      }
      actions={
        // Always in reach: the header does not scroll. It only turns blue when
        // there is something to save.
        <Button variant={dirty ? "primary" : "secondary"} onClick={save}>
          Save settings
        </Button>
      }
    >
      <div className="grid gap-6 max-w-[760px]">
        <Section
          id="s-speed"
          title="Speed"
          body="A single Drive connection will not fill a fast line; throughput comes from running many at once. Raise these if downloads feel slow, lower them if Google starts throttling you."
        >
          <div className="grid sm:grid-cols-2 gap-x-6 gap-y-4">
            <Slider
              label="Files at once"
              value={settings.file_concurrency}
              min={1}
              max={32}
              onChange={(v) => update({ file_concurrency: v })}
            />
            <Slider
              label="Parallel chunks per large file"
              value={settings.segment_concurrency}
              min={1}
              max={16}
              onChange={(v) => update({ segment_concurrency: v })}
            />
            <Slider
              label="Chunk size (MB)"
              value={settings.segment_size_mb}
              min={1}
              max={128}
              onChange={(v) => update({ segment_size_mb: v })}
            />
            <Slider
              label="Split files larger than (MB)"
              value={settings.split_threshold_mb}
              min={1}
              max={512}
              onChange={(v) => update({ split_threshold_mb: v })}
            />
          </div>

          <div className="t-body">
            <Figure
              value={maxConnections}
              label="simultaneous connections at peak"
              tone={maxConnections > 16 ? "amber" : undefined}
            />
            {/* Named because this is the number that gets you blocked, and it is
                not obvious that it is the product of two sliders. */}
            {maxConnections > 16 && (
              <p className="t-caption mt-1" style={{ color: "var(--amber-text)" }}>
                Above about 16, Google starts answering with its “Sorry” page instead of data and
                transfers fail. Throughput is limited by Drive’s per-connection rate anyway, so more
                sockets rarely help.
              </p>
            )}
          </div>

          <Divider />

          <Group
            title="Download order"
            body="Which files are taken first. Applies the next time you press Start; files already in flight finish as they are."
          >
            <div className="flex gap-2" role="radiogroup" aria-label="Download order">
              <Choice
                active={settings.download_order === "name"}
                onClick={() => update({ download_order: "name" })}
                title="By name"
                body="A to Z, folder by folder"
              />
              <Choice
                active={settings.download_order === "largest_first"}
                onClick={() => update({ download_order: "largest_first" })}
                title="Largest first"
                body="Big files start early"
              />
              <Choice
                active={settings.download_order === "smallest_first"}
                onClick={() => update({ download_order: "smallest_first" })}
                title="Smallest first"
                body="Quick wins finish sooner"
              />
            </div>
          </Group>

          <Divider />

          <Group
            title="Bandwidth limit"
            body="A cap across every connection at once, not per connection. Set it below your line speed to leave room for everything else on the network."
          >
            <Slider
              label="Limit (Mbps)"
              value={settings.rate_limit_mbps}
              min={0}
              max={1000}
              step={10}
              format={(v) => (v === 0 ? "Off" : `${v}`)}
              onChange={(v) => update({ rate_limit_mbps: v })}
            />
            <p className="t-caption -mt-1">
              {settings.rate_limit_mbps === 0
                ? "No limit. Transfers use whatever the line gives them."
                : `About ${Math.round(settings.rate_limit_mbps / 8)} MB/s.`}
            </p>
          </Group>
        </Section>

        <Section
          id="s-schedule"
          title="Schedule"
          body="When transfers may run, and what the computer does while they do."
        >
          <Toggle
            label="Only run between set hours"
            hint="Pause transfers outside these hours. Running jobs stop at the boundary and keep their progress; nothing starts on its own."
            checked={settings.schedule_enabled}
            onChange={(v) => update({ schedule_enabled: v })}
          />

          {settings.schedule_enabled && (
            <div className="grid gap-3">
              <div className="grid sm:grid-cols-2 gap-x-6 gap-y-4">
                <Slider
                  label="Start"
                  value={settings.schedule_start_hour}
                  min={0}
                  max={23}
                  format={hour}
                  onChange={(v) => update({ schedule_start_hour: v })}
                />
                <Slider
                  label="Stop"
                  value={settings.schedule_end_hour}
                  min={0}
                  max={23}
                  format={hour}
                  onChange={(v) => update({ schedule_end_hour: v })}
                />
              </div>
              <p className="t-caption">
                {settings.schedule_start_hour === settings.schedule_end_hour
                  ? "Start and stop are the same hour, which means all day."
                  : `Transfers run ${hour(settings.schedule_start_hour)} to ${hour(
                      settings.schedule_end_hour,
                    )}${
                      settings.schedule_start_hour > settings.schedule_end_hour
                        ? " the next morning."
                        : "."
                    }`}
              </p>
            </div>
          )}

          <Divider />

          <Toggle
            label="Keep the computer awake"
            hint="Windows sleeps after 15–30 minutes of no input, and a running download is not input. Without this an overnight job is suspended and every connection dies."
            checked={settings.keep_awake}
            onChange={(v) => update({ keep_awake: v })}
          />
          <Toggle
            label="Notify me when a job finishes"
            hint="A long job finishes when you are not watching, which is rather the point."
            checked={settings.notify_on_finish}
            onChange={(v) => update({ notify_on_finish: v })}
          />
        </Section>

        <Section id="s-storage" title="Storage" body="Where files pass through on the way down, and what Google’s own documents become.">
          <TempFolder settings={settings} update={update} />

          <Divider />

          <Group
            title="Google Docs, Sheets and Slides"
            body="These have no downloadable file, so they are converted on the way out."
          >
            <div className="flex gap-2">
              <Choice
                active={!settings.export_pdf}
                onClick={() => update({ export_pdf: false })}
                title="Office formats"
                body=".docx, .xlsx, .pptx; editable"
              />
              <Choice
                active={settings.export_pdf}
                onClick={() => update({ export_pdf: true })}
                title="PDF"
                body="Fixed layout, not editable"
              />
            </div>
          </Group>
        </Section>

        <NetworkSection settings={settings} stored={stored} update={update} />

        <ControlSection onError={onError} />
        <AppearanceSection />
        <LogSection onError={onError} />
      </div>
    </Page>
  );
}

/**
 * How Spillway reaches Google.
 *
 * Three choices rather than a free-form URL: nearly everyone either has a
 * proxy set in Windows already, or has a SOCKS5 port from a local proxy tool,
 * or wants neither. Test checks the route before it is saved — a proxy that is
 * wrong otherwise shows up as every transfer failing.
 */
function NetworkSection({
  settings,
  stored,
  update,
}: {
  settings: Settings;
  stored: Settings | null;
  update: (patch: Partial<Settings>) => void;
}) {
  const [testing, setTesting] = useState(false);
  const [result, setResult] = useState<{ ok: boolean; text: string } | null>(null);
  const [showPassword, setShowPassword] = useState(false);
  const mode = settings.proxy_mode;
  // The saved password is bound to the proxy it was entered for, and the
  // backend will not send it anywhere else. Say so, rather than promising a
  // saved password that will not be used.
  const sameProxy =
    stored !== null &&
    stored.proxy_host.trim().toLowerCase() === settings.proxy_host.trim().toLowerCase() &&
    stored.proxy_port === settings.proxy_port &&
    stored.proxy_username.trim() === settings.proxy_username.trim();
  const hasUsablePassword = settings.proxy_has_password && sameProxy;
  const passwordForOtherProxy = settings.proxy_has_password && !sameProxy;

  const change = (patch: Partial<Settings>) => {
    setResult(null);
    update(patch);
  };

  const test = async () => {
    setTesting(true);
    setResult(null);
    try {
      setResult({ ok: true, text: await api.testProxy(settings) });
    } catch (e) {
      setResult({ ok: false, text: errorMessage(e) });
    } finally {
      setTesting(false);
    }
  };

  return (
    <Section
      id="s-network"
      title="Network"
      body="How Spillway reaches Google, for downloads, uploads and sign-in alike. A change applies to the next transfer; one already running keeps its route."
    >
      <div>
        <div className="flex gap-2" role="radiogroup" aria-label="Connection">
          <Choice
            active={mode === "system"}
            onClick={() => change({ proxy_mode: "system" })}
            title="System proxy"
            body="Whatever Windows uses"
          />
          <Choice
            active={mode === "socks5"}
            onClick={() => change({ proxy_mode: "socks5" })}
            title="SOCKS5"
            body="A proxy you enter here"
          />
          <Choice
            active={mode === "none"}
            onClick={() => change({ proxy_mode: "none" })}
            title="No proxy"
            body="Connect directly"
          />
        </div>

        <p className="t-caption mt-2">
          {mode === "system" &&
            "Uses the proxy set in Windows Settings → Network & internet → Proxy, under “Manual proxy setup”. A setup script (PAC) is not read. If your proxy tool only offers that, choose SOCKS5 and enter its port."}
          {mode === "none" &&
            "Ignores any proxy Windows or the environment names. Use this if a system proxy is set for other apps but should not carry Spillway’s traffic."}
          {mode === "socks5" &&
            "Google’s addresses are looked up by the proxy, not this computer, so this also works where local DNS for Google is blocked."}
        </p>
      </div>

      {mode === "socks5" && (
        <div className="grid gap-3">
          <div className="grid grid-cols-[1fr_110px] gap-2.5">
            <Field label="Address" hint="Host name or IP, without socks5://">
              <Input
                value={settings.proxy_host}
                onChange={(v) => change({ proxy_host: v })}
                mono
                placeholder="127.0.0.1"
              />
            </Field>
            <Field label="Port">
              <Input
                value={settings.proxy_port ? String(settings.proxy_port) : ""}
                onChange={(v) => {
                  const n = Number(v.replace(/\D/g, ""));
                  change({ proxy_port: Number.isFinite(n) ? Math.min(n, 65535) : 0 });
                }}
                mono
                placeholder="1080"
              />
            </Field>
          </div>
          <div className="grid grid-cols-2 gap-2.5">
            <Field label="Username" hint="Optional. Leave empty if the proxy has no login.">
              <Input
                value={settings.proxy_username}
                onChange={(v) => change({ proxy_username: v })}
              />
            </Field>
            <Field
              label="Password"
              hint={
                hasUsablePassword
                  ? "Saved in Windows Credential Manager. Leave empty to keep it."
                  : passwordForOtherProxy
                    ? "The saved password belongs to the previous proxy and will not be sent here. Enter this one’s."
                    : "Stored in Windows Credential Manager, never in a file."
              }
            >
              <div className="flex gap-1">
                <div className="flex-1 min-w-0">
                  <Input
                    type={showPassword ? "text" : "password"}
                    value={settings.proxy_password ?? ""}
                    onChange={(v) => change({ proxy_password: v })}
                    placeholder={hasUsablePassword ? "••••••••" : ""}
                  />
                </div>
                <Button
                  variant="plain"
                  onClick={() => setShowPassword((v) => !v)}
                  label={showPassword ? "Hide password" : "Show password"}
                >
                  {showPassword ? <EyeOff size={14} aria-hidden /> : <Eye size={14} aria-hidden />}
                </Button>
              </div>
            </Field>
          </div>
        </div>
      )}

      <div className="flex items-start gap-3">
        <Button onClick={test} loading={testing}>
          Test connection
        </Button>
        {result && (
          <p
            role={result.ok ? "status" : "alert"}
            className="t-caption flex-1 min-w-0 pt-2 selectable"
            style={{ color: result.ok ? "var(--green-text)" : "var(--red-text)" }}
          >
            {result.text}
          </p>
        )}
      </div>
    </Section>
  );
}

/** Follows Windows by default; the override is for when that is wrong for you. */
function AppearanceSection() {
  const [theme, setTheme] = useState<Theme>(() => storedTheme());
  const pick = (t: Theme) => {
    setTheme(t);
    applyTheme(t);
  };

  return (
    <Section
      id="s-look"
      title="Appearance"
      body="Follows Windows unless you pick one. Useful if a transfer runs overnight on a machine set to light. Applies at once."
    >
      <div className="flex gap-2">
        <Choice active={theme === "system"} onClick={() => pick("system")} title="System" body="Match Windows" />
        <Choice active={theme === "light"} onClick={() => pick("light")} title="Light" body="Always light" />
        <Choice active={theme === "dark"} onClick={() => pick("dark")} title="Dark" body="Always dark" />
      </div>
    </Section>
  );
}

/// The activity log. Present because when a transfer failed there was no way to
/// find out why without a debugger attached.
function LogSection({ onError }: { onError: (m: string) => void }) {
  const [log, setLog] = useState<string | null>(null);
  const [folder, setFolder] = useState("");

  useEffect(() => {
    api.dataFolder().then(setFolder).catch(() => {});
  }, []);

  const load = async () => {
    try {
      setLog(await api.recentLog(400));
    } catch (e) {
      onError(errorMessage(e));
    }
  };

  return (
    <Section id="s-log" title="Activity log" body="What Spillway did and why a file failed, newest last.">
      <div className="flex items-center gap-3">
        <div className="min-w-0 flex-1">
          <div className="t-label">Kept in</div>
          <div className="t-caption mono selectable truncate" title={folder}>
            {folder}
          </div>
        </div>
        <div className="flex gap-1.5 shrink-0">
          <Button onClick={load}>{log === null ? "Show log" : "Refresh"}</Button>
          {folder && (
            <Button
              onClick={() => api.revealFolder(folder).catch((e) => onError(errorMessage(e)))}
              label="Open the folder in Explorer"
            >
              <FolderOpen size={14} aria-hidden />
            </Button>
          )}
        </div>
      </div>
      {log !== null && (
        <pre
          className="mono selectable max-h-72 overflow-auto whitespace-pre-wrap break-words rounded-[var(--r-md)] px-2.5 py-2 m-0"
          style={{ background: "var(--sunken)", color: "var(--fg-secondary)" }}
        >
          {log || "(empty)"}
        </pre>
      )}
    </Section>
  );
}

/**
 * Download to a fast drive first, then move each finished file into place.
 *
 * Parallel chunks write all over a file at once, which a hard drive answers by
 * seeking itself to a crawl. Downloading to an SSD and moving the finished file
 * turns that into one long sequential write.
 */
function TempFolder({
  settings,
  update,
}: {
  settings: Settings;
  update: (patch: Partial<Settings>) => void;
}) {
  const choose = async () => {
    const picked = await open({ directory: true, title: "Temp folder for downloads" });
    if (typeof picked === "string") update({ temp_dir: picked });
  };
  const on = settings.temp_dir.trim() !== "";

  return (
    <Group
      title="Temp folder"
      body="Download to this folder first, then move each finished file into its destination. Put it on an SSD when the destination is a hard drive: the hard drive then gets one steady copy per file instead of many chunks written at once. It only helps when it is on a different drive from the destination, and it can't be inside one."
    >
      <div className="flex gap-2">
        <Input
          value={settings.temp_dir}
          onChange={(v) => update({ temp_dir: v })}
          placeholder="None: download straight into the destination"
          mono
        />
        <Button onClick={choose}>Choose</Button>
        {on && (
          <Button variant="plain" onClick={() => update({ temp_dir: "" })}>
            Clear
          </Button>
        )}
      </div>

      {on && (
        <div className="grid gap-2">
          <Slider
            label="Files moved at once"
            value={settings.moves_at_once}
            min={1}
            max={8}
            onChange={(v) => update({ moves_at_once: v })}
          />
          <p className="t-caption">
            {settings.moves_at_once === 1
              ? "One at a time, which is kindest to a hard drive."
              : `${settings.moves_at_once} finished files copy to their destination at the same time.`}{" "}
            The temp folder needs room for the files downloading plus the ones waiting to move;
            when moving falls behind, downloads wait for it. Changes apply from the next Start, and
            files already part-way through finish where they started.
          </p>
        </div>
      )}
    </Group>
  );
}

/**
 * Lets a program on this computer, such as Claude's Spillway bridge, drive the
 * running app. Off by default. These switches act at once and are remembered;
 * they are not part of "Save settings".
 */
function ControlSection({ onError }: { onError: (m: string) => void }) {
  const [status, setStatus] = useState<ControlStatus | null>(null);

  useEffect(() => {
    api.controlStatus().then(setStatus).catch((e) => onError(errorMessage(e)));
  }, [onError]);

  const apply = async (enabled: boolean, destructive: boolean) => {
    try {
      setStatus(await api.setControl(enabled, destructive));
    } catch (e) {
      onError(errorMessage(e));
    }
  };

  return (
    <Section
      id="s-claude"
      title="Claude control"
      body="Lets Claude's Spillway bridge see and drive this app: start and pause jobs, change settings, read progress and the log. It only listens on this computer, needs a secret that changes every time Spillway starts, and never sees your Google sign-in. These switches apply at once."
    >
      {status && (
        <>
          <Toggle
            label="Allow Claude control"
            hint={
              status.enabled && status.port
                ? `On, listening on 127.0.0.1:${status.port}.`
                : "Off. Nothing is listening."
            }
            checked={status.enabled}
            onChange={(v) => void apply(v, status.allow_destructive)}
          />
          {status.enabled && (
            <Toggle
              label="Allow destructive actions"
              hint="Deleting a job record, moving a job's folder (which deletes the original), and sending files to Google Drive. Even then Claude has to ask you first."
              checked={status.allow_destructive}
              onChange={(v) => void apply(true, v)}
            />
          )}
        </>
      )}
    </Section>
  );
}

/** 0-23 as a wall-clock label, which is how a schedule is actually read. */
function hour(h: number): string {
  return `${String(h).padStart(2, "0")}:00`;
}
