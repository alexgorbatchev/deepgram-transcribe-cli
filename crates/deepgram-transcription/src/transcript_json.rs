//! Renders a transcript as a versioned JSON document for programs to read.
//!
//! Every time in the document is in seconds on the original recording's
//! timeline, whatever was cut before upload. Change [`SCHEMA_VERSION`] whenever
//! a field is removed, renamed or changes meaning.

use crate::{
    Error, Response,
    timeline::{Range, Timeline},
};
use serde::Serialize;
use serde_json::ser::{CharEscape, Formatter, PrettyFormatter};
use std::io::{self, Write};

/// Identifies the document layout.
pub const SCHEMA_VERSION: u32 = 1;

#[derive(Serialize)]
struct Document<'a> {
    schema: u32,
    source: Source<'a>,
    request_id: &'a str,
    model: &'a str,
    language: &'a str,
    diarized: bool,
    duration: f64,
    transcribed_duration: f64,
    cache_hit: bool,
    cost_estimate_usd: Option<f64>,
    kept_ranges: Option<&'a [Range]>,
    transcript: &'a str,
    words: Vec<Word<'a>>,
    utterances: Vec<Utterance<'a>>,
}

#[derive(Serialize)]
struct Source<'a> {
    filename: &'a str,
    size_bytes: u64,
}

#[derive(Serialize)]
struct Word<'a> {
    word: &'a str,
    punctuated_word: &'a str,
    start: f64,
    end: f64,
    confidence: f64,
    speaker: Option<u32>,
}

#[derive(Serialize)]
struct Utterance<'a> {
    start: f64,
    end: f64,
    confidence: f64,
    speaker: Option<u32>,
    transcript: &'a str,
}

/// What the document reports beyond the response.
#[derive(Clone, Debug, Default)]
pub struct Meta {
    pub filename: String,
    pub file_size: u64,
    pub model: String,
    pub language: String,
    pub diarized: bool,
    pub cache_hit: bool,
    /// The estimated cost, or `None` when it cannot be estimated.
    pub cost_usd: Option<f64>,
    /// How the uploaded audio relates to the original recording.
    pub timeline: Timeline,
}

/// Renders `response`, whose times must already be on the original timeline
/// ([`Response::on_timeline`]), as an indented document followed by a newline.
pub fn format(response: &Response, meta: &Meta) -> Result<Vec<u8>, Error> {
    let speaker = |speaker: Option<u32>| speaker.filter(|_| meta.diarized);
    let best = response
        .results
        .channels
        .first()
        .and_then(|channel| channel.alternatives.first());
    let document = Document {
        schema: SCHEMA_VERSION,
        source: Source {
            filename: &meta.filename,
            size_bytes: meta.file_size,
        },
        request_id: &response.metadata.request_id,
        model: &meta.model,
        language: &meta.language,
        diarized: meta.diarized,
        duration: if meta.timeline.source_duration > 0.0 {
            meta.timeline.source_duration
        } else {
            response.metadata.duration
        },
        transcribed_duration: response.metadata.duration,
        cache_hit: meta.cache_hit,
        cost_estimate_usd: meta.cost_usd,
        kept_ranges: meta.timeline.kept.as_deref(),
        transcript: best.map_or("", |best| &best.transcript),
        words: best
            .into_iter()
            .flat_map(|best| &best.words)
            .map(|word| Word {
                word: &word.word,
                punctuated_word: word.punctuated_word.as_deref().unwrap_or_default(),
                start: word.start,
                end: word.end,
                confidence: word.confidence.unwrap_or_default(),
                speaker: speaker(word.speaker),
            })
            .collect(),
        utterances: response
            .results
            .utterances
            .iter()
            .flatten()
            .map(|utterance| Utterance {
                start: utterance.start,
                end: utterance.end,
                confidence: utterance.confidence.unwrap_or_default(),
                speaker: speaker(utterance.speaker),
                transcript: &utterance.transcript,
            })
            .collect(),
    };
    let mut rendered = Vec::new();
    let formatter = Html(PrettyFormatter::new());
    document.serialize(&mut serde_json::Serializer::with_formatter(
        &mut rendered,
        formatter,
    ))?;
    rendered.push(b'\n');
    Ok(rendered)
}

/// Writes JSON that is safe to embed in HTML and numbers without a needless
/// fraction, byte for byte as earlier releases did.
struct Html<'a>(PrettyFormatter<'a>);

impl Formatter for Html<'_> {
    fn write_f64<W: ?Sized + Write>(&mut self, writer: &mut W, value: f64) -> io::Result<()> {
        let magnitude = value.abs();
        if magnitude != 0.0 && !(1e-6..1e21).contains(&magnitude) {
            let scientific = format!("{value:e}");
            let signed = match scientific.split_once('e') {
                Some((digits, exponent)) if !exponent.starts_with('-') => {
                    format!("{digits}e+{exponent}")
                }
                _ => scientific,
            };
            return writer.write_all(signed.as_bytes());
        }
        write!(writer, "{value}")
    }

    fn write_string_fragment<W: ?Sized + Write>(
        &mut self,
        writer: &mut W,
        fragment: &str,
    ) -> io::Result<()> {
        let mut start = 0;
        for (index, character) in fragment.char_indices() {
            if matches!(character, '<' | '>' | '&' | '\u{2028}' | '\u{2029}') {
                writer.write_all(&fragment.as_bytes()[start..index])?;
                write!(writer, "\\u{:04x}", u32::from(character))?;
                start = index + character.len_utf8();
            }
        }
        writer.write_all(&fragment.as_bytes()[start..])
    }

    fn write_char_escape<W: ?Sized + Write>(
        &mut self,
        writer: &mut W,
        escape: CharEscape,
    ) -> io::Result<()> {
        self.0.write_char_escape(writer, escape)
    }
    fn begin_array<W: ?Sized + Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.begin_array(writer)
    }
    fn end_array<W: ?Sized + Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.end_array(writer)
    }
    fn begin_array_value<W: ?Sized + Write>(
        &mut self,
        writer: &mut W,
        first: bool,
    ) -> io::Result<()> {
        self.0.begin_array_value(writer, first)
    }
    fn end_array_value<W: ?Sized + Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.end_array_value(writer)
    }
    fn begin_object<W: ?Sized + Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.begin_object(writer)
    }
    fn end_object<W: ?Sized + Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.end_object(writer)
    }
    fn begin_object_key<W: ?Sized + Write>(
        &mut self,
        writer: &mut W,
        first: bool,
    ) -> io::Result<()> {
        self.0.begin_object_key(writer, first)
    }
    fn begin_object_value<W: ?Sized + Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.begin_object_value(writer)
    }
    fn end_object_value<W: ?Sized + Write>(&mut self, writer: &mut W) -> io::Result<()> {
        self.0.end_object_value(writer)
    }
}
