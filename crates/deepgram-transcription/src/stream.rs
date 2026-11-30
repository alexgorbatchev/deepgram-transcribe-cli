//! Runs programs whose audio is piped instead of captured or written to disk.

use async_trait::async_trait;
use cli_deps::{CancellationToken, Error, Result, sanitize_stderr};
use std::{
    ffi::{OsStr, OsString},
    process::Stdio,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub type Input = Box<dyn AsyncRead + Send + Unpin>;
pub type Output = Box<dyn AsyncWrite + Send + Unpin>;

/// Runs a program with its standard input read from `stdin` and its standard
/// output written to `stdout`; without them it reads nothing and its output is
/// discarded. A failure carries the program's diagnostics, and a run stopped by
/// `cancel` returns [`cli_deps::Error::Cancelled`].
#[async_trait]
pub trait StreamRunner: Send + Sync {
    async fn run(
        &self,
        program: &OsStr,
        args: &[OsString],
        stdin: Option<Input>,
        stdout: Option<Output>,
        cancel: &CancellationToken,
    ) -> Result<()>;
}

/// Diagnostics kept from a program that writes without end.
const MAX_DIAGNOSTICS: usize = 64 * 1024;

/// Runs real child processes in their own process group, so Ctrl-C reaches them
/// only as cancellation. Cancelling, or dropping the run, kills the child.
#[derive(Clone, Debug, Default)]
pub struct ProcessStream {
    /// PATH used to resolve command names; `None` inherits the environment's.
    pub path: Option<OsString>,
}

#[async_trait]
impl StreamRunner for ProcessStream {
    async fn run(
        &self,
        program: &OsStr,
        args: &[OsString],
        stdin: Option<Input>,
        stdout: Option<Output>,
        cancel: &CancellationToken,
    ) -> Result<()> {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let pipe = |wanted| {
            if wanted {
                Stdio::piped()
            } else {
                Stdio::null()
            }
        };
        let mut command = tokio::process::Command::new(program);
        command
            .args(args)
            .stdin(pipe(stdin.is_some()))
            .stdout(pipe(stdout.is_some()))
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(path) = &self.path {
            command.env("PATH", path);
        }
        #[cfg(unix)]
        command.process_group(0);
        #[cfg(windows)]
        command.creation_flags(CREATE_NEW_PROCESS_GROUP);
        let mut child = command.spawn()?;

        let child_stdin = child.stdin.take();
        let child_stdout = child.stdout.take();
        let child_stderr = child.stderr.take();
        let finished = {
            let feed = async {
                if let (Some(mut source), Some(mut sink)) = (stdin, child_stdin) {
                    // A program that stops reading early reports why itself.
                    let _ = tokio::io::copy(&mut source, &mut sink).await;
                }
                // The program decides when it is done, even after its input ended.
                std::future::pending::<()>().await
            };
            let drain = async {
                if let (Some(mut source), Some(mut sink)) = (child_stdout, stdout) {
                    tokio::io::copy(&mut source, &mut sink).await?;
                    sink.shutdown().await?;
                }
                std::io::Result::Ok(())
            };
            let run = async { tokio::join!(child.wait(), drain, diagnostics(child_stderr)) };
            tokio::select! {
                biased;
                () = cancel.cancelled() => None,
                outcome = run => Some(outcome),
                () = feed => unreachable!("feeding never completes"),
            }
        };
        let Some((status, drained, stderr)) = finished else {
            child.kill().await?;
            return Err(Error::Cancelled);
        };
        let status = status?;
        if !status.success() {
            return Err(Error::Command {
                name: program.to_string_lossy().into_owned(),
                status,
                stderr: sanitize_stderr(&stderr),
            });
        }
        drained?;
        Ok(())
    }
}

#[cfg(windows)]
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

/// Reads a program's diagnostics to the end, keeping the last of them.
async fn diagnostics(stderr: Option<tokio::process::ChildStderr>) -> String {
    let mut kept = Vec::new();
    if let Some(mut stderr) = stderr {
        let mut buffer = [0; 4096];
        while let Ok(count) = stderr.read(&mut buffer).await {
            if count == 0 {
                break;
            }
            kept.extend_from_slice(&buffer[..count]);
            if kept.len() > 2 * MAX_DIAGNOSTICS {
                kept.drain(..kept.len() - MAX_DIAGNOSTICS);
            }
        }
    }
    String::from_utf8_lossy(&kept).into_owned()
}
