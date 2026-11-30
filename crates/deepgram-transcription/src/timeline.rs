//! Maps times on trimmed audio back to the recording it was cut from.
//!
//! Trimming keeps a list of ranges of the original recording and joins them end
//! to end. A time on the trimmed audio lies in exactly one kept range and maps
//! back to the start of that range plus the distance into it.

use serde::{Deserialize, Serialize};

/// Mapped values kept per second. Mapping adds and subtracts offsets, so without
/// rounding a word placed at 0.48 s could come back as 9.620000000000001 s.
const PRECISION: f64 = 1e6;

/// A span of the original recording, in seconds from its start.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Range {
    pub start: f64,
    pub end: f64,
}

impl Range {
    pub fn length(&self) -> f64 {
        self.end - self.start
    }
}

/// How uploaded audio relates to the original recording. The default is the
/// identity: the upload is the recording itself.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Timeline {
    /// The original recording's length in seconds, or zero when not measured.
    #[serde(skip_serializing_if = "is_zero")]
    pub source_duration: f64,
    /// The ranges that were uploaded, in order and without overlap. `None` means
    /// nothing was cut; an empty list means everything was.
    #[serde(skip_serializing_if = "is_empty")]
    pub kept: Option<Vec<Range>>,
}

fn is_zero(value: &f64) -> bool {
    *value == 0.0
}

fn is_empty(kept: &Option<Vec<Range>>) -> bool {
    kept.as_ref().is_none_or(Vec::is_empty)
}

impl Timeline {
    fn ranges(&self) -> &[Range] {
        self.kept.as_deref().unwrap_or_default()
    }

    /// Whether the upload omitted parts of the recording.
    pub fn trimmed(&self) -> bool {
        !self.ranges().is_empty()
    }

    /// Maps the time a span begins. A time exactly on a joint belongs to the
    /// range that begins there.
    pub fn start(&self, at: f64) -> f64 {
        if !self.trimmed() {
            return round(at);
        }
        let (index, offset) = self.locate(at, false);
        self.place(index, at - offset)
    }

    /// Maps the time a span finishes. A time exactly on a joint belongs to the
    /// range that ends there.
    pub fn end(&self, at: f64) -> f64 {
        if !self.trimmed() {
            return round(at);
        }
        let (index, offset) = self.locate(at, true);
        self.place(index, at - offset)
    }

    /// Maps a word's start and end.
    ///
    /// The audio on either side of a joint was not contiguous, so a word that
    /// crosses one is placed in the kept range that holds the largest share of
    /// it and clipped to that range. It never covers audio that was removed.
    pub fn span(&self, start: f64, end: f64) -> (f64, f64) {
        if !self.trimmed() {
            return (round(start), round(end));
        }
        let (first, _) = self.locate(start, false);
        let (last, _) = self.locate(end, true);
        if first == last {
            return (self.start(start), self.end(end));
        }
        if first > last {
            // A zero-length span sitting exactly on a joint.
            let point = self.start(start);
            return (point, point);
        }
        let (mut best, mut best_share, mut best_offset) = (first, -1.0, 0.0);
        let mut offset = 0.0;
        for (index, range) in self.ranges().iter().enumerate() {
            let range_end = offset + range.length();
            if (first..=last).contains(&index) {
                let share = end.min(range_end) - start.max(offset);
                if share > best_share {
                    (best, best_share, best_offset) = (index, share, offset);
                }
            }
            offset = range_end;
        }
        let clipped_start = start.max(best_offset);
        let clipped_end = end.min(best_offset + self.ranges()[best].length());
        (
            self.place(best, clipped_start - best_offset),
            self.place(best, clipped_end - best_offset),
        )
    }

    /// The kept range that holds a trimmed-audio time, and where that range
    /// begins on the trimmed audio. Times outside the trimmed audio resolve to
    /// the first or the last range.
    fn locate(&self, at: f64, at_end: bool) -> (usize, f64) {
        let ranges = self.ranges();
        let mut offset = 0.0;
        for (index, range) in ranges.iter().enumerate() {
            let range_end = offset + range.length();
            if at < range_end || (at_end && at == range_end) {
                return (index, offset);
            }
            offset = range_end;
        }
        let last = ranges.len() - 1;
        (last, offset - ranges[last].length())
    }

    /// The original-recording time `distance` seconds into a kept range, clamped
    /// to that range.
    fn place(&self, index: usize, distance: f64) -> f64 {
        let range = self.ranges()[index];
        round((range.start + distance).max(range.start).min(range.end))
    }
}

fn round(seconds: f64) -> f64 {
    (seconds * PRECISION).round() / PRECISION
}
