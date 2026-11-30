mod support;

use cli_command_kit::Mode;
use cli_deps::CancellationToken;
use deepgram_transcribe_cli::entry;
use deepgram_transcription::cache::{Cache, JobRecord, source_key};
use std::sync::Arc;
use support::{Programs, agent, context, human, run};

const POINTER: &str = "Install the deepgram-transcribe skill using the Skills CLI:

  npx skills add alexgorbatchev/deepgram-transcribe-cli --skill deepgram-transcribe

Skill:

  https://github.com/alexgorbatchev/deepgram-transcribe-cli/tree/main/skills/deepgram-transcribe
";

#[tokio::test]
async fn metadata_and_invalid_arguments_have_no_filesystem_or_process_side_effects() {
    let root = tempfile::tempdir().unwrap();
    let programs = Arc::new(Programs::default());
    let context = context(root.path(), &programs);
    for args in [
        vec!["--version"],
        vec!["-v"],
        vec!["skill"],
        vec!["--help"],
        vec!["transcript", "--help"],
    ] {
        let outcome = agent(&context, &args).await;
        assert_eq!(outcome.code, 0);
        assert!(outcome.err.is_empty());
        match args[0] {
            "--version" | "-v" => {
                assert_eq!(outcome.out, concat!(env!("CARGO_PKG_VERSION"), "\n"));
            }
            "skill" => assert_eq!(outcome.out, POINTER),
            _ => assert!(outcome.out.contains("command: deepgram-transcribe")),
        }
    }
    for (args, expected) in [
        (vec!["--bogus"], "ERR: unknown flag: --bogus\n"),
        (
            vec!["transcript", "create", "a.wav", "--no-trim-silence"],
            "ERR: unknown flag: --no-trim-silence\n",
        ),
        (vec!["-x"], "ERR: unknown shorthand flag: -x\n"),
        (vec!["bogus"], "ERR: unknown command \"bogus\"\n"),
        (
            vec!["cache", "clear", "extra"],
            "ERR: unexpected argument \"extra\"\n",
        ),
        (
            vec!["dependency", "install", "extra"],
            "ERR: unexpected argument \"extra\"\n",
        ),
        (
            vec!["transcript", "create"],
            "ERR: the following required arguments were not provided: <audio-file>\n",
        ),
        (
            vec!["job", "list", "--limit", "few"],
            "ERR: invalid value 'few' for '--limit <limit>': invalid digit found in string\n",
        ),
        (
            vec!["transcript", "create", "a.wav", "--term"],
            "ERR: a value is required for '--term <term>' but none was supplied\n",
        ),
    ] {
        let outcome = agent(&context, &args).await;
        assert_eq!(outcome.code, 1);
        assert!(outcome.out.is_empty());
        assert!(outcome.err.ends_with(expected), "{args:?}: {}", outcome.err);
    }
    assert_eq!(programs.calls(""), 0);
    assert!(!context.managed_bin.exists());
    assert!(!context.default_cache.exists());
}

#[tokio::test]
async fn transcription_flags_are_validated_before_the_recording_is_read() {
    let root = tempfile::tempdir().unwrap();
    let programs = Arc::new(Programs::default());
    let context = context(root.path(), &programs);
    for (flags, expected) in [
        (
            &["--format", "xml"][..],
            "unknown format \"xml\"; use markdown or json",
        ),
        (
            &["--trim-mode", "loud"],
            "unknown trim mode \"loud\"; use vad, silence or none",
        ),
        (&["--trim-padding", "-1"], "trim padding -1 is negative"),
        (&["--trim-padding=NaN"], "trim padding NaN is negative"),
        (
            &["--vad-threshold", "1"],
            "speech threshold 1 is outside (0, 1)",
        ),
        (
            &["--vad-min-speech=-0.5"],
            "minimum speech duration -0.5 is negative",
        ),
        (
            &["--vad-min-silence", "NaN"],
            "minimum silence duration NaN is negative",
        ),
        (
            &["--trim-mode", "none", "--trim-padding", "1"],
            "--trim-padding does not apply with --trim-mode none",
        ),
        (
            &["--trim-mode", "silence", "--vad-min-speech", "0.4"],
            "--vad-min-speech applies only with --trim-mode vad",
        ),
        (
            &["--silence-duration", "3"],
            "--silence-duration applies only with --trim-mode silence",
        ),
        (
            &["--silence-threshold", "-30dB", "--trim-mode", "none"],
            "--silence-threshold applies only with --trim-mode silence",
        ),
        (
            &["--trim-mode", "SILENCE"],
            "checking audio file \"absent.wav\": ",
        ),
    ] {
        let mut args = vec!["transcript", "create", "absent.wav"];
        args.extend(flags);
        let outcome = agent(&context, &args).await;
        assert_eq!(outcome.code, 1);
        assert!(outcome.out.is_empty());
        let expected = format!("ERR: {expected}");
        assert!(outcome.err.starts_with(&expected), "{}", outcome.err);
        assert_eq!(outcome.err.lines().count(), 1);
    }
    let input = root.path().join("talk.wav");
    std::fs::write(&input, "audio").unwrap();
    let input = input.to_str().unwrap();
    for terms in ["absent.txt", ""] {
        let args = ["transcript", "create", input, "--terms-file", terms];
        let outcome = agent(&context, &args).await;
        assert_eq!(outcome.code, 1);
        assert_eq!(
            outcome.err.contains("ERR: loading terms file: "),
            !terms.is_empty()
        );
    }
    let directory = root.path().to_str().unwrap();
    let outcome = agent(&context, &["transcript", "create", directory]).await;
    assert!(outcome.err.starts_with("ERR: reading audio file "));
}

#[tokio::test]
async fn history_only_status_and_safe_clear_count_real_responses() {
    let root = tempfile::tempdir().unwrap();
    let context = context(root.path(), &Arc::new(Programs::default()));
    let outcome = agent(&context, &["job", "list"]).await;
    assert_eq!(outcome.err, "INFO: No transcriptions have been made yet.\n");
    let cache = Cache::new(&context.default_cache);
    cache
        .save_record(JobRecord {
            sha256: source_key(b"history"),
            request_id: "history".into(),
            ..Default::default()
        })
        .unwrap();
    let outcome = agent(&context, &["cache", "status"]).await;
    assert_eq!(outcome.code, 0, "{}", outcome.err);
    assert!(outcome.out.starts_with("directory: "));
    assert!(outcome.out.ends_with("cached_responses: 0\n"));
    let outcome = human(&context, &["cache", "status"]).await;
    assert!(outcome.out.ends_with("\nCached responses:  0\n"));
    std::fs::write(cache.directory().join("unrelated.json"), "retain").unwrap();
    let outcome = agent(&context, &["cache", "clear"]).await;
    assert_eq!(outcome.code, 0);
    assert!(outcome.out.is_empty());
    assert!(
        outcome
            .err
            .starts_with("OK: Deleted 1 cached response(s) from ")
    );
    assert!(cache.directory().join("unrelated.json").exists());
    let outcome = agent(&context, &["job", "inspect", "absent"]).await;
    assert_eq!(outcome.code, 1);
    assert!(outcome.out.is_empty());
    assert_eq!(
        outcome.err,
        "ERR: looking up \"absent\": no transcription job found matching request ID \"absent\"\n\
         HINT: Run `deepgram-transcribe job list` to see the recordings that have been transcribed.\n"
    );
    let outcome = agent(&context, &["cache", "clear", "--cache-dir", "/"]).await;
    assert_eq!(outcome.code, 1);
    assert!(outcome.err.starts_with("ERR: refusing to clear"));
}

#[tokio::test]
async fn dependency_reports_and_explicit_package_actions_use_injected_runner() {
    for missing in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let programs = Arc::new(Programs {
            missing,
            ..Default::default()
        });
        let context = context(root.path(), &programs);
        let status = if missing {
            "none\tnot installed"
        } else {
            "7.1.1\tok"
        };
        let outcome = agent(&context, &["dependency", "list"]).await;
        assert_eq!(outcome.code, 0, "{}", outcome.err);
        assert_eq!(
            outcome.out,
            format!(
                "program\tneeds\tinstalled\tstatus\nffmpeg\t4.4\t{status}\nffprobe\t4.4\t{status}\n"
            )
        );
        let outcome = human(&context, &["dependency", "list"]).await;
        assert!(
            outcome
                .out
                .contains("│ PROGRAM │ NEEDS │ INSTALLED │ STATUS")
        );
        let outcome = agent(&context, &["dependency", "install"]).await;
        assert!(outcome.out.is_empty());
        if missing {
            assert_eq!(outcome.code, 1);
            assert!(outcome.err.contains("install manually"));
            assert_eq!(outcome.err.matches("ERR:").count(), 1);
            assert!(outcome.err.ends_with(
                "HINT: Install it yourself, then run `deepgram-transcribe dependency list` to check.\n"
            ));
        } else {
            assert_eq!(outcome.code, 0, "{}", outcome.err);
            assert_eq!(
                outcome.err,
                "OK: All required programs are already installed.\n"
            );
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            let outcome = agent(&context, &["dependency", "update"]).await;
            assert!(outcome.out.is_empty());
            if missing {
                assert_eq!(outcome.code, 1);
            } else {
                assert_eq!(outcome.code, 0, "{}", outcome.err);
                assert_eq!(outcome.err, "OK: Updated ffmpeg.\nOK: Updated ffprobe.\n");
            }
        }
    }
}

#[tokio::test]
async fn native_completions_groups_and_output_failures_are_reported() {
    let root = tempfile::tempdir().unwrap();
    let context = context(root.path(), &Arc::new(Programs::default()));
    for shell in ["bash", "zsh", "fish", "powershell"] {
        for descriptions in [true, false] {
            let mut args = vec!["completion", shell];
            if !descriptions {
                args.push("--no-descriptions");
            }
            let outcome = agent(&context, &args).await;
            assert_eq!(outcome.code, 0, "{}", outcome.err);
            assert!(outcome.out.contains("deepgram-transcribe"));
        }
    }
    for args in [
        vec![],
        vec!["help", "job", "inspect"],
        vec!["job"],
        vec!["cache"],
        vec!["transcript"],
        vec!["dependency"],
        vec!["completion"],
    ] {
        let outcome = human(&context, &args).await;
        assert_eq!(outcome.code, 0, "{}", outcome.err);
        let expected = match args.first().copied() {
            Some("help") => "job",
            Some(subject) => subject,
            None => "deepgram-transcribe",
        };
        assert!(outcome.out.contains(expected), "{args:?}: {}", outcome.out);
    }
    // People see the commands they look for; automated callers see all of them.
    let people = human(&context, &["--help"]).await.out;
    assert!(!people.contains("─ completion") && !people.contains("─ skill"));
    let machines = agent(&context, &["--help"]).await.out;
    assert!(machines.contains("- completion: ") && machines.contains("- skill: "));

    struct Broken;
    impl std::io::Write for Broken {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    for args in [
        vec!["skill"],
        vec!["completion", "fish"],
        vec!["cache", "status"],
        vec!["--help"],
        vec!["--version"],
    ] {
        let mut err = vec![];
        let code = entry(
            std::iter::once("deepgram-transcribe")
                .chain(args)
                .map(Into::into),
            || Ok(context.clone()),
            &mut Broken,
            &mut err,
            Mode::Agent,
            &CancellationToken::new(),
        )
        .await;
        assert_eq!(code, 1);
    }
}

#[test]
fn native_binary_keeps_metadata_streams_and_runtime_errors_separate() {
    let root = tempfile::tempdir().unwrap();
    for args in [
        vec!["--version"],
        vec!["skill"],
        vec!["transcript", "create"],
        vec!["transcript", "create", "missing.wav"],
        vec!["cache", "status"],
    ] {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_deepgram-transcribe"))
            .args(&args)
            .env("AGENT", "1")
            .env("HOME", root.path())
            .env("XDG_CACHE_HOME", root.path().join("cache"))
            .env("XDG_DATA_HOME", root.path().join("data"))
            .env_remove("DEEPGRAM_API_KEY")
            .output()
            .unwrap();
        let out = String::from_utf8(output.stdout).unwrap();
        let err = String::from_utf8(output.stderr).unwrap();
        match args.as_slice() {
            ["--version"] => {
                assert_eq!(out, concat!(env!("CARGO_PKG_VERSION"), "\n"));
                assert!(output.status.success());
                assert!(err.is_empty());
            }
            ["skill"] => {
                assert_eq!(out, POINTER);
                assert!(output.status.success());
            }
            ["cache", "status"] => {
                assert!(output.status.success());
                assert!(out.contains("cached_responses: 0"));
            }
            args => {
                assert_eq!(output.status.code(), Some(1));
                assert!(out.is_empty());
                assert_eq!(err.matches("ERR:").count(), 1);
                assert_eq!(err.contains("Usage:"), args.len() == 2, "{err}");
            }
        }
    }
    assert!(!root.path().join("data").exists());
}

#[test]
fn native_metadata_ignores_invalid_runtime_path_environment() {
    let root = tempfile::tempdir().unwrap();
    for args in [["--version"], ["skill"], ["--help"]] {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_deepgram-transcribe"))
            .args(args)
            .env("XDG_DATA_HOME", root.path().join("invalid:path"))
            .env_remove("DEEPGRAM_API_KEY")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!output.stdout.is_empty());
        assert!(output.stderr.is_empty());
    }
}

#[tokio::test]
async fn cancelled_runtime_operations_do_not_clear_cache_or_probe_dependencies() {
    let root = tempfile::tempdir().unwrap();
    let programs = Arc::new(Programs::default());
    let context = context(root.path(), &programs);
    let cache = Cache::new(&context.default_cache);
    let record = JobRecord {
        sha256: source_key(b"keep"),
        request_id: "keep".into(),
        ..Default::default()
    };
    cache.save_record(record.clone()).unwrap();
    let cancel = CancellationToken::new();
    cancel.cancel();
    for args in [["cache", "clear"], ["job", "list"], ["dependency", "list"]] {
        let outcome = run(&context, &args, Mode::Agent, &cancel).await;
        assert_eq!(outcome.code, 130);
        assert!(outcome.out.is_empty());
        assert_eq!(outcome.err.matches("ERR:").count(), 1);
    }
    assert_eq!(cache.records().unwrap(), vec![record]);
    assert_eq!(programs.calls(""), 0);
}
