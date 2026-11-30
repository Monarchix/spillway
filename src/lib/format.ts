/** Display formatting. Kept pure and separate so it can be unit-tested. */

const UNITS = ["B", "KB", "MB", "GB", "TB", "PB"];

/** Human-readable byte count. Uses 1024 steps, matching what Windows reports. */
export function bytes(n: number): string {
  if (!Number.isFinite(n) || n < 0) return "—";
  if (n < 1024) return `${n} B`;
  let value = n;
  let unit = 0;
  while (value >= 1024 && unit < UNITS.length - 1) {
    value /= 1024;
    unit++;
  }
  // One decimal below 100 keeps the column width stable without losing precision.
  return `${value < 100 ? value.toFixed(1) : Math.round(value)} ${UNITS[unit]}`;
}

export function rate(bytesPerSec: number): string {
  if (bytesPerSec <= 0) return "—";
  return `${bytes(bytesPerSec)}/s`;
}

/** Seconds remaining, rendered coarsely — false precision on an ETA is noise. */
export function eta(remainingBytes: number, bytesPerSec: number): string {
  if (bytesPerSec <= 0 || remainingBytes <= 0) return "—";
  const s = Math.round(remainingBytes / bytesPerSec);
  if (s < 60) return `${s}s`;
  if (s < 3600) return `${Math.floor(s / 60)}m ${s % 60}s`;
  const h = Math.floor(s / 3600);
  return `${h}h ${Math.floor((s % 3600) / 60)}m`;
}

export function percent(done: number, total: number): number {
  if (total <= 0) return 0;
  return Math.min(100, Math.max(0, (done / total) * 100));
}

/** "2026-08-15T09:12:00Z" → "Aug 15, 09:12". Never throws on bad input. */
export function timestamp(iso: string | null): string {
  if (!iso) return "Never";
  const d = new Date(iso.includes("T") ? iso : iso.replace(" ", "T") + "Z");
  if (Number.isNaN(d.getTime())) return iso;
  return d.toLocaleString(undefined, {
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  });
}

/** Trim the middle of a long path so both ends stay readable. */
export function midTruncate(path: string, max = 60): string {
  if (path.length <= max) return path;
  const keep = Math.floor((max - 1) / 2);
  return `${path.slice(0, keep)}…${path.slice(-keep)}`;
}
