//! Stand-ins for the programs and the service, so no test reaches a real one.
#![allow(dead_code)]

use async_trait::async_trait;
use axum::{
    Router,
    body::Bytes,
    extract::{OriginalUri, Path as UrlPath, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use cli_command_kit::Mode;
use cli_deps::{CancellationToken, CommandRunner};
use deepgram_transcribe_cli::{Context, entry};
use deepgram_transcription::stream::{Input, Output, StreamRunner};
use std::{
    ffi::{OsStr, OsString},
    future::IntoFuture,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub static SPEECH: &[u8] =
    include_bytes!("../../crates/deepgram-transcription/tests/data/speech-16k-mono.s16le");

/// Two seconds of quiet, speech, and three seconds of quiet, at 16 kHz.
pub fn recording() -> Vec<u8> {
    [vec![0; 64_000], SPEECH.to_vec(), vec![0; 96_000]].concat()
}

/// ffmpeg and ffprobe. The encoder copies the audio piped into it.
pub struct Programs {
    /// What every decode produces: 16 kHz mono PCM.
    pub pcm: Vec<u8>,
    /// What the programs print for -version.
    pub version: &'static str,
    pub missing: bool,
    /// What ffprobe reports, or nothing when it cannot read the file.
    pub probe: Option<&'static str>,
    pub silences: &'static str,
    /// Decoding fails.
    pub broken: bool,
    pub calls: Mutex<Vec<String>>,
}

impl Default for Programs {
    fn default() -> Self {
        Self {
            pcm: recording(),
            version: "7.1.1-1+b1",
            missing: false,
            probe: Some(
                r#"{"streams":[{"duration":"N/A","sample_rate":"16000","channels":2}],"format":{"duration":"7.4"}}"#,
            ),
            silences: "",
            broken: false,
            calls: Mutex::default(),
        }
    }
}

impl Programs {
    pub fn calls(&self, marker: &str) -> usize {
        let calls = self.calls.lock().unwrap();
        calls.iter().filter(|call| call.contains(marker)).count()
    }
}

#[async_trait]
impl CommandRunner for Programs {
    async fn run(
        &self,
        program: &OsStr,
        args: &[String],
        cancel: &CancellationToken,
    ) -> cli_deps::Result<Vec<u8>> {
        if cancel.is_cancelled() {
            return Err(cli_deps::Error::Cancelled);
        }
        let name = program.to_string_lossy().into_owned();
        self.calls
            .lock()
            .unwrap()
            .push(format!("{name} {}", args.join(" ")));
        if self.missing {
            return Err(std::io::Error::from(std::io::ErrorKind::NotFound).into());
        }
        if args == ["-version"] {
            return Ok(format!("{name} version {} Copyright fixture", self.version).into_bytes());
        }
        match name.as_str() {
            "ffprobe" => self
                .probe
                .map(Into::into)
                .ok_or_else(|| std::io::Error::other("unreadable recording").into()),
            _ => Ok(self.silences.into()),
        }
    }
}

#[async_trait]
impl StreamRunner for Programs {
    async fn run(
        &self,
        program: &OsStr,
        args: &[OsString],
        stdin: Option<Input>,
        stdout: Option<Output>,
        _: &CancellationToken,
    ) -> cli_deps::Result<()> {
        let args: Vec<_> = args.iter().map(|arg| arg.to_str().unwrap()).collect();
        self.calls.lock().unwrap().push(format!(
            "{} {}",
            program.to_string_lossy(),
            args.join(" ")
        ));
        if let Some(mut stdin) = stdin {
            let mut pcm = vec![];
            stdin.read_to_end(&mut pcm).await?;
            std::fs::write(args.last().unwrap(), pcm)?;
            return Ok(());
        }
        if self.broken {
            return Err(std::io::Error::other("cannot decode").into());
        }
        let mut stdout = stdout.unwrap();
        stdout.write_all(&self.pcm).await?;
        stdout.shutdown().await?;
        Ok(())
    }
}

/// A context isolated below `root`, with no API key.
pub fn context(root: &Path, programs: &Arc<Programs>) -> Context {
    let temporary = root.join("prepared");
    std::fs::create_dir_all(&temporary).unwrap();
    std::fs::create_dir_all(root.join("empty-path")).unwrap();
    Context {
        default_cache: root.join("cache"),
        managed_bin: root.join("bin"),
        temporary_audio: temporary,
        endpoint: "http://127.0.0.1:1".into(),
        api_key: String::new(),
        search_path: Some(root.join("empty-path").into()),
        runner: programs.clone(),
        stream: programs.clone(),
        now: "2026-07-14T11:00:00-07:00[America/Los_Angeles]"
            .parse()
            .unwrap(),
    }
}

pub struct Run {
    pub code: u8,
    pub out: String,
    pub err: String,
}

pub async fn run(context: &Context, args: &[&str], mode: Mode, cancel: &CancellationToken) -> Run {
    let mut out = vec![];
    let mut err = vec![];
    let code = entry(
        std::iter::once("deepgram-transcribe")
            .chain(args.iter().copied())
            .map(Into::into),
        || Ok(context.clone()),
        &mut out,
        &mut err,
        mode,
        cancel,
    )
    .await;
    Run {
        code,
        out: String::from_utf8(out).unwrap(),
        err: String::from_utf8(err).unwrap(),
    }
}

pub async fn agent(context: &Context, args: &[&str]) -> Run {
    run(context, args, Mode::Agent, &CancellationToken::new()).await
}

pub async fn human(context: &Context, args: &[&str]) -> Run {
    run(context, args, Mode::Human, &CancellationToken::new()).await
}

/// What the service was sent.
pub struct Request {
    pub uri: String,
    pub content_type: String,
    pub audio: Vec<u8>,
}

/// A local service. The model selects its answer: `http<status>` fails, `slow`
/// hangs, `garbage` is not JSON, and everything else is transcribed.
pub struct Server {
    pub origin: String,
    pub seen: Seen,
    task: tokio::task::JoinHandle<std::io::Result<()>>,
}

pub type Seen = Arc<Mutex<Vec<Request>>>;

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Server {
    pub async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let seen = Seen::default();
        let router = Router::new()
            .route("/v1/listen", post(listen))
            .route(
                "/v1/projects",
                get(|| async { r#"{"projects":[{"project_id":"project"}]}"# }),
            )
            .route(
                "/v1/projects/project/requests/{id}",
                get(|UrlPath(id): UrlPath<String>| async move {
                    if id == "pending" {
                        "null"
                    } else {
                        r#"{"response":{"details":{"usd":0.1234}}}"#
                    }
                }),
            )
            .layer(axum::extract::DefaultBodyLimit::disable())
            .with_state(seen.clone());
        Self {
            origin,
            seen,
            task: tokio::spawn(axum::serve(listener, router).into_future()),
        }
    }

    pub fn requests(&self) -> usize {
        self.seen.lock().unwrap().len()
    }

    /// The decoded query parameters of a request.
    pub fn query(&self, index: usize) -> Vec<(String, String)> {
        let uri = self.seen.lock().unwrap()[index].uri.clone();
        let url = url::Url::parse(&format!("http://service.test{uri}")).unwrap();
        url.query_pairs().into_owned().collect()
    }

    pub fn audio(&self, index: usize) -> Vec<u8> {
        self.seen.lock().unwrap()[index].audio.clone()
    }
}

async fn listen(
    State(seen): State<Seen>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Bytes,
) -> (StatusCode, String) {
    assert_eq!(headers["authorization"], "Token fixture-key");
    let number = {
        let mut seen = seen.lock().unwrap();
        seen.push(Request {
            uri: uri.to_string(),
            content_type: headers["content-type"].to_str().unwrap().into(),
            audio: body.to_vec(),
        });
        seen.len()
    };
    let query = uri.query().unwrap_or_default();
    let has = |part: &str| query.split('&').any(|pair| pair == part);
    let failing = [401, 402, 429, 500]
        .into_iter()
        .find(|status| has(&format!("model=http{status}")));
    if let Some(status) = failing {
        let status = StatusCode::from_u16(status).unwrap();
        return (status, "{\n \"err_msg\": \"refused\"\n}".into());
    }
    if has("model=garbage") {
        return (StatusCode::OK, "{".into());
    }
    if has("model=slow") {
        tokio::time::sleep(Duration::from_secs(20)).await;
    }
    let mut response = serde_json::json!({
        "metadata": {"request_id": format!("request-{number}"), "duration": 600, "future": {"kept": true}},
        "results": {
            "channels": [{"alternatives": [{"transcript": "Remote speech", "words": [
                {"word": "remote", "punctuated_word": "Remote", "start": 0.4, "end": 0.9, "confidence": 0.9},
            ]}]}],
            "utterances": [{"start": 0.4, "end": 0.9, "confidence": 0.8, "transcript": "Remote speech"}]
        }
    });
    if query.contains("diarize_model=") {
        response["results"]["utterances"][0]["speaker"] = 0.into();
        response["results"]["channels"][0]["alternatives"][0]["words"][0]["speaker"] = 0.into();
    }
    if !has("language=unreported") {
        response["metadata"]["channels"] = 1.into();
    }
    (StatusCode::OK, response.to_string())
}
