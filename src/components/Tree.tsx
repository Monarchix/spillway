/**
 * Folder and file picker, with what is already on disk marked in place.
 *
 * Selection is held as *excluded* paths, mirroring the backend: a folder left
 * ticked keeps collecting files added to it in Drive later. Rows are flattened
 * from the expansion state and virtualized — a job can hold tens of thousands
 * of files and every one of them is a row.
 */
import { useMemo, useRef, useState } from "react";
import {
  ChevronRight,
  File as FileIcon,
  FileArchive,
  FileText,
  Film,
  Folder,
  Image as ImageIcon,
  Music,
} from "lucide-react";
import { motion } from "motion/react";
import { useVirtualizer } from "@tanstack/react-virtual";

import type { TreeNode } from "../api";
import { bytes } from "../lib/format";
import { folderStatus, statusFor, type LocalIndex } from "../lib/localMatch";
import { snap } from "../lib/motion";

export type Excluded = ReadonlySet<string>;

const ICONS: Record<string, typeof FileIcon> = {
  folder: Folder,
  video: Film,
  image: ImageIcon,
  audio: Music,
  document: FileText,
  archive: FileArchive,
  other: FileIcon,
};

/** A path is off if it, or any folder above it, has been excluded. */
export function isExcluded(path: string, excluded: Excluded): boolean {
  if (excluded.has(path)) return true;
  let rest = path;
  for (let i = rest.lastIndexOf("/"); i !== -1; i = rest.lastIndexOf("/")) {
    rest = rest.slice(0, i);
    if (excluded.has(rest)) return true;
  }
  return false;
}

type CheckState = "on" | "off" | "partial";

function checkState(node: TreeNode, excluded: Excluded): CheckState {
  if (isExcluded(node.path, excluded)) return "off";
  if (!node.isFolder) return "on";
  let seenOn = false;
  let seenOff = false;
  for (const child of node.children) {
    const s = checkState(child, excluded);
    if (s === "partial") return "partial";
    if (s === "on") seenOn = true;
    else seenOff = true;
    if (seenOn && seenOff) return "partial";
  }
  return seenOff && !seenOn ? "off" : "on";
}

function collectPaths(node: TreeNode, into: string[]): void {
  into.push(node.path);
  for (const c of node.children) collectPaths(c, into);
}

export function selectedBytes(node: TreeNode, excluded: Excluded): number {
  if (isExcluded(node.path, excluded)) return 0;
  if (!node.isFolder) return node.size;
  return node.children.reduce((sum, c) => sum + selectedBytes(c, excluded), 0);
}

export function selectedCount(node: TreeNode, excluded: Excluded): number {
  if (isExcluded(node.path, excluded)) return 0;
  if (!node.isFolder) return 1;
  return node.children.reduce((sum, c) => sum + selectedCount(c, excluded), 0);
}

function findNode(root: TreeNode, path: string): TreeNode | null {
  if (root.path === path) return root;
  for (const c of root.children) {
    if (path === c.path || path.startsWith(c.path + "/")) {
      const hit = findNode(c, path);
      if (hit) return hit;
    }
  }
  return null;
}

/**
 * Turn a node on or off, returning the new exclusion set.
 *
 * Re-checking something inside an excluded folder is the awkward case: the
 * ancestor's exclusion has to be pushed down onto its *other* children, or
 * turning one clip back on would quietly re-enable the whole folder.
 */
export function applyToggle(
  root: TreeNode,
  prev: Excluded,
  path: string,
  on: boolean,
): Set<string> {
  const next = new Set(prev);
  const node = findNode(root, path);
  if (!node) return next;

  const descendants: string[] = [];
  collectPaths(node, descendants);
  for (const p of descendants) next.delete(p);

  if (!on) {
    next.add(path);
    return next;
  }

  let current = path;
  while (current.includes("/") || next.has(current)) {
    const parent = current.includes("/") ? current.slice(0, current.lastIndexOf("/")) : "";
    if (parent !== "" && next.has(parent)) {
      next.delete(parent);
      const parentNode = findNode(root, parent);
      if (parentNode) {
        for (const sib of parentNode.children) {
          if (sib.path !== current) next.add(sib.path);
        }
      }
    }
    if (parent === "") break;
    current = parent;
  }
  return next;
}

export function pathsWhere(root: TreeNode, pred: (n: TreeNode) => boolean): string[] {
  const out: string[] = [];
  const walk = (n: TreeNode) => {
    if (n.path && pred(n)) out.push(n.path);
    for (const c of n.children) walk(c);
  };
  walk(root);
  return out;
}

interface Row {
  node: TreeNode;
  depth: number;
}

function flatten(node: TreeNode, expanded: ReadonlySet<string>, depth: number, out: Row[]): void {
  for (const child of node.children) {
    out.push({ node: child, depth });
    if (child.isFolder && expanded.has(child.path)) {
      flatten(child, expanded, depth + 1, out);
    }
  }
}

/** The green/red mark. Text carries the meaning; colour only reinforces it. */
function StatusMark({ node, index }: { node: TreeNode; index: LocalIndex | null }) {
  if (!index) return null;

  if (node.isFolder) {
    const s = folderStatus(node, index);
    if (s === "complete")
      return <Mark tone="green" label="All here" />;
    if (s === "some") return <Mark tone="amber" label="Partly here" />;
    return <Mark tone="red" label="None here" />;
  }

  const s = statusFor(node, index);
  if (s === "downloaded") return <Mark tone="green" label="Downloaded" />;
  if (s === "elsewhere") return <Mark tone="green" label="Found elsewhere" />;
  if (s === "partial") return <Mark tone="amber" label="Incomplete" />;
  return <Mark tone="red" label="Not downloaded" />;
}

function Mark({ tone, label }: { tone: "green" | "red" | "amber"; label: string }) {
  const c = tone === "green" ? "var(--green)" : tone === "red" ? "var(--red)" : "var(--amber)";
  return (
    <span
      className="t-caption inline-flex items-center gap-1 px-1.5 py-[1px] rounded-full shrink-0"
      style={{ color: `var(--${tone}-text)`, background: `color-mix(in srgb, ${c} 13%, transparent)` }}
    >
      <span className="dot" style={{ width: 5, height: 5, background: c, boxShadow: "none" }} />
      {label}
    </span>
  );
}

export function TreePicker({
  root,
  excluded,
  onChange,
  localIndex,
}: {
  root: TreeNode;
  excluded: Excluded;
  onChange: (next: Set<string>) => void;
  localIndex: LocalIndex | null;
}) {
  const [expanded, setExpanded] = useState<Set<string>>(
    () => new Set(root.children.filter((c) => c.isFolder).map((c) => c.path)),
  );

  const rows = useMemo(() => {
    const out: Row[] = [];
    flatten(root, expanded, 0, out);
    return out;
  }, [root, expanded]);

  const parentRef = useRef<HTMLDivElement>(null);
  const virtual = useVirtualizer({
    count: rows.length,
    getScrollElement: () => parentRef.current,
    estimateSize: () => 30,
    overscan: 24,
  });

  const toggleExpand = (path: string) =>
    setExpanded((prev) => {
      const next = new Set(prev);
      if (next.has(path)) next.delete(path);
      else next.add(path);
      return next;
    });

  return (
    <div ref={parentRef} className="max-h-[420px] overflow-auto">
      <div style={{ height: virtual.getTotalSize(), position: "relative" }}>
        {virtual.getVirtualItems().map((item) => {
          const { node, depth } = rows[item.index];
          const state = checkState(node, excluded);
          const Icon = ICONS[node.isFolder ? "folder" : node.kind] ?? FileIcon;
          const off = state === "off";
          const open = expanded.has(node.path);

          return (
            <div
              key={item.key}
              className="absolute left-0 w-full flex items-center gap-2 pr-2.5 rounded-[var(--r-sm)]"
              style={{
                height: item.size,
                transform: `translateY(${item.start}px)`,
                paddingLeft: 6 + depth * 15,
                opacity: off ? 0.42 : 1,
                transition: "opacity 160ms cubic-bezier(0.2,0,0,1)",
              }}
              onMouseEnter={(e) => (e.currentTarget.style.background = "var(--fill)")}
              onMouseLeave={(e) => (e.currentTarget.style.background = "transparent")}
            >
              {node.isFolder ? (
                <button
                  onClick={() => toggleExpand(node.path)}
                  className="shrink-0 grid place-items-center w-[18px] h-[18px] rounded"
                  aria-label={open ? "Collapse" : "Expand"}
                  aria-expanded={open}
                >
                  {/* The chevron rotates rather than swapping glyphs, so the
                      disclosure reads as one object turning. */}
                  <motion.span
                    animate={{ rotate: open ? 90 : 0 }}
                    transition={snap}
                    style={{ display: "grid", placeItems: "center" }}
                  >
                    <ChevronRight size={13} style={{ color: "var(--fg-tertiary)" }} aria-hidden />
                  </motion.span>
                </button>
              ) : (
                <span className="w-[18px] shrink-0" />
              )}

              <input
                type="checkbox"
                checked={state === "on"}
                ref={(el) => {
                  // Indeterminate is a property, never an attribute.
                  if (el) el.indeterminate = state === "partial";
                }}
                onChange={(e) => onChange(applyToggle(root, excluded, node.path, e.target.checked))}
                className="shrink-0"
                aria-label={`Include ${node.name}`}
              />

              <Icon
                size={14}
                className="shrink-0"
                style={{ color: node.isFolder ? "var(--tint)" : "var(--fg-secondary)" }}
                aria-hidden
              />

              <span
                className="flex-1 min-w-0 truncate t-body"
                title={node.path}
                style={node.junk ? { color: "var(--fg-tertiary)", fontStyle: "italic" } : undefined}
              >
                {node.name}
              </span>

              <StatusMark node={node} index={localIndex} />

              {node.isFolder && (
                <span className="tnum t-caption shrink-0 w-12 text-right">
                  {node.fileCount.toLocaleString()}
                </span>
              )}
              <span className="tnum t-caption shrink-0 w-[68px] text-right">
                {bytes(node.size)}
              </span>
            </div>
          );
        })}
      </div>
    </div>
  );
}
