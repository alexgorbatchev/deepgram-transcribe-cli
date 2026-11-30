//! Finds the sample ranges of a recording that are worth uploading.

use crate::{Error, timeline::Range};

/// Seconds of audio kept on each side of a detected range, so the first and last
/// syllables are not clipped.
pub const DEFAULT_PADDING: f64 = 0.3;

/// How the parts of a recording worth uploading are found.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TrimMode {
    /// Keeps what a speech model hears as speech.
    Vad,
    /// Keeps everything louder than a fixed volume threshold.
    Silence,
    /// Uploads the whole recording.
    #[default]
    None,
}

impl TrimMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Vad => "vad",
            Self::Silence => "silence",
            Self::None => "none",
        }
    }

    /// Whether the mode may remove audio.
    pub fn cuts(self) -> bool {
        self != Self::None
    }
}

impl std::fmt::Display for TrimMode {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl std::str::FromStr for TrimMode {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self, Error> {
        let name = value.trim().to_lowercase();
        [Self::Vad, Self::Silence, Self::None]
            .into_iter()
            .find(|mode| mode.as_str() == name)
            .ok_or_else(|| {
                Error::Invalid(format!(
                    "unknown trim mode {value:?}; use vad, silence or none"
                ))
            })
    }
}

/// Reads the silence ranges that ffmpeg's silencedetect filter reported through
/// ametadata. A silence still open when the audio ends has an infinite end.
pub(crate) fn parse_silences(output: &[u8]) -> Result<Vec<Range>, Error> {
    let number = |line: &str, value: &str, edge: &str| {
        value
            .parse::<f64>()
            .map_err(|error| Error::Invalid(format!("reading silence {edge} {line:?}: {error}")))
    };
    let mut silences = Vec::new();
    let mut open = None;
    for line in String::from_utf8_lossy(output).lines().map(str::trim) {
        if let Some(value) = line.strip_prefix("lavfi.silence_start=") {
            open = Some(number(line, value, "start")?.max(0.0));
        } else if let Some(value) = line.strip_prefix("lavfi.silence_end=") {
            let end = number(line, value, "end")?;
            if let Some(start) = open.take() {
                silences.push(Range { start, end });
            }
        }
    }
    if let Some(start) = open {
        silences.push(Range {
            start,
            end: f64::INFINITY,
        });
    }
    Ok(silences)
}

/// The parts of the audio that no silence covers. The last range is open-ended:
/// it runs to the end of the decoded audio, whose length is known only once it
/// has been decoded. ffprobe's duration can fall short of the real audio for
/// containers without a duration index and would cut its tail.
pub(crate) fn complement(silences: &[Range]) -> Vec<Range> {
    let mut kept = Vec::new();
    let mut cursor = 0.0_f64;
    for silence in silences {
        if silence.start > cursor {
            kept.push(Range {
                start: cursor,
                end: silence.start,
            });
        }
        cursor = cursor.max(silence.end);
    }
    if cursor.is_finite() {
        kept.push(Range {
            start: cursor,
            end: f64::INFINITY,
        });
    }
    kept
}

/// A range of samples, end exclusive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SampleSpan {
    pub start: u64,
    pub end: u64,
}

/// Widens each range by `padding` seconds on both sides, converts it to whole
/// samples, clamps it to `total` and merges ranges that touch. Rounding outward
/// means a span always contains the range it came from. Ends may be infinite.
pub(crate) fn to_spans(ranges: &[Range], padding: f64, rate: u32, total: u64) -> Vec<SampleSpan> {
    let rate = f64::from(rate);
    let mut spans: Vec<SampleSpan> = Vec::new();
    for range in ranges {
        let start = ((range.start - padding) * rate).floor().max(0.0) as u64;
        let end = ((range.end + padding) * rate).ceil().min(total as f64) as u64;
        if end <= start {
            continue;
        }
        match spans.last_mut() {
            Some(last) if start <= last.end => last.end = last.end.max(end),
            _ => spans.push(SampleSpan { start, end }),
        }
    }
    spans
}

/// Cuts spans off at the end of the audio and drops those that start after it.
pub(crate) fn clamp(spans: &[SampleSpan], total: u64) -> Vec<SampleSpan> {
    spans
        .iter()
        .map(|span| SampleSpan {
            start: span.start,
            end: span.end.min(total),
        })
        .take_while(|span| span.end > span.start)
        .collect()
}

/// Converts sample spans back to seconds of the original audio.
pub(crate) fn to_ranges(spans: &[SampleSpan], rate: u32) -> Vec<Range> {
    spans
        .iter()
        .map(|span| Range {
            start: span.start as f64 / f64::from(rate),
            end: span.end as f64 / f64::from(rate),
        })
        .collect()
}

/// Receives decoded interleaved PCM in chunks and selects the bytes inside its
/// spans. It counts every byte, so once the decoder has finished it knows the
/// decoded length exactly.
pub(crate) struct SpanFilter {
    spans: Vec<SampleSpan>,
    frame_bytes: u64,
    received: u64,
    next: usize,
}

impl SpanFilter {
    pub fn new(spans: &[SampleSpan], frame_bytes: u64) -> Self {
        Self {
            spans: spans.to_vec(),
            frame_bytes,
            received: 0,
            next: 0,
        }
    }

    /// The parts of the next chunk, `length` bytes long, that lie inside the
    /// spans.
    pub fn select(&mut self, length: usize) -> Vec<std::ops::Range<usize>> {
        let start = self.received;
        let end = start + length as u64;
        self.received = end;
        let mut selected = Vec::new();
        while let Some(span) = self.spans.get(self.next) {
            let from = (span.start * self.frame_bytes).max(start);
            let to = (span.end * self.frame_bytes).min(end);
            if from >= end {
                break;
            }
            if from < to {
                selected.push((from - start) as usize..(to - start) as usize);
            }
            if span.end * self.frame_bytes > end {
                break;
            }
            self.next += 1;
        }
        selected
    }

    /// Whole frames received so far.
    pub fn frames(&self) -> u64 {
        self.received / self.frame_bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn range(start: f64, end: f64) -> Range {
        Range { start, end }
    }
    fn span(start: u64, end: u64) -> SampleSpan {
        SampleSpan { start, end }
    }

    #[test]
    fn modes_parse_leniently_and_reject_unknown_names() {
        assert_eq!(" VAD ".parse::<TrimMode>().unwrap(), TrimMode::Vad);
        assert_eq!("silence".parse::<TrimMode>().unwrap(), TrimMode::Silence);
        assert_eq!("none".parse::<TrimMode>().unwrap(), TrimMode::default());
        let error = "loud".parse::<TrimMode>().unwrap_err().to_string();
        assert_eq!(
            error,
            "unknown trim mode \"loud\"; use vad, silence or none"
        );
        assert!(TrimMode::Vad.cuts() && !TrimMode::None.cuts());
    }

    #[test]
    fn silences_are_read_and_complemented() {
        let output = b"frame:1\nlavfi.silence_start=-0.2\nlavfi.silence_end=1\nlavfi.silence_end=9\nlavfi.silence_start=4\nlavfi.silence_end=5\nlavfi.silence_start=8\n";
        let silences = parse_silences(output).unwrap();
        assert_eq!(
            silences,
            [range(0.0, 1.0), range(4.0, 5.0), range(8.0, f64::INFINITY)]
        );
        assert_eq!(complement(&silences), [range(1.0, 4.0), range(5.0, 8.0)]);
        assert_eq!(complement(&[]), [range(0.0, f64::INFINITY)]);
        assert!(complement(&[range(0.0, f64::INFINITY)]).is_empty());
        for broken in ["lavfi.silence_start=x", "lavfi.silence_end=x"] {
            assert!(parse_silences(broken.as_bytes()).is_err());
        }
    }

    #[test]
    fn spans_round_outward_merge_and_clamp() {
        assert_eq!(
            to_spans(
                &[
                    range(1.0001, 2.0),
                    range(2.5, 3.0),
                    range(8.0, f64::INFINITY)
                ],
                0.3,
                1000,
                10_000
            ),
            [span(700, 3300), span(7700, 10_000)]
        );
        assert!(to_spans(&[range(11.0, 12.0)], 0.0, 1000, 10_000).is_empty());
        assert_eq!(
            clamp(&[span(0, 5), span(7, 20), span(30, 40)], 10),
            [span(0, 5), span(7, 10)]
        );
        assert_eq!(to_ranges(&[span(500, 1000)], 1000), [range(0.5, 1.0)]);
    }

    #[test]
    fn filter_selects_spans_across_chunks_that_split_frames() {
        let mut filter = SpanFilter::new(&[span(1, 2), span(5, 100)], 4);
        let data: Vec<u8> = (0..30).collect();
        let mut kept = Vec::new();
        for chunk in data.chunks(7) {
            for part in filter.select(chunk.len()) {
                kept.extend_from_slice(&chunk[part]);
            }
        }
        assert_eq!(
            kept,
            [(4..8).collect::<Vec<u8>>(), (20..30).collect()].concat()
        );
        assert_eq!(filter.frames(), 7);
    }
}
