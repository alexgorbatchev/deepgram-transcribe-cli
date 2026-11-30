#![cfg(unix)]
//! Exercises the real process runner with shell fixtures.

use cli_deps::{CancellationToken, Error};
use deepgram_transcription::stream::{Input, Output, ProcessStream, StreamRunner};
use std::{ffi::OsString, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn shell(
    script: &str,
    stdin: Option<Input>,
    stdout: Option<Output>,
    cancel: &CancellationToken,
) -> cli_deps::Result<()> {
    let args = ["-c".into(), OsString::from(script)];
    let runner = ProcessStream::default();
    let run = runner.run("/bin/sh".as_ref(), &args, stdin, stdout, cancel);
    tokio::time::timeout(Duration::from_secs(20), run)
        .await
        .expect("the program must not hang")
}

#[tokio::test]
async fn input_and_output_are_piped_through_the_program() {
    let data: Vec<u8> = (0..300_000_u32).map(|byte| byte as u8).collect();
    let (mut feed, input) = tokio::io::duplex(1000);
    let (output, mut collect) = tokio::io::duplex(1000);
    let cancel = CancellationToken::new();
    let expected = data.clone();
    let (run, (), collected) = tokio::join!(
        shell(
            "cat",
            Some(Box::new(input)),
            Some(Box::new(output)),
            &cancel
        ),
        async move {
            feed.write_all(&data).await.unwrap();
            drop(feed);
        },
        async move {
            let mut collected = vec![];
            collect.read_to_end(&mut collected).await.unwrap();
            collected
        }
    );
    run.unwrap();
    assert_eq!(collected, expected);
}

#[tokio::test]
async fn failures_carry_diagnostics_and_programs_that_stop_reading_do_not_hang() {
    let cancel = CancellationToken::new();
    let error = shell("echo broken input >&2; exit 3", None, None, &cancel)
        .await
        .unwrap_err();
    assert!(matches!(&error, Error::Command { stderr, .. } if stderr == "broken input"));

    // The writer stays open, so only the program's exit can end the run.
    let (_open, input) = tokio::io::duplex(16);
    let input: Input = Box::new(input);
    shell("exit 0", Some(input), None, &cancel).await.unwrap();

    // A reader that goes away ends a program that writes without end.
    let (output, reader) = tokio::io::duplex(16);
    drop(reader);
    let output: Output = Box::new(output);
    assert!(
        shell(
            "while :; do echo more || exit 1; done",
            None,
            Some(output),
            &cancel
        )
        .await
        .is_err()
    );

    // A flood of diagnostics is kept to its end.
    let flood = "i=0; while [ $i -lt 6000 ]; do echo 'a long line of diagnostics for the test' >&2; i=$((i+1)); done; echo last >&2; exit 1";
    let error = shell(flood, None, None, &cancel).await.unwrap_err();
    assert!(matches!(&error, Error::Command { stderr, .. } if stderr == "last"));

    let missing = ProcessStream {
        path: Some("/nonexistent".into()),
    };
    let outcome = missing
        .run("absent-program".as_ref(), &[], None, None, &cancel)
        .await;
    assert!(matches!(outcome, Err(Error::Io(_))));
}

#[tokio::test]
async fn cancellation_kills_the_program() {
    let directory = tempfile::tempdir().unwrap();
    let pid = directory.path().join("pid");
    let cancel = CancellationToken::new();
    let script = format!("echo $$ > {}; exec sleep 60", pid.display());
    let (outcome, process) = tokio::join!(shell(&script, None, None, &cancel), async {
        loop {
            match std::fs::read_to_string(&pid) {
                Ok(text) if text.ends_with('\n') => break text.trim().to_owned(),
                _ => tokio::time::sleep(Duration::from_millis(5)).await,
            }
        }
        .also(|| cancel.cancel())
    });
    assert!(matches!(outcome, Err(Error::Cancelled)));
    let alive = std::process::Command::new("kill")
        .args(["-0", &process])
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(!alive.success(), "the program is still running");

    let outcome = shell("exit 0", None, None, &cancel).await;
    assert!(matches!(outcome, Err(Error::Cancelled)));
}

trait Also: Sized {
    fn also(self, then: impl FnOnce()) -> Self {
        then();
        self
    }
}
impl<T> Also for T {}
