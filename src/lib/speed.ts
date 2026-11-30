/**
 * Per-file throughput, derived from successive polls.
 *
 * The engine reports one aggregated figure for the whole job, which is the right
 * thing to send at 10 Hz — but it cannot tell you that one particular file is
 * crawling. Rather than add per-file events to the hot path, this differentiates
 * the `done` byte counts the file list is already fetching.
 */

/** A file's byte count at a moment in time. */
interface Sample {
  done: number;
  at: number;
}

/** Exponential smoothing factor. A raw difference between two polls jitters
 *  hard — a chunk boundary can land either side of the sample and double or
 *  halve the apparent rate. */
const SMOOTHING = 0.4;

/** Below this, a sample gap is too short to divide by meaningfully. */
const MIN_INTERVAL_MS = 200;

/** Drop a file's history after this long without a sample; it is not moving. */
const STALE_MS = 15_000;

export class SpeedTracker {
  private samples = new Map<string, Sample>();
  private rates = new Map<string, number>();

  /**
   * Record the current byte counts and return bytes/sec per path.
   *
   * Only paths present in `rows` survive: a file that finished should stop
   * advertising the speed it had at the instant it completed.
   */
  update(rows: readonly { path: string; done: number }[], now = Date.now()): Map<string, number> {
    const seen = new Set<string>();

    for (const row of rows) {
      seen.add(row.path);
      const prev = this.samples.get(row.path);
      this.samples.set(row.path, { done: row.done, at: now });

      if (!prev) continue;
      const elapsed = now - prev.at;
      if (elapsed < MIN_INTERVAL_MS) {
        // Keep the earlier sample rather than dividing by a near-zero interval,
        // which produces a wild figure that the smoothing then carries for
        // several seconds.
        this.samples.set(row.path, prev);
        continue;
      }

      // A negative delta means the file restarted — report zero rather than a
      // nonsensical negative speed.
      const delta = Math.max(0, row.done - prev.done);
      const instant = (delta / elapsed) * 1000;
      const last = this.rates.get(row.path);
      this.rates.set(
        row.path,
        last === undefined ? instant : last * (1 - SMOOTHING) + instant * SMOOTHING,
      );
    }

    for (const [path, sample] of this.samples) {
      if (!seen.has(path) && now - sample.at > STALE_MS) {
        this.samples.delete(path);
        this.rates.delete(path);
      }
    }

    return new Map(this.rates);
  }

  reset(): void {
    this.samples.clear();
    this.rates.clear();
  }
}
