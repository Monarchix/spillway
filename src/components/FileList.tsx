/**
 * The transfer list: folders that collapse, files that don't.
 *
 * A job here can hold tens of thousands of files across dozens of folders. A
 * flat list of full paths is technically complete and practically unreadable —
 * you cannot tell which shoot is finished, and the four files actually moving
 * are somewhere around row 6,000.
 *
 * So: one row per folder with its own progress, expanded on demand, and the
 * in-flight files pinned above everything. Folder totals are summed in SQL
 * rather than here, because summing 20,000 rows in the renderer every second is
 * how you get a UI that stutters while the engine is busy.
 */
import { useEffect, useRef, useState } from "react";
import { motion } from "motion/react";
import {
  ChevronRight,
  CircleSlash,
  Copy,
  ExternalLink,
  FileSymlink,
  FolderOpen,
  RotateCw,
  Zap,
} from "lucide-react";
import { useVirtualizer } from "@tanstack/react-virtual";

import type { FileRow, FolderRow } from "../api";
import { bytes, eta, rate } from "../lib/format";
import { settle } from "../lib/motion";

export const ROW_HEIGHT = 32;

/** Tones here colour 11px text, so they are the darker, readable set. */
const STATE: Record<string, { label: string; tone: string }> = {
  complete: { label: "Done", tone: "var(--green-text)" },
  downloading: { label: "Downloading", tone: "var(--amber-text)" },
  // Downloaded, and being copied out of the temp folder or waiting its turn.
  moving: { label: "Moving", tone: "var(--amber-text)" },
  pending: { label: "Queued", tone: "var(--fg-secondary)" },
  failed: { label: "Failed", tone: "var(--red-text)" },
  skipped: { label: "Skipped", tone: "var(--fg-secondary)" },
};

/** What the list renders: a folder header, or a file inside an open folder. */
export type ListRow =
  | { kind: "folder"; folder: FolderRow; open: boolean; prioritized: boolean }
  | { kind: "file"; file: FileRow; nested: boolean };

export interface RowActions {
  onReveal: (relPath: string) => void;
  onCancel: (relPath: string) => void;
  onRetry: (relPath: string) => void;
  onPrioritize: (folder: string) => void;
  onCopyPath: (relPath: string) => void;
  onOpenInDrive: (relPath: string) => void;
  onOpen: (relPath: string) => void;
}

/**
 * Flatten folders and their open children into one array.
 *
 * One array rather than nested lists because the whole thing is virtualized —
 * the virtualizer needs a single index space, and a folder holding 4,000 files
 * must not render 4,000 nodes just because it is open.
 */
export function buildRows(
  folders: readonly FolderRow[],
  expanded: ReadonlySet<string>,
  children: Readonly<Record<string, FileRow[]>>,
  prioritized: ReadonlySet<string>,
): ListRow[] {
  const out: ListRow[] = [];
  for (const folder of folders) {
    const open = expanded.has(folder.folder);
    out.push({
      kind: "folder",
      folder,
      open,
      prioritized: prioritized.has(folder.folder),
    });
    if (!open) continue;
    for (const file of children[folder.folder] ?? []) {
      out.push({ kind: "file", file, nested: true });
    }
  }
  return out;
}

/** The bar drawn into a row rather than beside it, so nothing changes height. */
function RowProgress({ pct, tone }: { pct: number; tone: string }) {
  if (pct <= 0) return null;
  return (
    <>
      <motion.div
        className="absolute left-0 top-0 bottom-0 pointer-events-none"
        style={{ background: `color-mix(in srgb, ${tone} 13%, transparent)` }}
        initial={false}
        animate={{ width: `${pct}%` }}
        transition={settle}
        aria-hidden
      />
      <motion.div
        className="absolute left-0 bottom-0 pointer-events-none"
        style={{ height: 2, background: tone }}
        initial={false}
        animate={{ width: `${pct}%` }}
        transition={settle}
        aria-hidden
      />
    </>
  );
}

function leafName(path: string): string {
  const i = path.lastIndexOf("/");
  return i === -1 ? path : path.slice(i + 1);
}

function FolderHeader({
  row,
  onToggle,
  actions,
}: {
  row: Extract<ListRow, { kind: "folder" }>;
  onToggle: () => void;
  actions: RowActions;
}) {
  const f = row.folder;
  const pct = f.size > 0 ? Math.min(100, (f.done / f.size) * 100) : 0;
  const finished = f.complete === f.files;
  const tone = f.failed > 0 ? "var(--red)" : finished ? "var(--green)" : "var(--tint)";

  return (
    <div
      className="absolute left-0 w-full flex items-center gap-2.5 px-3.5 overflow-hidden cursor-default select-none"
      style={{ height: ROW_HEIGHT, background: "var(--fill-subtle)" }}
      onContextMenu={(e) => {
        e.preventDefault();
        openMenu(e, [
          { label: "Download this folder next", icon: Zap, run: () => actions.onPrioritize(f.folder) },
          { label: "Show in Explorer", icon: FolderOpen, run: () => actions.onReveal(f.folder) },
        ]);
      }}
    >
      <RowProgress pct={pct} tone={tone} />

      <button
        onClick={onToggle}
        aria-expanded={row.open}
        className="relative flex items-center gap-1.5 min-w-0 flex-1 text-left"
      >
        <motion.span
          animate={{ rotate: row.open ? 90 : 0 }}
          transition={settle}
          className="shrink-0 grid place-items-center"
          style={{ color: "var(--fg-tertiary)" }}
          aria-hidden
        >
          <ChevronRight size={13} />
        </motion.span>
        <span className="t-label truncate">{f.folder || "Top level"}</span>
        {row.prioritized && (
          <Zap size={11} className="shrink-0" style={{ color: "var(--amber)" }} aria-label="Downloads next" />
        )}
      </button>

      <span className="relative t-caption tnum shrink-0 tabular-nums">
        {f.complete.toLocaleString()}/{f.files.toLocaleString()}
      </span>
      <span className="relative t-caption tnum shrink-0 w-20 text-right">{bytes(f.size)}</span>
      <span
        className="relative t-caption tnum shrink-0 w-14 text-right"
        style={{ color: f.failed > 0 ? "var(--red-text)" : undefined }}
      >
        {f.failed > 0 ? `${f.failed} failed` : `${Math.round(pct)}%`}
      </span>
    </div>
  );
}

function FileLine({
  file,
  nested,
  speed,
  actions,
}: {
  file: FileRow;
  nested: boolean;
  speed?: number;
  actions: RowActions;
}) {
  const s = STATE[file.state] ?? { label: file.state, tone: "var(--fg-secondary)" };
  const failed = file.state === "failed";
  const active = file.state === "downloading";
  const done = file.state === "complete" ? file.size : file.done;
  const pct = file.size > 0 ? Math.min(100, (done / file.size) * 100) : 0;

  // Only files mid-flight, or stopped mid-flight, get a bar. Drawing one at
  // 100% on every finished row would be noise across the whole list.
  const showBar = (active || (failed && done > 0)) && pct > 0 && pct < 100;
  const barTone = failed ? "var(--red)" : "var(--tint)";
  const remaining = speed && speed > 0 ? eta(file.size - done, speed) : null;

  return (
    <div
      className="row absolute left-0 w-full flex items-center gap-3 overflow-hidden"
      style={{ height: ROW_HEIGHT, paddingLeft: nested ? 32 : 14, paddingRight: 14 }}
      // Only finished files open. Launching a half-written .part would hand the
      // user a corrupt video and no explanation.
      onDoubleClick={() => file.state === "complete" && actions.onOpen(file.path)}
      onContextMenu={(e) => {
        e.preventDefault();
        openMenu(e, [
          { label: "Show in Explorer", icon: FolderOpen, run: () => actions.onReveal(file.path) },
          { label: "Copy path", icon: Copy, run: () => actions.onCopyPath(file.path) },
          ...(file.state === "complete"
            ? [{ label: "Open file", icon: FileSymlink, run: () => actions.onOpen(file.path) }]
            : []),
          {
            label: "Open in Drive",
            icon: ExternalLink,
            run: () => actions.onOpenInDrive(file.path),
          },
          // A moving file is already downloaded: there is nothing to cancel
          // or retry, only a copy that finishes by itself.
          ...(file.state === "moving"
            ? []
            : [
                active || file.state === "pending"
                  ? { label: "Cancel this file", icon: CircleSlash, run: () => actions.onCancel(file.path), danger: true }
                  : { label: "Try again", icon: RotateCw, run: () => actions.onRetry(file.path) },
              ]),
        ]);
      }}
    >
      {showBar && <RowProgress pct={pct} tone={barTone} />}

      <span className="relative flex-1 min-w-0 truncate t-body selectable" title={file.path}>
        {nested ? leafName(file.path) : file.path}
      </span>

      {/* Speed only where it means something. A queued file has no rate, and a
          finished one had its last rate a while ago. */}
      {active && speed !== undefined && speed > 0 && (
        <span className="relative tnum t-caption shrink-0 w-20 text-right">
          {rate(speed)}
        </span>
      )}
      {active && remaining && remaining !== "—" && (
        <span className="relative tnum t-caption shrink-0 w-14 text-right">
          {remaining}
        </span>
      )}

      <span className="relative tnum t-caption text-right shrink-0 whitespace-nowrap">
        {showBar ? `${bytes(done)} / ${bytes(file.size)}` : bytes(file.size)}
      </span>

      <span
        className="relative tnum t-caption w-[74px] text-right shrink-0"
        style={{ color: active ? "var(--amber-text)" : s.tone }}
        role={failed ? "alert" : undefined}
      >
        {active ? `${Math.round(pct)}%` : s.label}
      </span>
    </div>
  );
}

/**
 * The same rows without the virtualizer.
 *
 * For the pinned "in flight" section, which holds at most as many files as
 * there are connections. Nesting one virtualizer's scroll container inside
 * another's is a fight over scroll position that neither wins.
 */
export function PlainFileRows({
  files,
  speeds,
  actions,
}: {
  files: readonly FileRow[];
  speeds: Map<string, number>;
  actions: RowActions;
}) {
  return (
    <div style={{ position: "relative", height: files.length * ROW_HEIGHT }}>
      {files.map((file, i) => (
        <div key={file.path} style={{ position: "absolute", top: i * ROW_HEIGHT, left: 0, width: "100%" }}>
          <FileLine file={file} nested={false} speed={speeds.get(file.path)} actions={actions} />
        </div>
      ))}
    </div>
  );
}

export function FileList({
  rows,
  speeds,
  actions,
  onToggleFolder,
  empty,
}: {
  rows: ListRow[];
  speeds: Map<string, number>;
  actions: RowActions;
  onToggleFolder: (folder: string) => void;
  empty: string;
}) {
  const parentRef = useRef<HTMLDivElement>(null);
  const v = useVirtualizer({
    count: rows.length,
    getScrollElement: () => parentRef.current,
    estimateSize: () => ROW_HEIGHT,
    overscan: 16,
  });

  if (rows.length === 0) {
    return (
      <div className="flex-1 grid place-items-center t-caption px-6 text-center">{empty}</div>
    );
  }

  return (
    <div ref={parentRef} className="flex-1 min-h-0 overflow-auto">
      <div style={{ height: v.getTotalSize(), position: "relative" }}>
        {v.getVirtualItems().map((item) => {
          const row = rows[item.index];
          return (
            <div
              key={item.key}
              style={{ position: "absolute", top: 0, left: 0, width: "100%", transform: `translateY(${item.start}px)` }}
            >
              {row.kind === "folder" ? (
                <FolderHeader
                  row={row}
                  onToggle={() => onToggleFolder(row.folder.folder)}
                  actions={actions}
                />
              ) : (
                <FileLine
                  file={row.file}
                  nested={row.nested}
                  speed={speeds.get(row.file.path)}
                  actions={actions}
                />
              )}
            </div>
          );
        })}
      </div>
    </div>
  );
}

// ------------------------------------------------------------- context menu

interface MenuItem {
  label: string;
  icon: typeof Copy;
  run: () => void;
  danger?: boolean;
}

/**
 * A single menu instance driven imperatively.
 *
 * Right-click is inherently a one-at-a-time interaction, and threading open
 * state through a virtualized list would mean every row re-rendering whenever
 * any row was clicked. One module-level subscriber keeps the rows pure.
 */
let publish: ((state: { x: number; y: number; items: MenuItem[] } | null) => void) | null = null;

function openMenu(e: React.MouseEvent, items: MenuItem[]) {
  publish?.({ x: e.clientX, y: e.clientY, items });
}

export function ContextMenu() {
  const [state, setState] = useState<{ x: number; y: number; items: MenuItem[] } | null>(null);
  const menuRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    publish = setState;
    return () => {
      publish = null;
    };
  }, []);

  useEffect(() => {
    if (!state) return;
    const close = () => setState(null);
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && close();
    // Capture phase: a click that lands on a button behind the menu should
    // close it without also activating that button. A press *inside* the menu
    // must be left alone — this listener runs before React sees the event, so
    // closing here unmounted the item before its click ever fired, and every
    // menu entry silently did nothing.
    const closeOutside = (e: MouseEvent) => {
      if (menuRef.current?.contains(e.target as Node)) return;
      close();
    };
    window.addEventListener("mousedown", closeOutside, true);
    window.addEventListener("keydown", onKey);
    window.addEventListener("resize", close);
    return () => {
      window.removeEventListener("mousedown", closeOutside, true);
      window.removeEventListener("keydown", onKey);
      window.removeEventListener("resize", close);
    };
  }, [state]);

  if (!state) return null;

  // Keep the menu on screen when the click was near an edge.
  const width = 210;
  const height = state.items.length * 30 + 8;
  const x = Math.min(state.x, window.innerWidth - width - 8);
  const y = Math.min(state.y, window.innerHeight - height - 8);

  return (
    <motion.div
      ref={menuRef}
      role="menu"
      initial={{ opacity: 0, scale: 0.96 }}
      animate={{ opacity: 1, scale: 1 }}
      transition={settle}
      className="chrome fixed z-50 rounded-[var(--r-md)] py-1 shadow-lg"
      style={{ left: x, top: y, width, transformOrigin: "top left" }}
    >
      {state.items.map((item) => (
        <button
          key={item.label}
          role="menuitem"
          className="w-full flex items-center gap-2.5 px-3 h-[30px] text-left t-body hover:bg-[var(--fill)]"
          style={{ color: item.danger ? "var(--red-text)" : undefined }}
          onClick={() => {
            item.run();
            setState(null);
          }}
        >
          <item.icon size={13} aria-hidden />
          {item.label}
        </button>
      ))}
    </motion.div>
  );
}
