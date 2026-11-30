use crate::{
    Context, Error, clock,
    dependencies::{self, FFMPEG, FFPROBE},
    given_path,
    output::{Printer, file_size},
};
use cli_command_kit::clap::{ArgMatches, parser::ValueSource};
use deepgram_transcription::{
    RequestOptions, Response,
    audio::{self, Prepared, PreprocessOptions, Tools, TrimMode, TrimmedAudio, VadOptions},
    cache::{Cache, Envelope, JobRecord, request_key, source_key},
    cost, markdown, terms,
    timeline::Timeline,
    transcript_json,
};
use std::{ffi::OsString, path::Path, path::PathBuf};
use tokio_util::sync::CancellationToken;

/// Words listed when explaining that a cached response was requested with other
/// keyterms.
const TERMS_SUMMARY_LIMIT: usize = 10;

/// Flags that tune one trim mode only. Naming them with another mode is an error
/// rather than a silent no-op.
const MODE_FLAGS: [(TrimMode, &[&str]); 2] = [
    (
        TrimMode::Vad,
        &["vad-threshold", "vad-min-speech", "vad-min-silence"],
    ),
    (
        TrimMode::Silence,
        &["silence-threshold", "silence-duration"],
    ),
];

#[derive(Clone, Copy, PartialEq)]
enum Format {
    Markdown,
    Json,
}

/// The validated flags of `transcript create`.
struct Options {
    format: Format,
    force: bool,
    no_cache: bool,
    output: Option<PathBuf>,
    preprocess: PreprocessOptions,
}

impl Options {
    /// Checks the flags before any audio is read or any money is spent.
    fn parse(args: &ArgMatches) -> Result<Self, Error> {
        let string = |name| args.get_one::<String>(name).expect("default").as_str();
        let number = |name| *args.get_one::<f64>(name).expect("default");
        let given = |name| args.value_source(name) == Some(ValueSource::CommandLine);

        let format = match string("format") {
            "markdown" => Format::Markdown,
            "json" => Format::Json,
            unknown => {
                return Err(Error::Message(format!(
                    "unknown format {unknown:?}; use markdown or json"
                )));
            }
        };
        let trim: TrimMode = string("trim-mode").parse()?;
        for (mode, flags) in MODE_FLAGS {
            if let Some(flag) = flags.iter().find(|flag| given(flag))
                && trim != mode
            {
                return Err(Error::Message(format!(
                    "--{flag} applies only with --trim-mode {mode}"
                )));
            }
        }
        if given("trim-padding") && trim == TrimMode::None {
            return Err(Error::Message(
                "--trim-padding does not apply with --trim-mode none".into(),
            ));
        }
        let padding = number("trim-padding");
        if padding.is_nan() || padding < 0.0 {
            return Err(Error::Message(format!(
                "trim padding {padding} is negative"
            )));
        }
        let vad = VadOptions {
            threshold: number("vad-threshold"),
            min_speech: number("vad-min-speech"),
            min_silence: number("vad-min-silence"),
        };
        if trim == TrimMode::Vad {
            vad.validate()?;
        }

        let preprocess = !args.get_flag("no-preprocess");
        Ok(Self {
            format,
            force: args.get_flag("force"),
            no_cache: args.get_flag("no-cache"),
            output: given_path(args, "output").map(Path::to_path_buf),
            preprocess: PreprocessOptions {
                mono: preprocess && !args.get_flag("no-mono"),
                trim: if preprocess { trim } else { TrimMode::None },
                silence_threshold: string("silence-threshold").into(),
                silence_duration: string("silence-duration").into(),
                vad,
                padding,
            },
        })
    }
}

fn request(args: &ArgMatches) -> Result<RequestOptions, Error> {
    let string = |name| args.get_one::<String>(name).expect("default").clone();
    let mut vocabulary = vec![];
    if !args.get_flag("no-tech-terms") {
        vocabulary.push(terms::tech_terms());
    }
    if let Some(raw) = args.get_many::<String>("term") {
        vocabulary.push(terms::parse(raw.map(String::as_str)));
    }
    if let Some(path) = given_path(args, "terms-file") {
        vocabulary.push(
            terms::load(path)
                .map_err(|error| Error::context("loading terms file", error.into()))?,
        );
    }
    Ok(RequestOptions {
        model: string("model"),
        language: string("language"),
        diarize_model: if args.get_flag("no-diarize") {
            String::new()
        } else {
            "latest".into()
        },
        terms: terms::combine(vocabulary),
        ..Default::default()
    })
}

/// The response to a run and everything that describes it.
struct Answer {
    response: Response,
    /// The request that produced the response: the one asked for, or for a cache
    /// hit on audio content alone, the one recorded with the cached response.
    request: RequestOptions,
    timeline: Timeline,
    /// The channel count of the uploaded audio, or zero when it is not known.
    channels: u32,
    cached: bool,
}

impl Answer {
    /// The channels Deepgram bills: those it reports processing, then the
    /// upload's, then one.
    fn billed_channels(&self) -> u32 {
        match self.response.metadata.channels {
            0 => self.channels.max(1),
            channels => channels,
        }
    }

    fn cost(&self) -> Option<f64> {
        cost::estimate_usd(
            self.response.metadata.duration,
            self.billed_channels(),
            &self.request,
        )
    }
}

/// The audio to upload and how it relates to the recording.
#[derive(Default)]
struct Upload {
    prepared: Option<TrimmedAudio>,
    timeline: Timeline,
    channels: u32,
    no_speech: bool,
}

pub async fn create(
    global: &ArgMatches,
    args: &ArgMatches,
    context: &Context,
    printer: &mut Printer<'_>,
    cancel: &CancellationToken,
) -> Result<(), Error> {
    let options = Options::parse(args)?;
    let input = args.get_one::<PathBuf>("audio-file").expect("required");
    let checked = |action: &str, error: std::io::Error| {
        Error::context(format!("{action} audio file {input:?}"), error.into())
    };
    let size = std::fs::metadata(input)
        .map_err(|error| checked("checking", error))?
        .len();
    let source = std::fs::read(input).map_err(|error| checked("reading", error))?;
    let request = request(args)?;
    let cache = context.cache(global);
    let mut run = Run {
        key: request_key(&source, &request, &options.preprocess.fingerprint()),
        source_key: source_key(&source),
        name: input
            .file_name()
            .unwrap_or(input.as_os_str())
            .to_string_lossy()
            .into_owned(),
        input,
        source,
        size,
        request,
        options,
        cache,
        context,
        printer,
        cancel,
    };
    let answer = match run.cached()? {
        Some(answer) => answer,
        None => run.transcribe(global).await?,
    };
    run.write(&answer)
}

/// One run of `transcript create`.
struct Run<'a, 'p> {
    input: &'a Path,
    name: String,
    source: Vec<u8>,
    size: u64,
    source_key: String,
    key: String,
    request: RequestOptions,
    options: Options,
    cache: Cache,
    context: &'a Context,
    printer: &'a mut Printer<'p>,
    cancel: &'a CancellationToken,
}

impl Run<'_, '_> {
    /// Looks for a cached response to this audio before any of it is processed,
    /// so a cache hit costs neither money nor time.
    fn cached(&mut self) -> Result<Option<Answer>, Error> {
        if self.options.no_cache || self.options.force {
            return Ok(None);
        }
        // An exact hit: same audio, same preparation, same request.
        if let Ok(envelope) = self.cache.envelope(&self.key)
            && envelope.response.is_some()
        {
            if self.reject_untimed(&envelope, &self.key.clone())? {
                return Ok(None);
            }
            self.printer.status(&format!(
                "Cache hit for {}, serving the cached response.",
                self.name
            ))?;
            self.printer.detail(&format!("cache_key: {}", self.key))?;
            return self.serve(envelope, self.request.clone()).map(Some);
        }

        // The same audio transcribed under different options. Serving that
        // response avoids a charge the user probably did not intend.
        let Ok(envelope) = self.cache.find_source(&self.source_key) else {
            return Ok(None);
        };
        let record = envelope.record.clone().unwrap_or_default();
        if self.reject_untimed(&envelope, &record.sha256)? {
            return Ok(None);
        }
        self.printer.status(&format!(
            "Cache hit for {} on audio content, from a request with different options.",
            self.name
        ))?;
        if !record.terms.is_empty() || !self.request.terms.is_empty() {
            self.printer
                .warn("The keyterms differ from the cached request.")?;
            self.printer.bullets(&[
                format!("cached: {}", summary(&record.terms)),
                format!("requested: {}", summary(&self.request.terms)),
            ])?;
        }
        self.printer.status(
            "Serving the cached response. Use --force to re-transcribe and be billed again.",
        )?;
        self.printer
            .detail(&format!("cache_key: {}", record.sha256))?;
        let recorded = RequestOptions {
            model: record.model,
            language: record.language,
            diarize_model: record.diarize_model,
            terms: record.terms,
            ..self.request.clone()
        };
        self.serve(envelope, recorded).map(Some)
    }

    /// Whether a cached response must not be served because its times cannot be
    /// placed on the original recording. JSON promises original-timeline times,
    /// so such a response is transcribed again and saved with its ranges.
    /// Markdown is for reading and serves it with a warning instead.
    fn reject_untimed(&mut self, envelope: &Envelope, key: &str) -> Result<bool, Error> {
        if !envelope.untimed() || self.options.format != Format::Json {
            return Ok(false);
        }
        self.printer.warn(&format!(
            "The cached transcript for {} has no record of what trimming cut, so its times cannot be mapped to the original recording; transcribing it again.",
            self.name
        ))?;
        self.printer.detail(&format!("cache_key: {key}"))?;
        Ok(true)
    }

    fn serve(&mut self, envelope: Envelope, request: RequestOptions) -> Result<Answer, Error> {
        if envelope.untimed() {
            self.printer.warn("The cached transcript was saved without a record of what trimming cut, so its times may be on the trimmed audio rather than the original recording.")?;
            self.printer
                .hint("Use --force to transcribe again and be billed again.")?;
        }
        Ok(Answer {
            response: envelope.response.unwrap_or_default(),
            request,
            timeline: envelope.timeline.unwrap_or_default(),
            channels: envelope.record.map_or(0, |record| record.channels),
            cached: true,
        })
    }

    async fn transcribe(&mut self, global: &ArgMatches) -> Result<Answer, Error> {
        let upload = self.prepare().await?;
        if upload.no_speech {
            // Nothing is asked of Deepgram, so nothing is billed, cached or
            // recorded, and no key is needed.
            return Ok(Answer {
                response: Response::default(),
                request: self.request.clone(),
                timeline: upload.timeline,
                channels: upload.channels,
                cached: false,
            });
        }
        let service = self.context.service(global)?.ok_or_else(|| {
            Error::hinted(
                Error::Message("no Deepgram API key was given".into()),
                "Set DEEPGRAM_API_KEY in your environment, or pass --api-key.",
            )
        })?;

        let prepared_path = upload.prepared.as_ref().map(TrimmedAudio::path);
        let path = prepared_path.as_deref().unwrap_or(self.input);
        let payload = match &prepared_path {
            None => std::mem::take(&mut self.source),
            Some(path) => std::fs::read(path).map_err(|error| {
                Error::context(
                    format!("reading prepared audio file {path:?}"),
                    error.into(),
                )
            })?,
        };
        self.printer.status(&format!(
            "Transcribing {} with the {} model.",
            self.name, self.request.model
        ))?;
        self.printer.detail(&format!(
            "upload_bytes: {} terms: {}",
            payload.len(),
            self.request.terms.len()
        ))?;
        let response = service
            .transcribe(payload, audio::mime_type(path), &self.request, self.cancel)
            .await
            .map_err(|error| {
                Error::context(format!("transcribing {:?}", self.name), error.into())
            })?;
        let answer = Answer {
            response,
            request: self.request.clone(),
            timeline: upload.timeline,
            channels: upload.channels,
            cached: false,
        };
        if !self.options.no_cache {
            self.record(&answer, prepared_path.is_some())?;
        }
        Ok(answer)
    }

    /// Stores the response and what it is expected to cost.
    fn record(&mut self, answer: &Answer, preprocessed: bool) -> Result<(), Error> {
        let metadata = &answer.response.metadata;
        let envelope = Envelope {
            record: Some(JobRecord {
                request_id: metadata.request_id.clone(),
                filename: self.name.clone(),
                filepath: std::path::absolute(self.input)
                    .unwrap_or_else(|_| self.input.to_path_buf())
                    .display()
                    .to_string(),
                source_sha256: self.source_key.clone(),
                sha256: self.key.clone(),
                timestamp: clock::stored(&self.context.now),
                duration_seconds: metadata.duration,
                channels: answer.billed_channels(),
                model: self.request.model.clone(),
                language: self.request.language.clone(),
                diarize_model: self.request.diarize_model.clone(),
                preprocessed,
                terms: self.request.terms.clone(),
                cost_usd: answer
                    .cost()
                    .map_or_else(|| cost::UNKNOWN.into(), cost::format_usd),
                cost_is_actual: false,
            }),
            response: Some(answer.response.clone()),
            timeline: Some(answer.timeline.clone()),
        };
        if let Err(error) = self.cache.save(&self.key, &envelope) {
            self.printer
                .warn(&format!("Could not write the response to cache: {error}"))?;
        }
        Ok(())
    }

    /// Trims the recording, and selects the prepared audio when trimming cut
    /// something, which makes it shorter.
    async fn prepare(&mut self) -> Result<Upload, Error> {
        let mut upload = Upload::default();
        if !self.options.preprocess.trim.cuts() {
            // The channel count is only a fallback for the cost estimate.
            match audio::probe(
                self.input,
                FFPROBE.as_ref(),
                self.context.runner.as_ref(),
                self.cancel,
            )
            .await
            {
                Ok(source) => upload.channels = source.channels,
                Err(error @ deepgram_transcription::Error::Cancelled) => return Err(error.into()),
                Err(error) => self
                    .printer
                    .detail(&format!("channels: unknown ({error})"))?,
            }
            return Ok(upload);
        }
        let Some((ffmpeg, ffprobe)) = self.programs().await? else {
            return Ok(upload);
        };
        self.printer
            .status(&format!("Preprocessing {} before upload.", self.name))?;
        self.printer.detail(&format!(
            "mono: {} trim_mode: {}",
            self.options.preprocess.mono, self.options.preprocess.trim
        ))?;

        let tools = Tools {
            ffmpeg: &ffmpeg,
            ffprobe: &ffprobe,
            runner: self.context.runner.as_ref(),
            stream: self.context.stream.as_ref(),
        };
        let source = match audio::probe(self.input, tools.ffprobe, tools.runner, self.cancel).await
        {
            Ok(source) => source,
            Err(error @ deepgram_transcription::Error::Cancelled) => return Err(error.into()),
            Err(error) => {
                self.printer
                    .warn("Could not measure the recording; uploading original audio.")?;
                self.printer.detail(&error.to_string())?;
                return Ok(upload);
            }
        };
        upload.timeline.source_duration = source.duration;
        upload.channels = source.channels;

        let prepared = audio::prepare(
            self.input,
            source,
            &self.options.preprocess,
            &self.context.temporary_audio,
            tools,
            self.cancel,
        )
        .await
        .map_err(|error| Error::context("preparing audio for upload", error.into()))?;
        // Decoded audio was counted sample by sample, which beats ffprobe's
        // estimate for containers without a duration index.
        match prepared {
            Prepared::Unchanged { source_duration } => {
                upload.measured(source_duration.unwrap_or_default());
                self.printer
                    .status("Nothing worth cutting was found; uploading original audio.")?;
            }
            Prepared::NoSpeech { source_duration } => {
                upload.measured(source_duration);
                // Every part of the recording was cut.
                upload.timeline.kept = Some(vec![]);
                upload.no_speech = true;
                self.printer.warn(
                    "No speech was detected; nothing is uploaded and the transcript is empty.",
                )?;
            }
            Prepared::Trimmed(audio) => {
                upload.measured(audio.source_duration);
                self.printer.status(&format!(
                    "Audio duration is {:.3} s, down from {:.3} s.",
                    audio.duration, audio.source_duration
                ))?;
                self.printer
                    .detail(&format!("kept_ranges: {}", audio.kept.len()))?;
                upload.channels = audio.channels;
                upload.timeline.kept = Some(audio.kept.clone());
                if let Ok(file) = std::fs::metadata(audio.path()) {
                    self.report_size(file.len())?;
                }
                upload.prepared = Some(audio);
            }
        }
        Ok(upload)
    }

    /// The programs that prepare and measure audio. A missing or outdated one is
    /// not fatal: the audio is uploaded unprocessed, which may keep billable
    /// silence but still produces a transcript.
    async fn programs(&mut self) -> Result<Option<(OsString, OsString)>, Error> {
        let reports = dependencies::manager(self.context)?
            .verify(self.cancel)
            .await?;
        for report in &reports {
            if report.satisfied {
                continue;
            }
            if report.error.is_empty() {
                self.printer
                    .warn(&format!("{} is not usable.", report.name))?;
            } else {
                self.printer.warn(&report.error)?;
            }
            self.printer
                .status("Uploading original audio without preprocessing.")?;
            self.printer.hint(&format!(
                "Run `deepgram-transcribe dependency install` to set {} up.",
                report.name
            ))?;
            return Ok(None);
        }
        let program = |name: &str| {
            reports
                .iter()
                .find(|report| report.name == name)
                .and_then(|report| report.path.clone())
                .map_or_else(|| name.into(), OsString::from)
        };
        Ok(Some((program(FFMPEG), program(FFPROBE))))
    }

    /// Re-encoding can increase the byte count, so this reports the measured
    /// comparison rather than promising a reduction.
    fn report_size(&mut self, size: u64) -> Result<(), Error> {
        let comparison = match size.cmp(&self.size) {
            std::cmp::Ordering::Less => format!("down from {}", file_size(self.size)),
            std::cmp::Ordering::Greater => format!("up from {}", file_size(self.size)),
            std::cmp::Ordering::Equal => "unchanged from the original".into(),
        };
        self.printer
            .status(&format!("Upload is {}, {comparison}.", file_size(size)))?;
        Ok(())
    }

    /// Writes the transcript, with every time mapped to the original recording,
    /// to the screen or to a file.
    fn write(&mut self, answer: &Answer) -> Result<(), Error> {
        let content = self.render(answer)?;
        let Some(path) = self.options.output.clone() else {
            return self
                .printer
                .out
                .write_all(&content)
                .map_err(|error| Error::context("writing transcript", error.into()));
        };
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            std::fs::create_dir_all(parent).map_err(|error| {
                Error::context(
                    format!("creating output directory for {path:?}"),
                    error.into(),
                )
            })?;
        }
        std::fs::write(&path, content).map_err(|error| {
            Error::context(format!("writing transcript to {path:?}"), error.into())
        })?;
        let path = path.display();
        self.printer.success(&match answer.cost() {
            Some(cost) => format!(
                "Saved the transcript to {path}, at a cost of {}.",
                cost::format_usd(cost)
            ),
            None if answer.no_request() => {
                format!("Saved the transcript to {path}, at a cost of {}.", cost::format_usd(0.0))
            }
            None => format!(
                "Saved the transcript to {path}. Deepgram does not publish a rate for the {} model, so what it cost will only be known once `job inspect` can read it from your bill.",
                answer.request.effective_model()
            ),
        })?;
        Ok(())
    }

    fn render(&self, answer: &Answer) -> Result<Vec<u8>, Error> {
        let mapped = answer.response.on_timeline(&answer.timeline);
        let model = answer.request.effective_model().to_owned();
        let diarized = answer.request.diarized();
        if self.options.format == Format::Json {
            let free = answer.no_request().then_some(0.0);
            return Ok(transcript_json::format(
                &mapped,
                &transcript_json::Meta {
                    filename: self.name.clone(),
                    file_size: self.size,
                    model,
                    language: answer.request.language.clone(),
                    diarized,
                    cache_hit: answer.cached,
                    cost_usd: answer.cost().or(free),
                    timeline: answer.timeline.clone(),
                },
            )?);
        }
        Ok(markdown::format(
            Some(&mapped),
            &markdown::MetaInfo {
                filename: self.name.clone(),
                file_size: file_size(self.size),
                model,
                diarized,
                keyterms: answer
                    .request
                    .keyterms()
                    .into_iter()
                    .map(str::to_owned)
                    .collect(),
                timestamp: Some(self.context.now.clone()),
                source_duration: answer.timeline.source_duration,
            },
        )
        .into_bytes())
    }
}

impl Upload {
    fn measured(&mut self, source_duration: f64) {
        if source_duration > 0.0 {
            self.timeline.source_duration = source_duration;
        }
    }
}

impl Answer {
    /// Whether the recording held no speech, so Deepgram was not asked.
    fn no_request(&self) -> bool {
        self.timeline.kept.as_ref().is_some_and(Vec::is_empty)
    }
}

/// Lists the words a transcript listened for, shortened to stay readable.
fn summary(terms: &[String]) -> String {
    if terms.is_empty() {
        return "(none)".into();
    }
    let mut sorted = terms.to_vec();
    sorted.sort_unstable();
    let listed = sorted.len().min(TERMS_SUMMARY_LIMIT);
    let text = sorted[..listed].join(", ");
    match sorted.len() - listed {
        0 => text,
        more => format!("{text} and {more} more"),
    }
}
