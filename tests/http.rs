mod support;

use cli_command_kit::Mode;
use cli_deps::CancellationToken;
use deepgram_transcription::cache::{Cache, Envelope, JobRecord, source_key};
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc};
use support::{Programs, Server, agent, context, human, run};

struct Fixture {
    root: tempfile::TempDir,
    server: Server,
    programs: Arc<Programs>,
    context: deepgram_transcribe_cli::Context,
    input: String,
}

impl Fixture {
    async fn new(programs: Programs) -> Self {
        let root = tempfile::tempdir().unwrap();
        let server = Server::start().await;
        let programs = Arc::new(programs);
        let mut context = context(root.path(), &programs);
        context.endpoint = server.origin.clone();
        context.api_key = "fixture-key".into();
        let input = root.path().join("talk.wav");
        std::fs::write(&input, b"original recording").unwrap();
        Self {
            input: input.to_str().unwrap().into(),
            root,
            server,
            programs,
            context,
        }
    }

    fn create<'a>(&'a self, flags: &[&'a str]) -> Vec<&'a str> {
        let mut args = vec!["transcript", "create", &self.input];
        args.extend(flags);
        args
    }

    async fn json(&self, flags: &[&str]) -> (Value, String) {
        let mut args = self.create(flags);
        args.extend(["--format", "json"]);
        let run = agent(&self.context, &args).await;
        assert_eq!(run.code, 0, "{}", run.err);
        (serde_json::from_str(&run.out).unwrap(), run.err)
    }

    fn cache(&self) -> Cache {
        Cache::new(&self.context.default_cache)
    }

    fn prepared_is_empty(&self) -> bool {
        std::fs::read_dir(&self.context.temporary_audio)
            .unwrap()
            .next()
            .is_none()
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }
}

#[tokio::test]
async fn trimmed_audio_is_uploaded_and_reported_on_the_original_timeline() {
    let fixture = Fixture::new(Programs::default()).await;
    let (document, err) = fixture.json(&[]).await;

    let kept = document["kept_ranges"].as_array().unwrap();
    assert_eq!(kept.len(), 1);
    let (start, end) = (
        kept[0]["start"].as_f64().unwrap(),
        kept[0]["end"].as_f64().unwrap(),
    );
    assert!((1.0..2.5).contains(&start) && (4.0..5.5).contains(&end));
    let word = document["words"][0]["start"].as_f64().unwrap();
    assert!((word - (start + 0.4)).abs() < 1e-5);
    let utterance = document["utterances"][0]["end"].as_f64().unwrap();
    assert!((utterance - (start + 0.9)).abs() < 1e-5);
    let samples = fixture.programs.pcm.len() as f64 / 2.0;
    assert_eq!(document["duration"], samples / 16_000.0);
    assert_eq!(document["transcribed_duration"], 600);
    assert_eq!(document["cache_hit"], false);
    assert_eq!(document["schema"], 1);
    assert_eq!(
        document["source"],
        json!({"filename": "talk.wav", "size_bytes": 18})
    );
    assert_eq!(document["words"][0]["speaker"], 0);
    let cost = document["cost_estimate_usd"].as_f64().unwrap();
    assert!((cost - 0.056).abs() < 1e-9);

    let upload = fixture.server.audio(0);
    assert_eq!(upload.len(), ((end - start) * 32_000.0).round() as usize);
    assert_eq!(
        fixture.server.seen.lock().unwrap()[0].content_type,
        "audio/flac"
    );
    assert!(err.contains("INFO: mono: true trim_mode: vad\n"), "{err}");
    assert!(err.contains(", down from 7.534 s.\n"), "{err}");
    assert!(err.contains("kept_ranges: 1\n"));
    assert!(err.contains(", up from 18 B.\n"));
    assert!(fixture.prepared_is_empty());

    let record = fixture.cache().records().unwrap().remove(0);
    assert!(record.preprocessed);
    assert_eq!((record.channels, record.language.as_str()), (1, "en"));
    assert_eq!(record.cost_usd, "$0.056");
    assert_eq!(
        record.timestamp.unwrap().to_rfc3339(),
        "2026-07-14T11:00:00-07:00"
    );
    let envelope = fixture.cache().envelope(&record.sha256).unwrap();
    assert_eq!(
        envelope.response.unwrap().metadata.extra["future"]["kept"],
        true
    );

    // A cache hit produces the same document, offline and without a key.
    let mut offline = fixture.context.clone();
    offline.api_key = String::new();
    let mut args = fixture.create(&[]);
    args.extend(["--format=json"]);
    let hit = agent(&offline, &args).await;
    assert_eq!(hit.code, 0, "{}", hit.err);
    let mut cached: Value = serde_json::from_str(&hit.out).unwrap();
    assert_eq!(cached["cache_hit"], true);
    cached["cache_hit"] = false.into();
    assert_eq!(cached, document);
    assert!(
        hit.err
            .contains("INFO: Cache hit for talk.wav, serving the cached response.\n")
    );
    assert!(hit.err.contains(&format!("cache_key: {}", record.sha256)));
    assert_eq!(fixture.server.requests(), 1);
}

#[tokio::test]
async fn requests_carry_only_the_documented_options() {
    let fixture = Fixture::new(Programs::default()).await;
    let terms = fixture.path("terms.txt");
    std::fs::write(&terms, "# comment\nEnvoy\nrust\n").unwrap();
    let terms = terms.to_str().unwrap();
    let run = agent(
        &fixture.context,
        &fixture.create(&[
            "--no-preprocess",
            "--no-tech-terms",
            "--term",
            "-Rust, Envoy",
            "-t",
            "Zed",
            "--terms-file",
            terms,
            "--language",
            "first",
            "--language=multi",
        ]),
    )
    .await;
    assert_eq!(run.code, 0, "{}", run.err);
    let pair = |key: &str, value: &str| (key.to_owned(), value.to_owned());
    assert_eq!(
        fixture.server.query(0),
        [
            pair("diarize_model", "latest"),
            pair("keyterm", "-Rust"),
            pair("keyterm", "Envoy"),
            pair("keyterm", "Zed"),
            pair("keyterm", "rust"),
            pair("language", "multi"),
            pair("model", "nova-3"),
            pair("punctuate", "true"),
            pair("smart_format", "true"),
            pair("utterances", "true"),
        ]
    );
    assert_eq!(fixture.server.audio(0), b"original recording");
    assert_eq!(
        fixture.server.seen.lock().unwrap()[0].content_type,
        "audio/wav"
    );
    let run = agent(
        &fixture.context,
        &fixture.create(&["--no-cache", "--no-diarize", "--model", "nova-2"]),
    )
    .await;
    assert!(run.out.contains("| **Diarization** | `false` |"));
    let query = fixture.server.query(1);
    assert!(query.contains(&pair("keywords", "Kubernetes")));
    assert!(!query.iter().any(|(key, _)| key.contains("diarize")));
}

#[tokio::test]
async fn cache_hits_on_content_describe_the_request_that_was_made() {
    let fixture = Fixture::new(Programs::default()).await;
    let (document, _) = fixture
        .json(&["--model", "nova-2", "--no-diarize", "-t", "Envoy"])
        .await;
    assert!(document["cost_estimate_usd"].is_null());
    let mut record = fixture.cache().records().unwrap().remove(0);
    record.cost_usd = "$0.321".into();
    record.cost_is_actual = true;
    fixture.cache().save_record(record.clone()).unwrap();

    let (cached, err) = fixture.json(&["--no-tech-terms"]).await;
    assert_eq!(cached["model"], "nova-2");
    assert_eq!(cached["diarized"], false);
    assert!(cached["words"][0]["speaker"].is_null());
    assert_eq!(cached["kept_ranges"], document["kept_ranges"]);
    for expected in [
        "Cache hit for talk.wav on audio content, from a request with different options.",
        "WARN: The keyterms differ from the cached request.",
        "- cached: AWS, Agile, Angular, Azure, Bun, C++, CI/CD, Cassandra, Channel, Circuit Breaker and 70 more",
        "- requested: (none)",
        "Use --force to re-transcribe and be billed again.",
    ] {
        assert!(err.contains(expected), "{expected}: {err}");
    }
    // Serving a cached response leaves the billed history alone.
    assert_eq!(fixture.cache().records().unwrap(), vec![record.clone()]);
    assert_eq!(fixture.server.requests(), 1);

    // Audio prepared differently is the same content with different options.
    let (_, err) = fixture
        .json(&[
            "--model",
            "nova-2",
            "--no-diarize",
            "-t",
            "Envoy",
            "--no-mono",
        ])
        .await;
    assert!(err.contains("on audio content"), "{err}");

    let (forced, _) = fixture
        .json(&["--force", "--no-tech-terms", "--trim-mode", "none"])
        .await;
    assert_eq!(forced["request_id"], "request-2");
    assert!(forced["kept_ranges"].is_null());
    assert_eq!(fixture.cache().records().unwrap().len(), 2);
    let (uncached, _) = fixture.json(&["--no-cache"]).await;
    assert_eq!(uncached["request_id"], "request-3");
    assert_eq!(fixture.cache().records().unwrap().len(), 2);
}

#[tokio::test]
async fn responses_without_a_timeline_are_not_served_as_json() {
    let fixture = Fixture::new(Programs::default()).await;
    fixture.json(&[]).await;
    let record = fixture.cache().records().unwrap().remove(0);
    let strip = || {
        let mut envelope = fixture.cache().envelope(&record.sha256).unwrap();
        envelope.timeline = None;
        fixture.cache().save(&record.sha256, &envelope).unwrap();
    };
    strip();
    for flags in [&[][..], &["--model", "nova-2"]] {
        let run = agent(&fixture.context, &fixture.create(flags)).await;
        assert_eq!(run.code, 0);
        assert!(
            run.err
                .contains("its times may be on the trimmed audio rather than the original")
        );
        assert!(
            run.err
                .contains("HINT: Use --force to transcribe again and be billed again.\n")
        );
    }
    assert_eq!(fixture.server.requests(), 1);
    let (document, err) = fixture.json(&[]).await;
    assert!(err.contains("has no record of what trimming cut"), "{err}");
    assert_eq!(document["request_id"], "request-2");
    let (document, _) = fixture.json(&[]).await;
    assert_eq!(document["cache_hit"], true);
    strip();
    let (document, _) = fixture.json(&["--model", "nova-2"]).await;
    assert_eq!(document["request_id"], "request-3");
}

#[tokio::test]
async fn recordings_without_speech_cost_nothing_and_need_no_key() {
    let mut fixture = Fixture::new(Programs {
        pcm: vec![0; 64_000],
        ..Default::default()
    })
    .await;
    fixture.context.api_key = String::new();
    let (document, err) = fixture.json(&["--model", "nova-2"]).await;
    assert!(err.contains(
        "WARN: No speech was detected; nothing is uploaded and the transcript is empty."
    ));
    assert_eq!(document["request_id"], "");
    assert_eq!(document["kept_ranges"], json!([]));
    assert_eq!(document["cost_estimate_usd"], 0);
    assert_eq!(document["duration"], 2);
    assert_eq!(document["transcribed_duration"], 0);

    let output = fixture.path("notes/empty.md");
    let run = agent(
        &fixture.context,
        &fixture.create(&["-o", output.to_str().unwrap(), "--model", "nova-2"]),
    )
    .await;
    assert_eq!(run.code, 0);
    assert!(run.err.contains("at a cost of $0.000.\n"), "{}", run.err);
    let text = std::fs::read_to_string(output).unwrap();
    assert!(text.ends_with("*(Empty transcript)*\n"));
    assert!(text.contains("| **Duration** | 00:02 |"));
    assert!(!fixture.context.default_cache.exists());
    assert_eq!(fixture.server.requests(), 0);

    let silent = Fixture::new(Programs {
        silences: "lavfi.silence_start=0\n",
        ..Default::default()
    })
    .await;
    let (document, _) = silent
        .json(&["--trim-mode", "silence", "--silence-threshold", "-40dB"])
        .await;
    assert_eq!(document["kept_ranges"], json!([]));
    assert_eq!(silent.programs.calls("silencedetect=noise=-40dB:d=2.0"), 1);
}

#[tokio::test]
async fn unusable_programs_and_unreadable_recordings_upload_the_original() {
    for (programs, expected) in [
        (
            Programs {
                missing: true,
                ..Default::default()
            },
            "WARN: ffmpeg is missing in PATH",
        ),
        (
            Programs {
                version: "4.0",
                ..Default::default()
            },
            "dependency install` to set ffmpeg up.",
        ),
        (
            Programs {
                version: "custom",
                ..Default::default()
            },
            "WARN: could not parse ffmpeg version output",
        ),
        (
            Programs {
                probe: None,
                ..Default::default()
            },
            "WARN: Could not measure the recording; uploading original audio.",
        ),
        (
            Programs {
                pcm: support::SPEECH.to_vec(),
                ..Default::default()
            },
            "Nothing worth cutting was found; uploading original audio.",
        ),
    ] {
        let fixture = Fixture::new(programs).await;
        let (document, err) = fixture.json(&["--language", "unreported"]).await;
        assert!(err.contains(expected), "{expected}: {err}");
        assert!(document["kept_ranges"].is_null());
        assert_eq!(fixture.server.audio(0), b"original recording");
        assert!(fixture.prepared_is_empty());
        assert!(!fixture.cache().records().unwrap()[0].preprocessed);
    }
}

#[tokio::test]
async fn costs_fall_back_to_the_uploaded_channels() {
    let fixture = Fixture::new(Programs::default()).await;
    for (flags, channels) in [
        (&["--trim-mode", "none"][..], 2),
        (&["--no-mono"], 2),
        (&[], 1),
    ] {
        let mut flags = flags.to_vec();
        flags.extend(["--force", "--language", "unreported"]);
        let (document, _) = fixture.json(&flags).await;
        let cost = document["cost_estimate_usd"].as_f64().unwrap();
        assert!(
            (cost - 0.056 * f64::from(channels)).abs() < 1e-9,
            "{flags:?}"
        );
    }
    let unknown = Fixture::new(Programs {
        missing: true,
        ..Default::default()
    })
    .await;
    let (document, err) = unknown
        .json(&["--no-preprocess", "--language", "unreported"])
        .await;
    assert!(err.contains("INFO: channels: unknown (probing audio stream: "));
    let cost = document["cost_estimate_usd"].as_f64().unwrap();
    assert!((cost - 0.056).abs() < 1e-9);
}

#[tokio::test]
async fn failures_make_one_attempt_and_keep_their_wording() {
    let fixture = Fixture::new(Programs::default()).await;
    for (model, expected) in [
        ("http401", "deepgram API returned HTTP 401: {  \"err_msg\""),
        ("http402", "deepgram API returned HTTP 402: {"),
        ("http429", "deepgram API returned HTTP 429: {"),
        ("http500", "deepgram API returned HTTP 500: {"),
        ("garbage", "decoding response JSON: "),
    ] {
        let before = fixture.server.requests();
        let run = agent(&fixture.context, &fixture.create(&["--model", model])).await;
        assert_eq!(run.code, 1);
        assert!(run.out.is_empty());
        let expected = format!("ERR: transcribing \"talk.wav\": {expected}");
        assert!(run.err.contains(&expected), "{expected}: {}", run.err);
        assert_eq!(fixture.server.requests(), before + 1);
    }
    assert!(!fixture.context.default_cache.exists());

    let mut unreachable = fixture.context.clone();
    unreachable.endpoint = "http://127.0.0.1:1".into();
    let run = agent(&unreachable, &fixture.create(&[])).await;
    assert!(run.err.contains("executing request to Deepgram: "));

    let mut keyless = fixture.context.clone();
    keyless.api_key = String::new();
    let run = human(&keyless, &fixture.create(&[])).await;
    assert_eq!(run.code, 1);
    assert!(run.err.ends_with(
        "[ERROR] no Deepgram API key was given\n[HINT] Set DEEPGRAM_API_KEY in your environment, or pass --api-key.\n"
    ));

    let broken = Fixture::new(Programs {
        broken: true,
        ..Default::default()
    })
    .await;
    let run = agent(&broken.context, &broken.create(&[])).await;
    assert_eq!(run.code, 1);
    assert!(run.err.contains(
        "ERR: preparing audio for upload: ffmpeg decoding audio for voice detection failed: cannot decode"
    ));
    assert_eq!(broken.server.requests(), 0);
    assert!(broken.prepared_is_empty());
}

#[tokio::test]
async fn transcripts_are_saved_with_ordinary_permissions() {
    let mut fixture = Fixture::new(Programs::default()).await;
    let output = fixture.path("notes/result.md");
    let flags = ["--no-tech-terms", "-o", output.to_str().unwrap()];
    let run = human(&fixture.context, &fixture.create(&flags)).await;
    assert_eq!(run.code, 0, "{}", run.err);
    assert!(run.out.is_empty());
    assert!(run.err.contains("[OK] Saved the transcript to "));
    assert!(run.err.contains(", at a cost of $0.043.\n"));
    let text = std::fs::read_to_string(&output).unwrap();
    assert!(text.contains("| **Date** | 2026-07-14 11:00:00 PDT |\n| **File Size** | 18 B |\n| **Duration** | 00:07 |\n| **Transcribed** | 10:00 |\n"));
    assert!(text.contains("### Speaker 0 (00:0"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let plain = fixture.path("plain");
        std::fs::write(&plain, "").unwrap();
        let mode = |path: &std::path::Path| std::fs::metadata(path).unwrap().permissions().mode();
        assert_eq!(mode(&output), mode(&plain));
    }
    let run = agent(
        &fixture.context,
        &fixture.create(&[
            "--force",
            "--model",
            "nova-2",
            "-o",
            output.to_str().unwrap(),
        ]),
    )
    .await;
    assert!(
        run.err
            .contains("Deepgram does not publish a rate for the nova-2 model")
    );

    // A cache that cannot be written still delivers the transcript.
    fixture.context.default_cache = fixture.path("cache-is-file");
    std::fs::write(&fixture.context.default_cache, "keep").unwrap();
    let run = agent(&fixture.context, &fixture.create(&[])).await;
    assert_eq!(run.code, 0);
    assert!(run.out.contains("Remote speech"));
    assert!(
        run.err
            .contains("WARN: Could not write the response to cache: ")
    );

    let blocked = fixture.path("cache-is-file/out.md");
    let run = agent(
        &fixture.context,
        &fixture.create(&["--no-cache", "-o", blocked.to_str().unwrap()]),
    )
    .await;
    assert_eq!(run.code, 1);
    assert!(run.err.contains("ERR: creating output directory for "));
    let directory = fixture.root.path().to_str().unwrap().to_owned();
    let run = agent(
        &fixture.context,
        &fixture.create(&["--no-cache", "-o", &directory]),
    )
    .await;
    assert!(run.err.contains("ERR: writing transcript to "));
}

#[tokio::test]
async fn cancellation_aborts_an_inflight_upload_without_retry_or_history() {
    let fixture = Fixture::new(Programs::default()).await;
    let cancel = CancellationToken::new();
    let token = cancel.clone();
    let seen = fixture.server.seen.clone();
    let watch = tokio::spawn(async move {
        while seen.lock().unwrap().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        token.cancel();
    });
    let args = fixture.create(&["--model", "slow"]);
    let outcome = run(&fixture.context, &args, Mode::Agent, &cancel).await;
    watch.await.unwrap();
    assert_eq!(outcome.code, 130);
    assert!(outcome.out.is_empty());
    assert_eq!(fixture.server.requests(), 1);
    assert!(!fixture.context.default_cache.exists());
    assert_eq!(outcome.err.matches("ERR:").count(), 1);
    assert!(fixture.prepared_is_empty());
}

#[tokio::test]
async fn billed_history_refresh_preserves_responses_limits_and_pending_estimates() {
    let fixture = Fixture::new(Programs::default()).await;
    let context = &fixture.context;
    let cache = fixture.cache();
    for (id, request, offset) in [
        ("paid", "paid", "14T18:00:00-07:00"),
        ("pending", "pending", "13T18:00:00Z"),
        ("unsent", "", "12T18:00:00+05:30"),
    ] {
        let record = JobRecord {
            sha256: source_key(id.as_bytes()),
            request_id: request.into(),
            filename: format!("{id}.wav"),
            filepath: format!("/recordings/{id}.wav"),
            timestamp: Some(
                chrono::DateTime::parse_from_rfc3339(&format!("2026-10-{offset}")).unwrap(),
            ),
            duration_seconds: 60.0,
            channels: 1,
            model: "nova-3".into(),
            diarize_model: "latest".into(),
            cost_usd: "$0.006".into(),
            ..Default::default()
        };
        let response = serde_json::from_value(json!({"metadata": {"duration": 60}})).unwrap();
        let envelope = Envelope {
            record: Some(record.clone()),
            response: Some(response),
            timeline: None,
        };
        cache.save(&record.sha256, &envelope).unwrap();
    }
    let run = agent(context, &["job", "list"]).await;
    assert_eq!(run.code, 0, "{}", run.err);
    assert_eq!(
        run.out,
        "date\tfile\tduration\tchannels\tmodel\tcost\trequest_id\n\
         2026-10-14\tpaid.wav\t01:00\t1\tnova-3\t$0.123\tpaid\n\
         2026-10-13\tpending.wav\t01:00\t1\tnova-3\tnot billed yet\tpending\n\
         2026-10-12\tunsent.wav\t01:00\t1\tnova-3\tnot billed yet\t\n\
         transcriptions: 3\n\
         total_duration: 03:00\n\
         total_billed: $0.123, covering 1 of 3 transcriptions\n"
    );
    assert!(
        run.err
            .starts_with("INFO: cost lookup failed for pending: ")
    );
    assert_eq!(run.err.lines().count(), 1);
    let record = cache.find_request("paid").unwrap();
    assert!(record.cost_is_actual);
    assert!(cache.response(&record.sha256).is_ok());

    for (limit, rows) in [("1", 1), ("0", 3), ("-5", 3), ("9", 3)] {
        let run = human(context, &["job", "list", "--limit", limit]).await;
        assert_eq!(run.code, 0, "{}", run.err);
        assert_eq!(run.out.matches(".wav").count(), rows);
        assert!(run.err.is_empty());
    }
    let run = human(context, &["job", "list", "--limit=1"]).await;
    assert!(run.out.contains("│ DATE "), "{}", run.out);
    assert!(
        run.out
            .ends_with("\nTranscriptions:  1\nTotal duration:  01:00\nTotal billed:    $0.123\n")
    );
    let run = agent(context, &["job", "inspect", "PENDING"]).await;
    assert_eq!(
        run.out,
        "file_name: pending.wav\noriginal_path: /recordings/pending.wav\nrequest_id: pending\n\
         transcribed_at: 2026-10-13 18:00:00 UTC\nduration: 01:00\nchannels: 1\n\
         preprocessing_requested: false\nmodel: nova-3\nspeaker_labels: latest diarizer\n\
         cost: not billed yet, estimated at $0.006\n"
    );
    let run = human(context, &["job", "inspect", "paid"]).await;
    assert!(run.out.starts_with("Transcription details\n-----"));
    assert!(
        run.out
            .contains("Transcribed at:           2026-10-14 18:00:00 PDT\n")
    );
    assert!(run.out.contains("Cost:                     $0.123\n"));

    let mut record = cache.find_request("pending").unwrap();
    record.cost_usd = "unknown".into();
    record.diarize_model = String::new();
    record.filepath = String::new();
    record.timestamp = None;
    cache.save_record(record).unwrap();
    let run = agent(context, &["job", "inspect", "pending"]).await;
    assert!(
        run.out
            .contains("speaker_labels: not requested\ncost: not billed yet\n")
    );
    assert!(!run.out.contains("original_path") && !run.out.contains("transcribed_at"));
    let run = agent(context, &["job", "list"]).await;
    assert!(run.out.contains("unknown\tpending.wav"));

    let unbilled = support::context(&fixture.path("offline"), &fixture.programs);
    let offline = Cache::new(&unbilled.default_cache);
    let record = cache.records().unwrap().pop().unwrap();
    offline.save_record(record).unwrap();
    let run = agent(&unbilled, &["job", "list"]).await;
    assert!(run.out.ends_with("total_billed: not billed yet\n"));
}
