//! Segment planning and resume arithmetic.
//!
//! Splitting a large file into parallel byte ranges is the only way to fill a
//! fast link — a single Drive connection tops out well below 1 Gbps. Pure — no I/O.

pub const DEFAULT_SEGMENT_SIZE: u64 = 8 * 1024 * 1024;
pub const DEFAULT_SPLIT_THRESHOLD: u64 = 16 * 1024 * 1024;

/// Hard ceiling on segments per file.
///
/// A fixed 8 MB segment turns a 52 GB camera file into 6,691 segments — 6,691
/// database rows written inside one transaction, and 6,691 futures allocated up
/// front. That is what stalled the first real run. Only `segment_concurrency`
/// segments are ever in flight, so a high count buys nothing: resume granularity
/// comes from the journal interval *within* a segment, not from segment size.
pub const MAX_SEGMENTS: u64 = 64;

/// One contiguous byte range of a file, with how much of it is already on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Segment {
    pub idx: u32,
    /// First byte, inclusive.
    pub start: u64,
    /// Last byte, inclusive — matches HTTP `Range` semantics exactly.
    pub end: u64,
    pub done: u64,
}

impl Segment {
    pub fn byte_len(&self) -> u64 {
        self.end - self.start + 1
    }

    pub fn is_complete(&self) -> bool {
        self.done >= self.byte_len()
    }

    /// The range still needed, as an inclusive `(start, end)` pair for a `Range` header.
    /// `None` once the segment is finished.
    pub fn remaining_range(&self) -> Option<(u64, u64)> {
        if self.is_complete() {
            None
        } else {
            Some((self.start + self.done, self.end))
        }
    }
}

/// Split `size` bytes into segments.
///
/// Files at or below `split_threshold` stay whole: the parallelism overhead is not
/// worth it, and most Drive folders are mostly small files. A zero-byte file yields
/// no segments — the caller just creates an empty file.
pub fn plan(size: u64, segment_size: u64, split_threshold: u64) -> Vec<Segment> {
    if size == 0 {
        return Vec::new();
    }
    if size <= split_threshold || segment_size == 0 {
        return vec![Segment {
            idx: 0,
            start: 0,
            end: size - 1,
            done: 0,
        }];
    }

    // Grow the segment rather than the count once the requested size would push
    // the file past MAX_SEGMENTS.
    let effective = effective_segment_size(size, segment_size);
    let count = size.div_ceil(effective);
    (0..count)
        .map(|i| {
            let start = i * effective;
            let end = (start + effective - 1).min(size - 1);
            Segment {
                idx: i as u32,
                start,
                end,
                done: 0,
            }
        })
        .collect()
}

/// The segment size actually used: the requested one, enlarged just enough that
/// the file needs no more than `MAX_SEGMENTS` of them.
pub fn effective_segment_size(size: u64, requested: u64) -> u64 {
    if requested == 0 {
        return size.max(1);
    }
    if size.div_ceil(requested) <= MAX_SEGMENTS {
        requested
    } else {
        size.div_ceil(MAX_SEGMENTS)
    }
}

/// Whether a plan loaded from the journal is still usable for a file of `size`.
///
/// Guards two cases. A plan written by an older build can carry a segmentation
/// this build would never produce — reusing it would resurrect the thousands of
/// tiny segments that caused the original stall. And if the file changed size on
/// Drive, the old boundaries no longer describe it at all.
pub fn is_valid_plan(plan: &[Segment], size: u64) -> bool {
    if size == 0 {
        return plan.is_empty();
    }
    if plan.is_empty() || plan.len() as u64 > MAX_SEGMENTS {
        return false;
    }
    // Must tile [0, size-1] exactly, in order, with no gap or overlap.
    let mut expected_start = 0u64;
    for (i, s) in plan.iter().enumerate() {
        if s.start != expected_start || s.end < s.start || s.done > s.byte_len() {
            return false;
        }
        if i as u32 != s.idx {
            return false;
        }
        expected_start = s.end + 1;
    }
    expected_start == size
}

/// Carry recorded progress from an old segmentation onto a new one.
///
/// Re-planning happens whenever a build changes how files are split. Without
/// this, updating the app mid-transfer silently discards every byte already
/// fetched for any in-flight file — a 50 GB download restarting from zero
/// because the segment size changed.
///
/// Each old segment covers `[start, start + done)`. A new segment can only claim
/// progress that is *contiguous from its own start*, because segments download
/// out of order and the file is full of holes; anything past the first gap has
/// to be re-fetched or the file ends up spliced.
pub fn remap_progress(old: &[Segment], new: &mut [Segment]) {
    if old.is_empty() {
        return;
    }
    // Covered byte ranges, merged, so a lookup can walk them in order.
    let mut covered: Vec<(u64, u64)> = old
        .iter()
        .filter(|s| s.done > 0)
        .map(|s| (s.start, s.start + s.done.min(s.byte_len())))
        .collect();
    covered.sort_by_key(|r| r.0);

    let mut merged: Vec<(u64, u64)> = Vec::with_capacity(covered.len());
    for (start, end) in covered {
        match merged.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => merged.push((start, end)),
        }
    }

    for seg in new.iter_mut() {
        // How far the coverage runs unbroken from this segment's start.
        let reach = merged
            .iter()
            .find(|(s, e)| *s <= seg.start && *e > seg.start)
            .map(|(_, e)| *e)
            .unwrap_or(seg.start);
        seg.done = reach.saturating_sub(seg.start).min(seg.byte_len());
    }
}

/// Discard progress the file on disk cannot actually back.
///
/// The journal is flushed on a timer, so a hard kill can leave it claiming more
/// than was written. Resuming past the real end of the file would leave a hole
/// and produce a file that fails its checksum after a full download.
pub fn clamp_to_file_len(plan: &mut [Segment], file_len: u64) {
    for seg in plan.iter_mut() {
        if seg.start >= file_len {
            seg.done = 0;
        } else {
            seg.done = seg.done.min(file_len - seg.start).min(seg.byte_len());
        }
    }
}

/// Total bytes already downloaded across all segments.
pub fn total_done(segments: &[Segment]) -> u64 {
    segments.iter().map(|s| s.done).sum()
}

/// Whether every segment is finished.
pub fn all_complete(segments: &[Segment]) -> bool {
    segments.iter().all(Segment::is_complete)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const SEG: u64 = 8 * 1024 * 1024;
    const THRESH: u64 = 16 * 1024 * 1024;

    #[test]
    fn small_file_is_a_single_segment() {
        let segs = plan(100, SEG, THRESH);
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].start, 0);
        assert_eq!(segs[0].end, 99);
        assert_eq!(segs[0].byte_len(), 100);
    }

    #[test]
    fn file_at_threshold_is_not_split() {
        assert_eq!(plan(THRESH, SEG, THRESH).len(), 1);
    }

    #[test]
    fn file_above_threshold_splits_with_a_short_final_segment() {
        let segs = plan(20 * 1024 * 1024, SEG, THRESH);
        assert_eq!(segs.len(), 3);
        assert_eq!((segs[0].start, segs[0].end), (0, SEG - 1));
        assert_eq!((segs[1].start, segs[1].end), (SEG, 2 * SEG - 1));
        assert_eq!(
            (segs[2].start, segs[2].end),
            (2 * SEG, 20 * 1024 * 1024 - 1)
        );
        // Segments must tile the file exactly — no gap, no overlap.
        assert_eq!(
            segs.iter().map(Segment::byte_len).sum::<u64>(),
            20 * 1024 * 1024
        );
    }

    #[test]
    fn exact_multiple_has_no_trailing_empty_segment() {
        let segs = plan(24 * 1024 * 1024, SEG, THRESH);
        assert_eq!(segs.len(), 3);
        assert!(segs.iter().all(|s| s.byte_len() == SEG));
    }

    #[test]
    fn zero_byte_file_yields_no_segments() {
        assert!(plan(0, SEG, THRESH).is_empty());
    }

    #[test]
    fn remaining_range_resumes_from_the_partial_offset() {
        let s = Segment {
            idx: 1,
            start: 1000,
            end: 1999,
            done: 400,
        };
        assert_eq!(s.remaining_range(), Some((1400, 1999)));
        assert!(!s.is_complete());
    }

    #[test]
    fn completed_segment_has_no_remaining_range() {
        let s = Segment {
            idx: 0,
            start: 0,
            end: 99,
            done: 100,
        };
        assert!(s.is_complete());
        assert_eq!(s.remaining_range(), None);
    }

    #[test]
    fn overshoot_counts_as_complete_rather_than_panicking() {
        // A duplicated write should never make remaining_range compute a
        // start beyond end, which would produce an invalid Range header.
        let s = Segment {
            idx: 0,
            start: 0,
            end: 99,
            done: 150,
        };
        assert!(s.is_complete());
        assert_eq!(s.remaining_range(), None);
    }

    #[test]
    fn a_huge_file_is_capped_at_max_segments() {
        // The 52 GB camera files in the first real run produced 6,691 segments
        // each, which is what stalled it. The count must stay bounded.
        let size = 52 * 1024 * 1024 * 1024;
        let segs = plan(size, SEG, THRESH);
        assert!(
            segs.len() as u64 <= MAX_SEGMENTS,
            "got {} segments for 52 GB",
            segs.len()
        );
        // Still tiles the file exactly.
        assert_eq!(segs.iter().map(Segment::byte_len).sum::<u64>(), size);
        assert_eq!(segs[0].start, 0);
        assert_eq!(segs[segs.len() - 1].end, size - 1);
    }

    #[test]
    fn ordinary_files_keep_the_requested_segment_size() {
        // 100 MB at 8 MB is 13 segments — well under the cap, so nothing changes.
        assert_eq!(effective_segment_size(100 * 1024 * 1024, SEG), SEG);
        let segs = plan(100 * 1024 * 1024, SEG, THRESH);
        assert_eq!(segs.len(), 13);
        assert_eq!(segs[0].byte_len(), SEG);
    }

    #[test]
    fn segments_never_overlap_or_leave_a_gap_when_scaled_up() {
        let size = 40 * 1024 * 1024 * 1024 + 12345;
        let segs = plan(size, SEG, THRESH);
        for pair in segs.windows(2) {
            assert_eq!(
                pair[1].start,
                pair[0].end + 1,
                "gap or overlap between segments"
            );
        }
        assert_eq!(segs.iter().map(Segment::byte_len).sum::<u64>(), size);
    }

    #[test]
    fn re_planning_carries_progress_across_a_new_segmentation() {
        // Updating the app must not restart a half-finished 50 GB file.
        let old = vec![
            Segment {
                idx: 0,
                start: 0,
                end: 999,
                done: 1000,
            }, // whole
            Segment {
                idx: 1,
                start: 1000,
                end: 1999,
                done: 400,
            }, // partial
        ];
        let mut new = vec![Segment {
            idx: 0,
            start: 0,
            end: 1999,
            done: 0,
        }];
        remap_progress(&old, &mut new);
        // 1000 complete + 400 contiguous = 1400 preserved.
        assert_eq!(new[0].done, 1400);
    }

    #[test]
    fn progress_after_a_hole_is_not_claimed() {
        // Segment 0 never started, so its bytes are missing. Claiming segment 1's
        // 500 bytes from offset 0 would splice a hole into the middle of the file.
        let old = vec![
            Segment {
                idx: 0,
                start: 0,
                end: 999,
                done: 0,
            },
            Segment {
                idx: 1,
                start: 1000,
                end: 1999,
                done: 500,
            },
        ];
        let mut new = vec![Segment {
            idx: 0,
            start: 0,
            end: 1999,
            done: 0,
        }];
        remap_progress(&old, &mut new);
        assert_eq!(new[0].done, 0, "claimed progress across a gap");
    }

    #[test]
    fn a_new_segment_starting_inside_covered_data_keeps_its_share() {
        let old = vec![Segment {
            idx: 0,
            start: 0,
            end: 3999,
            done: 3000,
        }];
        let mut new = vec![
            Segment {
                idx: 0,
                start: 0,
                end: 1999,
                done: 0,
            },
            Segment {
                idx: 1,
                start: 2000,
                end: 3999,
                done: 0,
            },
        ];
        remap_progress(&old, &mut new);
        assert_eq!(new[0].done, 2000, "first segment is fully covered");
        assert_eq!(new[1].done, 1000, "second picks up the remaining 1000");
    }

    #[test]
    fn remapping_never_exceeds_a_segments_length() {
        let old = vec![Segment {
            idx: 0,
            start: 0,
            end: 9999,
            done: 10_000,
        }];
        let mut new = vec![Segment {
            idx: 0,
            start: 0,
            end: 99,
            done: 0,
        }];
        remap_progress(&old, &mut new);
        assert_eq!(new[0].done, 100);
        assert!(new[0].is_complete());
    }

    #[test]
    fn progress_is_clamped_to_what_the_file_actually_holds() {
        // The journal flushes on a timer, so a hard kill can leave it optimistic.
        let mut plan = vec![
            Segment {
                idx: 0,
                start: 0,
                end: 999,
                done: 1000,
            },
            Segment {
                idx: 1,
                start: 1000,
                end: 1999,
                done: 800,
            },
        ];
        clamp_to_file_len(&mut plan, 1400);
        assert_eq!(plan[0].done, 1000, "fully-backed segment is untouched");
        assert_eq!(plan[1].done, 400, "trimmed to the real end of the file");

        // A segment entirely past the end of the file has nothing behind it.
        let mut beyond = vec![Segment {
            idx: 0,
            start: 5000,
            end: 5999,
            done: 900,
        }];
        clamp_to_file_len(&mut beyond, 1400);
        assert_eq!(beyond[0].done, 0);
    }

    #[test]
    fn aggregates_progress_across_segments() {
        let segs = vec![
            Segment {
                idx: 0,
                start: 0,
                end: 99,
                done: 100,
            },
            Segment {
                idx: 1,
                start: 100,
                end: 199,
                done: 50,
            },
        ];
        assert_eq!(total_done(&segs), 150);
        assert!(!all_complete(&segs));
    }
}
