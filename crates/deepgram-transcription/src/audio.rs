//! Measures recordings and cuts the parts not worth uploading.

use crate::{
    Error, io,
    stream::{Output, StreamRunner},
    timeline::Range,
    trim::{self, SampleSpan, SpanFilter},
    vad::{self, SpeechDetector},
};
use cli_deps::{CancellationToken, CommandRunner};
use serde::Deserialize;
use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};

pub use crate::{trim::TrimMode, vad::VadOptions};

pub const DEFAULT_SILENCE_THRESHOLD: &str = "-30dB";
pub const DEFAULT_SILENCE_DURATION: &str = "2.0";

/// Size of one signed 16-bit sample, the format audio is decoded to.
const SAMPLE_BYTES: u64 = 2;
/// How far, in seconds, the length detection proves the input has may overstate
/// the decoded length: voice detection counts resampled samples and silencedetect
/// reports rounded timestamps.
const LENGTH_MARGIN: f64 = 0.05;
/// Stands in for the end of audio whose length is not known yet: decades of
/// audio at any sample rate, and small enough that its offset in bytes cannot
/// overflow.
const UNBOUNDED_SAMPLES: u64 = 1 << 50;
/// FLAC is lossless and adds no encoder priming delay, so the prepared audio
/// holds exactly the kept samples and the kept ranges stay exact.
const PREPARED_NAME: &str = "audio.flac";
const PIPE_BYTES: usize = 64 * 1024;

/// How audio is prepared before upload.
#[derive(Clone, Debug, PartialEq)]
pub struct PreprocessOptions {
    /// Merge all channels of audio that is cut into one.
    pub mono: bool,
    pub trim: TrimMode,
    /// Volume below which the silence mode counts audio as silent.
    pub silence_threshold: String,
    /// Shortest silence the silence mode removes, in seconds.
    pub silence_duration: String,
    pub vad: VadOptions,
    /// Seconds kept on each side of the audio worth keeping.
    pub padding: f64,
}

impl Default for PreprocessOptions {
    fn default() -> Self {
        Self {
            mono: true,
            trim: TrimMode::Vad,
            silence_threshold: DEFAULT_SILENCE_THRESHOLD.into(),
            silence_duration: DEFAULT_SILENCE_DURATION.into(),
            vad: VadOptions::default(),
            padding: trim::DEFAULT_PADDING,
        }
    }
}

impl PreprocessOptions {
    fn silence_threshold(&self) -> &str {
        match self.silence_threshold.as_str() {
            "" => DEFAULT_SILENCE_THRESHOLD,
            threshold => threshold,
        }
    }

    fn silence_duration(&self) -> &str {
        match self.silence_duration.as_str() {
            "" => DEFAULT_SILENCE_DURATION,
            duration => duration,
        }
    }

    /// Describes, in a stable form, every option that changes the prepared audio,
    /// so that a cache key can tell uploads apart.
    pub fn fingerprint(&self) -> String {
        let common = || {
            format!(
                "mono={};trim={};padding={}",
                self.mono,
                self.trim,
                shortest(self.padding)
            )
        };
        match self.trim {
            TrimMode::None => "trim=none".into(),
            TrimMode::Vad => format!(
                "{};threshold={};min_speech={};min_silence={}",
                common(),
                shortest(self.vad.threshold),
                shortest(self.vad.min_speech),
                shortest(self.vad.min_silence)
            ),
            TrimMode::Silence => format!(
                "{};threshold={};duration={}",
                common(),
                self.silence_threshold(),
                self.silence_duration()
            ),
        }
    }
}

/// Formats a number as Go's shortest `%g` does, which existing cache keys hash.
fn shortest(value: f64) -> String {
    if !value.is_finite() {
        return match value {
            value if value.is_nan() => "NaN".into(),
            value if value > 0.0 => "+Inf".into(),
            _ => "-Inf".into(),
        };
    }
    let scientific = format!("{value:e}");
    let (mantissa, exponent) = scientific.split_once('e').expect("an exponent");
    let exponent: i32 = exponent.parse().expect("a whole exponent");
    if !(-4..6).contains(&exponent) {
        let sign = if exponent < 0 { '-' } else { '+' };
        format!("{mantissa}e{sign}{:02}", exponent.abs())
    } else {
        value.to_string()
    }
}

/// The first audio stream of a file.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StreamInfo {
    /// Seconds, or zero when ffprobe cannot tell, as for some streamed containers.
    pub duration: f64,
    pub sample_rate: u32,
    pub channels: u32,
}

/// The programs that measure and prepare audio.
#[derive(Clone, Copy)]
pub struct Tools<'a> {
    pub ffmpeg: &'a OsStr,
    pub ffprobe: &'a OsStr,
    /// Runs the programs whose output is captured.
    pub runner: &'a dyn CommandRunner,
    /// Runs the decoders and the encoder, whose audio is piped.
    pub stream: &'a dyn StreamRunner,
}

/// Why [`prepare`] chose the audio to upload.
#[derive(Debug)]
pub enum Prepared {
    /// Nothing was cut: the recording is uploaded as it is. Its decoded length
    /// in seconds is known only when trimming ran.
    Unchanged {
        source_duration: Option<f64>,
    },
    /// Nothing is worth uploading.
    NoSpeech {
        source_duration: f64,
    },
    Trimmed(TrimmedAudio),
}

/// Prepared audio, removed when this is dropped.
#[derive(Debug)]
pub struct TrimmedAudio {
    directory: tempfile::TempDir,
    /// The ranges of the recording, in seconds, the audio holds end to end.
    pub kept: Vec<Range>,
    /// The recording's length counted from its decoded samples, which is exact,
    /// unlike ffprobe's estimate for containers without a duration index.
    pub source_duration: f64,
    /// The prepared audio's length, counted the same way.
    pub duration: f64,
    pub channels: u32,
}

impl TrimmedAudio {
    pub fn path(&self) -> PathBuf {
        self.directory.path().join(PREPARED_NAME)
    }
}

fn failed(operation: &str, error: cli_deps::Error) -> Error {
    match error {
        cli_deps::Error::Cancelled => Error::Cancelled,
        source => Error::Audio {
            operation: operation.into(),
            source,
        },
    }
}

fn utf8(path: &Path) -> Result<String, Error> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| Error::Invalid("measuring audio requires a UTF-8 path".into()))
}

fn args(list: &[&str]) -> Vec<String> {
    list.iter().map(|arg| (*arg).to_owned()).collect()
}

/// Reads the first audio stream's duration, sample rate and channel count.
pub async fn probe(
    path: &Path,
    ffprobe: &OsStr,
    runner: &dyn CommandRunner,
    cancel: &CancellationToken,
) -> Result<StreamInfo, Error> {
    let mut arguments = args(&[
        "-v",
        "error",
        "-select_streams",
        "a:0",
        "-show_entries",
        "stream=duration,sample_rate,channels:format=duration",
        "-of",
        "json",
        "-i",
    ]);
    arguments.push(utf8(path)?);
    let output = runner
        .run(ffprobe, &arguments, cancel)
        .await
        .map_err(|error| failed("probing audio stream", error))?;
    parse_probe(&output).map_err(|error| Error::Invalid(format!("{error} for {path:?}")))
}

/// Reads ffprobe's stream details. The duration is the stream's, or the
/// container's when the stream does not state one, and zero when neither is
/// known. A stated but invalid value is an error rather than evidence of shorter
/// audio.
pub fn parse_probe(data: &[u8]) -> Result<StreamInfo, Error> {
    #[derive(Deserialize)]
    struct Probe {
        #[serde(default)]
        streams: Vec<Stream>,
        #[serde(default)]
        format: Format,
    }
    #[derive(Deserialize)]
    struct Stream {
        #[serde(default)]
        duration: Option<String>,
        #[serde(default)]
        sample_rate: Option<String>,
        #[serde(default)]
        channels: i64,
    }
    #[derive(Default, Deserialize)]
    struct Format {
        #[serde(default)]
        duration: Option<String>,
    }
    let probe: Probe = serde_json::from_slice(data)
        .map_err(|error| Error::Invalid(format!("decoding audio stream details: {error}")))?;
    let [stream] = probe.streams.as_slice() else {
        return Err(Error::Invalid(
            "audio stream details are unavailable".into(),
        ));
    };
    let duration = match [&stream.duration, &probe.format.duration]
        .into_iter()
        .flatten()
        .find(|value| !value.is_empty() && *value != "N/A")
    {
        None => 0.0,
        Some(value) => value
            .parse::<f64>()
            .ok()
            .filter(|duration| duration.is_finite() && *duration > 0.0)
            .ok_or_else(|| Error::Invalid(format!("invalid audio duration {value:?}")))?,
    };
    let sample_rate = stream.sample_rate.as_deref().unwrap_or_default();
    Ok(StreamInfo {
        duration,
        sample_rate: sample_rate
            .parse()
            .ok()
            .filter(|rate| *rate > 0)
            .ok_or_else(|| Error::Invalid(format!("invalid audio sample rate {sample_rate:?}")))?,
        channels: u32::try_from(stream.channels)
            .ok()
            .filter(|channels| *channels > 0)
            .ok_or_else(|| {
                Error::Invalid(format!("invalid audio channel count {}", stream.channels))
            })?,
    })
}

/// Prepares audio for upload: cuts what `options.trim` finds not worth
/// uploading, and merges the channels of what it keeps when `mono` is set. A
/// recording that nothing is cut from is uploaded as it is, never re-encoded
/// only to merge its channels, because Deepgram transcribes one channel either
/// way.
///
/// Prepared audio is 16-bit FLAC at the input's sample rate. Cutting pipes the
/// decoded PCM through this process, which passes only the kept sample ranges to
/// an encoder, so the kept ranges are exact and the only file written is the
/// prepared audio, below `temporary_directory`. `source` describes the input as
/// [`probe`] reports it; its duration is not needed.
pub async fn prepare(
    input: &Path,
    source: StreamInfo,
    options: &PreprocessOptions,
    temporary_directory: &Path,
    tools: Tools<'_>,
    cancel: &CancellationToken,
) -> Result<Prepared, Error> {
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    if !options.trim.cuts() {
        return Ok(Prepared::Unchanged {
            source_duration: None,
        });
    }
    let directory = tempfile::Builder::new()
        .prefix("transcribe-proc-")
        .tempdir_in(temporary_directory)
        .map_err(|error| io("creating temporary audio directory", error))?;
    let preparation = Preparation {
        input,
        source,
        options,
        output: directory.path().join(PREPARED_NAME),
        tools,
        cancel,
    };
    let channels = if options.mono { 1 } else { source.channels };
    let rate = source.sample_rate;
    let seconds = |samples: u64| samples as f64 / f64::from(rate);

    let (ranges, proven_length) = preparation.detect().await?;
    let spans = trim::to_spans(&ranges, options.padding, rate, UNBOUNDED_SAMPLES);
    let proven = ((proven_length - LENGTH_MARGIN) * f64::from(rate)).floor();
    if let [span] = spans.as_slice()
        && span.start == 0
        && span.end as f64 > proven
    {
        // One span from the start keeps the whole recording unless the recording
        // runs past it, which detection did not prove. Measuring first avoids
        // encoding audio only to discard it.
        let total = preparation.cut(&[], channels).await?;
        if span.end >= total {
            return Ok(Prepared::Unchanged {
                source_duration: Some(seconds(total)),
            });
        }
    }

    let total = preparation.cut(&spans, channels).await?;
    let spans = trim::clamp(&spans, total);
    match spans.as_slice() {
        [] => Ok(Prepared::NoSpeech {
            source_duration: seconds(total),
        }),
        [SampleSpan { start: 0, end }] if *end == total => Ok(Prepared::Unchanged {
            source_duration: Some(seconds(total)),
        }),
        spans => Ok(Prepared::Trimmed(TrimmedAudio {
            directory,
            kept: trim::to_ranges(spans, rate),
            source_duration: seconds(total),
            duration: seconds(spans.iter().map(|span| span.end - span.start).sum()),
            channels,
        })),
    }
}

struct Preparation<'a> {
    input: &'a Path,
    source: StreamInfo,
    options: &'a PreprocessOptions,
    output: PathBuf,
    tools: Tools<'a>,
    cancel: &'a CancellationToken,
}

impl Preparation<'_> {
    /// Arguments that decode the input's first audio stream to raw signed 16-bit
    /// PCM on standard output.
    fn decode_args(&self, channels: u32, rate: u32) -> Vec<OsString> {
        let mut list: Vec<OsString> = ["-nostdin", "-v", "error", "-i"].map(Into::into).into();
        list.push(self.input.into());
        for arg in ["-map", "0:a:0", "-ac", &channels.to_string(), "-ar"] {
            list.push(arg.into());
        }
        list.push(rate.to_string().into());
        for arg in ["-f", "s16le", "-c:a", "pcm_s16le", "pipe:1"] {
            list.push(arg.into());
        }
        list
    }

    async fn decode(&self, channels: u32, rate: u32, sink: Output) -> cli_deps::Result<()> {
        self.tools
            .stream
            .run(
                self.tools.ffmpeg,
                &self.decode_args(channels, rate),
                None,
                Some(sink),
                self.cancel,
            )
            .await
    }

    /// The ranges worth keeping, in seconds and before padding, and how many
    /// seconds of audio the detection saw, which the decoded length exceeds by
    /// at most [`LENGTH_MARGIN`].
    async fn detect(&self) -> Result<(Vec<Range>, f64), Error> {
        if self.options.trim == TrimMode::Vad {
            self.detect_speech().await
        } else {
            self.detect_sound().await
        }
    }

    /// Keeps everything between the silences ffmpeg reports. A silence still
    /// open at the end was reported only after it had lasted the minimum, so the
    /// audio runs at least that far past its start.
    async fn detect_sound(&self) -> Result<(Vec<Range>, f64), Error> {
        let duration = self.options.silence_duration();
        let filter = format!(
            "silencedetect=noise={}:d={duration},ametadata=mode=print:file=-",
            self.options.silence_threshold()
        );
        let mut arguments = args(&["-nostdin", "-v", "error", "-i"]);
        arguments.push(utf8(self.input)?);
        arguments.extend(args(&["-map", "0:a:0", "-af", &filter, "-f", "null", "-"]));
        let output = self
            .tools
            .runner
            .run(self.tools.ffmpeg, &arguments, self.cancel)
            .await
            .map_err(|error| failed("ffmpeg silence detection failed", error))?;
        let silences = trim::parse_silences(&output)?;
        // ffmpeg accepts forms only it reads; prove nothing from those.
        let minimum = duration.parse::<f64>().unwrap_or(0.0);
        let seen = silences.iter().fold(0.0_f64, |seen, silence| {
            seen.max(if silence.end.is_finite() {
                silence.end
            } else {
                silence.start + minimum
            })
        });
        Ok((trim::complement(&silences), seen))
    }

    /// Pipes the input, decoded to the format the speech model reads, into the
    /// model, which runs on a blocking thread.
    async fn detect_speech(&self) -> Result<(Vec<Range>, f64), Error> {
        let (sink, mut pcm) = tokio::io::duplex(PIPE_BYTES);
        let (chunks, mut received) = tokio::sync::mpsc::channel::<Vec<u8>>(4);
        let mut detector = SpeechDetector::new(&self.options.vad);
        let detection = tokio::task::spawn_blocking(move || {
            while let Some(chunk) = received.blocking_recv() {
                detector.push(&chunk);
            }
            detector.finish()
        });
        let decode = self.decode(1, vad::SAMPLE_RATE, Box::new(sink));
        let feed = async move {
            let mut bytes = 0_u64;
            let mut buffer = vec![0; PIPE_BYTES];
            while let Ok(count @ 1..) = pcm.read(&mut buffer).await {
                bytes += count as u64;
                if chunks.send(buffer[..count].to_vec()).await.is_err() {
                    break;
                }
            }
            bytes
        };
        let (decoded, bytes) = tokio::join!(decode, feed);
        let ranges = detection
            .await
            .map_err(|error| Error::Invalid(format!("voice detection failed: {error}")))?;
        decoded
            .map_err(|error| failed("ffmpeg decoding audio for voice detection failed", error))?;
        let samples = bytes / SAMPLE_BYTES;
        Ok((ranges, samples as f64 / f64::from(vad::SAMPLE_RATE)))
    }

    /// Decodes the input, encodes the samples inside `spans` end to end to the
    /// prepared output, and returns how many samples per channel the input
    /// decoded to. Without spans nothing is encoded.
    async fn cut(&self, spans: &[SampleSpan], channels: u32) -> Result<u64, Error> {
        let rate = self.source.sample_rate;
        let (sink, pcm) = tokio::io::duplex(PIPE_BYTES);
        let decode = self.decode(channels, rate, Box::new(sink));
        let filter = SpanFilter::new(spans, u64::from(channels) * SAMPLE_BYTES);
        if spans.is_empty() {
            let (decoded, (frames, _)) = tokio::join!(decode, select_spans(pcm, filter, None));
            decoded.map_err(|error| failed("ffmpeg decoding audio failed", error))?;
            return Ok(frames);
        }

        let mut encode_args: Vec<OsString> = ["-nostdin", "-v", "error", "-y", "-f", "s16le"]
            .map(Into::into)
            .into();
        encode_args.extend(["-ar".into(), rate.to_string().into()]);
        encode_args.extend(["-ac".into(), channels.to_string().into()]);
        encode_args.extend(["-i", "pipe:0", "-c:a", "flac", "-sample_fmt", "s16"].map(Into::into));
        encode_args.push(self.output.clone().into());
        let (kept, encoder_input) = tokio::io::duplex(PIPE_BYTES);
        let encode = self.tools.stream.run(
            self.tools.ffmpeg,
            &encode_args,
            Some(Box::new(encoder_input)),
            None,
            self.cancel,
        );
        let (decoded, (frames, written), encoded) =
            tokio::join!(decode, select_spans(pcm, filter, Some(kept)), encode);

        // An encoder that stops reading also breaks the decoder's output, so
        // the side that failed first is the cause.
        const ENCODING: &str = "ffmpeg encoding trimmed audio failed";
        match (decoded, written, encoded) {
            (Err(cli_deps::Error::Cancelled), _, _) | (_, _, Err(cli_deps::Error::Cancelled)) => {
                Err(Error::Cancelled)
            }
            (_, Err(_), Err(error)) | (Ok(()), _, Err(error)) => Err(failed(ENCODING, error)),
            (_, Err(error), Ok(())) => Err(io(ENCODING, error)),
            (Err(error), Ok(()), _) => Err(failed("ffmpeg decoding audio failed", error)),
            (Ok(()), Ok(()), Ok(())) => Ok(frames),
        }
    }
}

/// Passes the decoded audio inside the spans on to `kept`, and returns how many
/// whole frames were decoded and whether `kept` accepted all of its audio.
async fn select_spans(
    mut pcm: DuplexStream,
    mut filter: SpanFilter,
    mut kept: Option<DuplexStream>,
) -> (u64, std::io::Result<()>) {
    let mut buffer = vec![0; PIPE_BYTES];
    while let Ok(count @ 1..) = pcm.read(&mut buffer).await {
        for part in filter.select(count) {
            if let Some(kept) = &mut kept
                && let Err(error) = kept.write_all(&buffer[part]).await
            {
                return (filter.frames(), Err(error));
            }
        }
    }
    (filter.frames(), Ok(()))
}

pub fn mime_type(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "mp3" => "audio/mpeg",
        "m4a" => "audio/m4a",
        "mp4" => "audio/mp4",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "flac" => "audio/flac",
        "aac" => "audio/aac",
        _ => "application/octet-stream",
    }
}
