use async_trait::async_trait;
use cli_deps::{CancellationToken, CommandRunner};
use deepgram_transcription::{
    Error,
    audio::{
        Prepared, PreprocessOptions, StreamInfo, Tools, TrimMode, TrimmedAudio, VadOptions,
        mime_type, parse_probe, prepare, probe,
    },
    stream::{Input, Output, StreamRunner},
    timeline::Range,
};
use std::{
    ffi::{OsStr, OsString},
    path::Path,
    sync::Mutex,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

static SPEECH: &[u8] = include_bytes!("data/speech-16k-mono.s16le");

/// Deliberately not a multiple of any frame size, so decoded audio arrives split
/// mid-frame.
const CHUNK: usize = 1001;

/// Answers the calls that prepare audio. Its encoder copies the PCM piped into
/// it, which lets a test read back exactly which samples were kept.
#[derive(Default)]
struct FakeFfmpeg {
    /// What a full decode produces.
    decoded: Vec<u8>,
    /// What the 16 kHz decode for voice detection produces.
    speech: Vec<u8>,
    /// What silencedetect prints.
    silences: &'static str,
    /// A call whose arguments contain this fails.
    fail: &'static str,
    /// The encoder stops reading without reporting a failure.
    deaf: bool,
    calls: Mutex<Vec<String>>,
}

fn failure() -> cli_deps::Error {
    std::io::Error::other("ffmpeg diagnostic").into()
}

impl FakeFfmpeg {
    fn record(&self, call: String) -> cli_deps::Result<()> {
        let fails = !self.fail.is_empty() && call.contains(self.fail);
        self.calls.lock().unwrap().push(call);
        if fails { Err(failure()) } else { Ok(()) }
    }

    fn calls(&self, marker: &str) -> usize {
        let calls = self.calls.lock().unwrap();
        calls.iter().filter(|call| call.contains(marker)).count()
    }

    async fn run(&self, options: &PreprocessOptions, source: StreamInfo, into: &Path) -> Outcome {
        let tools = Tools {
            ffmpeg: "ffmpeg".as_ref(),
            ffprobe: "ffprobe".as_ref(),
            runner: self,
            stream: self,
        };
        prepare(
            Path::new("talk.wav"),
            source,
            options,
            into,
            tools,
            &CancellationToken::new(),
        )
        .await
    }
}

type Outcome = Result<Prepared, Error>;

#[async_trait]
impl CommandRunner for FakeFfmpeg {
    async fn run(
        &self,
        _: &OsStr,
        args: &[String],
        cancel: &CancellationToken,
    ) -> cli_deps::Result<Vec<u8>> {
        if cancel.is_cancelled() {
            return Err(cli_deps::Error::Cancelled);
        }
        self.record(args.join(" "))?;
        Ok(self.silences.into())
    }
}

#[async_trait]
impl StreamRunner for FakeFfmpeg {
    async fn run(
        &self,
        _: &OsStr,
        args: &[OsString],
        stdin: Option<Input>,
        stdout: Option<Output>,
        cancel: &CancellationToken,
    ) -> cli_deps::Result<()> {
        if cancel.is_cancelled() {
            return Err(cli_deps::Error::Cancelled);
        }
        let args: Vec<_> = args.iter().map(|arg| arg.to_str().unwrap()).collect();
        let call = args.join(" ");
        let recorded = self.record(call.clone());
        if let Some(mut stdin) = stdin {
            recorded?;
            let mut pcm = vec![];
            if !self.deaf {
                stdin.read_to_end(&mut pcm).await?;
            }
            std::fs::write(args.last().unwrap(), pcm)?;
            return Ok(());
        }
        recorded?;
        let pcm = if call.contains("-ac 1 -ar 16000 ") {
            &self.speech
        } else {
            &self.decoded
        };
        let mut stdout = stdout.unwrap();
        for chunk in pcm.chunks(CHUNK) {
            stdout.write_all(chunk).await?;
        }
        stdout.shutdown().await?;
        Ok(())
    }
}

/// Interleaved samples whose value is the frame index, so a test can tell which
/// frames survived a cut.
fn counting(frames: u16, channels: usize) -> Vec<u8> {
    (0..frames)
        .flat_map(|frame| std::iter::repeat_n(frame.to_le_bytes(), channels).flatten())
        .collect()
}

fn noise(seconds: usize) -> Vec<u8> {
    let mut state = 0x2545_f491_u32;
    (0..seconds * 16_000)
        .flat_map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            i16::to_le_bytes((state % 6000) as i16 - 3000)
        })
        .collect()
}

fn source(channels: u32) -> StreamInfo {
    StreamInfo {
        duration: 10.0,
        sample_rate: 1000,
        channels,
    }
}

fn silence_options(padding: f64) -> PreprocessOptions {
    PreprocessOptions {
        mono: false,
        trim: TrimMode::Silence,
        silence_threshold: "-40dB".into(),
        silence_duration: "1.5".into(),
        padding,
        ..Default::default()
    }
}

fn trimmed(outcome: Outcome) -> TrimmedAudio {
    match outcome {
        Ok(Prepared::Trimmed(audio)) => audio,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn silence_is_cut_at_exact_samples_and_the_tail_ends_with_the_audio() {
    let directory = tempfile::tempdir().unwrap();
    for channels in [1, 2] {
        let fake = FakeFfmpeg {
            decoded: counting(10_000, channels),
            // The second silence is still open when the audio ends.
            silences: "lavfi.silence_start=2\nlavfi.silence_end=4\nlavfi.silence_start=6\n",
            ..Default::default()
        };
        let audio = trimmed(
            fake.run(
                &silence_options(0.5),
                source(channels as u32),
                directory.path(),
            )
            .await,
        );
        assert_eq!(
            audio.kept,
            [
                Range {
                    start: 0.0,
                    end: 2.5
                },
                Range {
                    start: 3.5,
                    end: 6.5
                }
            ]
        );
        assert_eq!((audio.source_duration, audio.duration), (10.0, 5.5));
        assert_eq!(audio.channels, channels as u32);
        let whole = counting(10_000, channels);
        let byte = |frame: usize| frame * channels * 2;
        assert_eq!(
            std::fs::read(audio.path()).unwrap(),
            [&whole[byte(0)..byte(2500)], &whole[byte(3500)..byte(6500)]].concat()
        );
        assert_eq!(fake.calls("silencedetect=noise=-40dB:d=1.5"), 1);
        assert_eq!(
            fake.calls(&format!(
                "-ac {channels} -ar 1000 -f s16le -c:a pcm_s16le pipe:1"
            )),
            1
        );
        assert_eq!(
            fake.calls(&format!(
                "-f s16le -ar 1000 -ac {channels} -i pipe:0 -c:a flac -sample_fmt s16"
            )),
            1
        );
        let path = audio.path();
        assert_eq!(mime_type(&path), "audio/flac");
        drop(audio);
        assert!(!path.exists());
    }
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn a_recording_kept_whole_is_measured_without_encoding_it() {
    let directory = tempfile::tempdir().unwrap();
    for (silences, encodes) in [
        ("", 0),
        // The silence lasted past the padded span, so the recording might too.
        ("lavfi.silence_start=9.8\n", 1),
        ("lavfi.silence_start=4\nlavfi.silence_end=4.4\n", 0),
    ] {
        let fake = FakeFfmpeg {
            decoded: counting(10_000, 1),
            silences,
            ..Default::default()
        };
        let options = PreprocessOptions {
            mono: true,
            ..silence_options(0.5)
        };
        let outcome = fake.run(&options, source(2), directory.path()).await;
        assert!(
            matches!(
                outcome,
                Ok(Prepared::Unchanged {
                    source_duration: Some(10.0)
                })
            ),
            "{outcome:?}"
        );
        assert_eq!(fake.calls("pipe:0"), encodes, "{silences}");
    }
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn modes_that_cut_nothing_run_no_program() {
    let fake = FakeFfmpeg::default();
    let options = PreprocessOptions {
        trim: TrimMode::None,
        ..Default::default()
    };
    let outcome = fake
        .run(&options, source(2), Path::new("absent-directory"))
        .await;
    assert!(matches!(
        outcome,
        Ok(Prepared::Unchanged {
            source_duration: None
        })
    ));
    assert_eq!(fake.calls(""), 0);
}

#[tokio::test]
async fn speech_is_kept_and_noise_is_dropped() {
    let directory = tempfile::tempdir().unwrap();
    let pcm = [noise(2), SPEECH.to_vec(), noise(3)].concat();
    let fake = FakeFfmpeg {
        decoded: pcm.clone(),
        speech: pcm,
        ..Default::default()
    };
    let source = StreamInfo {
        duration: 0.0,
        sample_rate: 16_000,
        channels: 1,
    };
    let options = PreprocessOptions {
        padding: 0.1,
        ..Default::default()
    };
    let audio = trimmed(fake.run(&options, source, directory.path()).await);
    let [kept] = audio.kept.as_slice() else {
        panic!("{:?}", audio.kept);
    };
    let speech_end = 2.0 + SPEECH.len() as f64 / 32_000.0;
    assert!(
        (kept.start - 2.0).abs() < 0.4 && (kept.end - speech_end).abs() < 0.4,
        "{kept:?}"
    );
    assert!((audio.duration - kept.length()).abs() < 1e-9);
    drop(audio);

    let fake = FakeFfmpeg {
        decoded: noise(3),
        speech: noise(3),
        ..Default::default()
    };
    let outcome = fake.run(&options, source, directory.path()).await;
    assert!(
        matches!(
            outcome,
            Ok(Prepared::NoSpeech {
                source_duration: 3.0
            })
        ),
        "{outcome:?}"
    );

    // An odd byte count leaves a partial frame and a dangling byte.
    let partial = SPEECH[..SPEECH.len() - 101].to_vec();
    let fake = FakeFfmpeg {
        decoded: partial.clone(),
        speech: partial,
        ..Default::default()
    };
    let outcome = fake
        .run(&PreprocessOptions::default(), source, directory.path())
        .await;
    assert!(outcome.is_ok(), "{outcome:?}");
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn failures_name_the_step_and_leave_nothing_behind() {
    let directory = tempfile::tempdir().unwrap();
    let silences = "lavfi.silence_start=2\nlavfi.silence_end=4\n";
    for (fail, trim, expected) in [
        ("silencedetect", TrimMode::Silence, "silence detection"),
        ("-ar 16000", TrimMode::Vad, "voice detection"),
        ("pipe:0", TrimMode::Silence, "encoding trimmed audio"),
        (
            "-ar 1000 -f s16le -c:a",
            TrimMode::Silence,
            "decoding audio",
        ),
    ] {
        let fake = FakeFfmpeg {
            decoded: counting(60_000, 2),
            silences,
            fail,
            ..Default::default()
        };
        let options = PreprocessOptions {
            trim,
            ..silence_options(0.0)
        };
        let error = fake
            .run(&options, source(2), directory.path())
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains(expected), "{error}");
        assert!(error.contains("ffmpeg diagnostic"), "{error}");
    }
    let deaf = FakeFfmpeg {
        decoded: counting(60_000, 2),
        silences,
        deaf: true,
        ..Default::default()
    };
    let error = deaf
        .run(&silence_options(0.0), source(2), directory.path())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("encoding trimmed audio"));
    let broken = FakeFfmpeg {
        silences: "lavfi.silence_start=soon\n",
        ..Default::default()
    };
    assert!(
        broken
            .run(&silence_options(0.0), source(2), directory.path())
            .await
            .is_err()
    );
    assert!(
        broken
            .run(
                &silence_options(0.0),
                source(2),
                &directory.path().join("absent")
            )
            .await
            .unwrap_err()
            .to_string()
            .contains("temporary audio directory")
    );
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn cancellation_is_reported_as_cancellation() {
    let fake = FakeFfmpeg::default();
    let cancel = CancellationToken::new();
    cancel.cancel();
    let tools = Tools {
        ffmpeg: "ffmpeg".as_ref(),
        ffprobe: "ffprobe".as_ref(),
        runner: &fake,
        stream: &fake,
    };
    let options = PreprocessOptions::default();
    let outcome = prepare(
        Path::new("talk.wav"),
        source(1),
        &options,
        Path::new("absent"),
        tools,
        &cancel,
    )
    .await;
    assert!(matches!(outcome, Err(Error::Cancelled)));
    let outcome = probe(Path::new("talk.wav"), tools.ffprobe, &fake, &cancel).await;
    assert!(matches!(outcome, Err(Error::Cancelled)));
    assert_eq!(fake.calls(""), 0);

    /// Cancels the run while its decoder is working.
    struct Cancelling(CancellationToken);
    #[async_trait]
    impl StreamRunner for Cancelling {
        async fn run(
            &self,
            _: &OsStr,
            _: &[OsString],
            stdin: Option<Input>,
            _: Option<Output>,
            _: &CancellationToken,
        ) -> cli_deps::Result<()> {
            if stdin.is_none() {
                self.0.cancel();
            }
            Err(cli_deps::Error::Cancelled)
        }
    }
    let directory = tempfile::tempdir().unwrap();
    for trim in [TrimMode::Vad, TrimMode::Silence] {
        let token = CancellationToken::new();
        let silent = FakeFfmpeg {
            silences: "lavfi.silence_start=2\nlavfi.silence_end=4\n",
            ..Default::default()
        };
        let stream = Cancelling(token.clone());
        let options = PreprocessOptions {
            trim,
            ..Default::default()
        };
        let tools = Tools {
            runner: &silent,
            stream: &stream,
            ..tools
        };
        let outcome = prepare(
            Path::new("talk.wav"),
            source(1),
            &options,
            directory.path(),
            tools,
            &token,
        )
        .await;
        assert!(matches!(outcome, Err(Error::Cancelled)), "{outcome:?}");
    }
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
}

#[test]
fn fingerprints_describe_only_the_options_that_change_the_upload() {
    let options = PreprocessOptions::default();
    assert_eq!(
        options.fingerprint(),
        "mono=true;trim=vad;padding=0.3;threshold=0.5;min_speech=0.25;min_silence=1"
    );
    let silence = PreprocessOptions {
        mono: false,
        trim: TrimMode::Silence,
        silence_threshold: String::new(),
        silence_duration: String::new(),
        padding: 0.00002,
        ..options.clone()
    };
    assert_eq!(
        silence.fingerprint(),
        "mono=false;trim=silence;padding=2e-05;threshold=-30dB;duration=2.0"
    );
    let extreme = PreprocessOptions {
        padding: 1_234_567.5,
        vad: VadOptions {
            threshold: f64::NAN,
            min_speech: f64::INFINITY,
            min_silence: f64::NEG_INFINITY,
        },
        ..options.clone()
    };
    assert_eq!(
        extreme.fingerprint(),
        "mono=true;trim=vad;padding=1.2345675e+06;threshold=NaN;min_speech=+Inf;min_silence=-Inf"
    );
    let none = PreprocessOptions {
        trim: TrimMode::None,
        ..options
    };
    assert_eq!(none.fingerprint(), "trim=none");
}

#[test]
fn probes_accept_unknown_durations_and_reject_invalid_details() {
    let details = |stream: &str, format: &str| {
        parse_probe(format!(r#"{{"streams":[{{{stream}}}],"format":{{{format}}}}}"#).as_bytes())
    };
    let known = r#""sample_rate":"44100","channels":2"#;
    for (duration, format, expected) in [
        (r#""duration":"3.5","#, r#""duration":"9""#, 3.5),
        (r#""duration":"N/A","#, r#""duration":"9""#, 9.0),
        ("", r#""duration":"""#, 0.0),
    ] {
        let info = details(&format!("{duration}{known}"), format).unwrap();
        assert_eq!(info.duration, expected);
        assert_eq!((info.sample_rate, info.channels), (44_100, 2));
    }
    for value in ["0", "-1", "NaN", "inf", "long"] {
        assert!(details(&format!(r#""duration":"{value}",{known}"#), "").is_err());
    }
    for stream in [
        r#""channels":2"#,
        r#""sample_rate":"0","channels":2"#,
        r#""sample_rate":"fast","channels":2"#,
        r#""sample_rate":"8000""#,
        r#""sample_rate":"8000","channels":-1"#,
    ] {
        assert!(details(stream, "").is_err(), "{stream}");
    }
    for value in [
        "{}",
        r#"{"streams":[]}"#,
        r#"{"streams":[{},{}]}"#,
        "broken",
    ] {
        assert!(parse_probe(value.as_bytes()).is_err());
    }
    assert_eq!(mime_type(Path::new("VOICE.MP3")), "audio/mpeg");
    assert_eq!(mime_type(Path::new("VOICE")), "application/octet-stream");
}

#[cfg(unix)]
#[tokio::test]
async fn non_utf8_paths_are_rejected_instead_of_silently_addressing_another_file() {
    use std::os::unix::ffi::OsStringExt;
    let fake = FakeFfmpeg::default();
    let input = OsString::from_vec(b"audio-\xff.wav".to_vec());
    let outcome = probe(
        Path::new(&input),
        "ffprobe".as_ref(),
        &fake,
        &CancellationToken::new(),
    )
    .await;
    assert!(matches!(outcome, Err(Error::Invalid(_))));
    assert_eq!(fake.calls(""), 0);
}

#[test]
fn voice_options_are_validated() {
    assert!(VadOptions::default().validate().is_ok());
    let default = VadOptions::default();
    for (options, expected) in [
        (
            VadOptions {
                threshold: 0.0,
                ..default
            },
            "speech threshold 0 is outside (0, 1)",
        ),
        (
            VadOptions {
                threshold: 1.0,
                ..default
            },
            "speech threshold 1 is outside (0, 1)",
        ),
        (
            VadOptions {
                threshold: f64::NAN,
                ..default
            },
            "speech threshold NaN is outside (0, 1)",
        ),
        (
            VadOptions {
                min_speech: -1.0,
                ..default
            },
            "minimum speech duration -1 is negative",
        ),
        (
            VadOptions {
                min_silence: -0.5,
                ..default
            },
            "minimum silence duration -0.5 is negative",
        ),
    ] {
        assert_eq!(options.validate().unwrap_err().to_string(), expected);
    }
}
