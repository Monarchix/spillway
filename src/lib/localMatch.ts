/**
 * Match a Drive tree against what is already on disk.
 *
 * Two indexes, because a file can be "already downloaded" in two different ways:
 * it sits where we expect it, or it sits somewhere else entirely because a
 * previous tool organised things differently. Size is the tiebreaker — a name
 * alone is not evidence, and half a dozen cameras all produce `0001.MP4`.
 */
import type { LocalEntry, TreeNode } from "../api";

export type LocalStatus =
  /** Present at the expected path, right size. */
  | "downloaded"
  /** Present at the expected path but a different size — truncated or changed. */
  | "partial"
  /** Same name and exact size, but somewhere else under the folder. */
  | "elsewhere"
  /** Not on disk. */
  | "missing";

export interface LocalIndex {
  byPath: Map<string, number>;
  /** `name|size` → the path it was found at. */
  byNameSize: Map<string, string>;
  count: number;
  bytes: number;
}

const key = (name: string, size: number) => `${name.toLowerCase()}|${size}`;

export function buildIndex(entries: readonly LocalEntry[]): LocalIndex {
  const byPath = new Map<string, number>();
  const byNameSize = new Map<string, string>();
  let bytes = 0;

  for (const e of entries) {
    byPath.set(e.rel.toLowerCase(), e.size);
    // First writer wins, so the reported location is stable across runs.
    const k = key(e.name, e.size);
    if (!byNameSize.has(k)) byNameSize.set(k, e.rel);
    bytes += e.size;
  }
  return { byPath, byNameSize, count: entries.length, bytes };
}

export function statusFor(node: TreeNode, index: LocalIndex): LocalStatus {
  const localSize = index.byPath.get(node.path.toLowerCase());
  if (localSize !== undefined) {
    // Drive reports no size for exported Docs, so any local file counts.
    if (node.size === 0 || localSize === node.size) return "downloaded";
    return "partial";
  }
  if (node.size > 0 && index.byNameSize.has(key(node.name, node.size))) {
    return "elsewhere";
  }
  return "missing";
}

/** Where a file matched by name and size actually lives. */
export function foundAt(node: TreeNode, index: LocalIndex): string | undefined {
  return index.byNameSize.get(key(node.name, node.size));
}

export interface MatchSummary {
  downloaded: number;
  partial: number;
  elsewhere: number;
  missing: number;
  missingBytes: number;
  /** Bytes the scan proved you already have, and can therefore skip. */
  savedBytes: number;
}

export function summarize(root: TreeNode, index: LocalIndex): MatchSummary {
  const s: MatchSummary = {
    downloaded: 0,
    partial: 0,
    elsewhere: 0,
    missing: 0,
    missingBytes: 0,
    savedBytes: 0,
  };
  const walk = (n: TreeNode) => {
    if (n.isFolder) {
      n.children.forEach(walk);
      return;
    }
    const st = statusFor(n, index);
    s[st] += 1;
    if (st === "missing" || st === "partial") s.missingBytes += n.size;
    else s.savedBytes += n.size;
  };
  walk(root);
  return s;
}

/**
 * Paths to switch off so only what is genuinely absent gets downloaded.
 *
 * `partial` is treated as missing on purpose: a file of the wrong size is not a
 * file you have. `elsewhere` counts as present — re-fetching 50 GB because a
 * folder was renamed would be the exact waste this feature exists to prevent.
 */
export function pathsAlreadyPresent(root: TreeNode, index: LocalIndex): string[] {
  const out: string[] = [];
  const walk = (n: TreeNode) => {
    if (n.isFolder) {
      n.children.forEach(walk);
      return;
    }
    const st = statusFor(n, index);
    if (st === "downloaded" || st === "elsewhere") out.push(n.path);
  };
  walk(root);
  return out;
}

/** Roll child statuses up so a folder row can summarise what is under it. */
export function folderStatus(
  node: TreeNode,
  index: LocalIndex,
): "complete" | "none" | "some" {
  let have = 0;
  let total = 0;
  const walk = (n: TreeNode) => {
    if (n.isFolder) {
      n.children.forEach(walk);
      return;
    }
    total += 1;
    const st = statusFor(n, index);
    if (st === "downloaded" || st === "elsewhere") have += 1;
  };
  walk(node);
  if (total === 0) return "none";
  if (have === total) return "complete";
  return have === 0 ? "none" : "some";
}
