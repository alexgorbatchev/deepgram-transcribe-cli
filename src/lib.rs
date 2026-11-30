pub mod args;
mod clock;
mod dependencies;
mod history;
mod output;
mod transcript;

use cli_command_kit::{
    Mode,
    clap::{ArgMatches, error::ErrorKind},
};
use cli_deps::{CommandRunner, ProcessRunner};
use deepgram_transcription::{
    cache::Cache,
    service::Service,
    stream::{ProcessStream, StreamRunner},
};
use output::Printer;
use std::{
    ffi::OsString,
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub struct Context {
    pub default_cache: PathBuf,
    pub managed_bin: PathBuf,
    /// Where prepared audio is written before upload.
    pub temporary_audio: PathBuf,
    pub endpoint: String,
    pub api_key: String,
    /// PATH searched for programs; `None` uses the process `PATH`.
    pub search_path: Option<OsString>,
    /// Runs programs whose output is captured.
    pub runner: Arc<dyn CommandRunner>,
    /// Runs programs whose audio is piped.
    pub stream: Arc<dyn StreamRunner>,
    pub now: jiff::ZonedDateTime,
}

impl Context {
    pub fn from_env() -> Result<Self, Error> {
        let managed_bin = cli_deps::managed_bin_dir(args::NAME)?;
        let path = cli_deps::managed_path(&managed_bin, std::env::var_os("PATH").as_deref())?;
        Ok(Self {
            default_cache: Cache::default_directory(),
            managed_bin,
            temporary_audio: std::env::temp_dir(),
            endpoint: "https://api.deepgram.com".into(),
            api_key: std::env::var("DEEPGRAM_API_KEY").unwrap_or_default(),
            search_path: None,
            runner: Arc::new(ProcessRunner {
                path: Some(path.clone()),
                ..Default::default()
            }),
            stream: Arc::new(ProcessStream { path: Some(path) }),
            now: clock::now(),
        })
    }

    fn cache(&self, matches: &ArgMatches) -> Cache {
        Cache::new(given_path(matches, "cache-dir").unwrap_or(&self.default_cache))
    }

    /// The service, or nothing without an API key: reading past work needs none.
    fn service(&self, matches: &ArgMatches) -> Result<Option<Service>, Error> {
        let key = matches
            .get_one::<String>("api-key")
            .filter(|key| !key.is_empty())
            .unwrap_or(&self.api_key);
        if key.is_empty() {
            Ok(None)
        } else {
            Ok(Some(Service::new(&self.endpoint, key)?))
        }
    }
}

/// A path flag's value, unless it was left out or empty.
fn given_path<'a>(matches: &'a ArgMatches, name: &str) -> Option<&'a Path> {
    matches
        .get_one::<PathBuf>(name)
        .map(PathBuf::as_path)
        .filter(|path| !path.as_os_str().is_empty())
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Transcription(#[from] deepgram_transcription::Error),
    #[error(transparent)]
    Dependency(#[from] cli_deps::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Message(String),
    #[error("{context}: {source}")]
    Context {
        context: String,
        #[source]
        source: Box<Error>,
    },
    /// A failure with the action that would resolve it.
    #[error("{source}")]
    Hinted {
        #[source]
        source: Box<Error>,
        hint: String,
    },
}

impl Error {
    fn context(context: impl Into<String>, source: Error) -> Self {
        Self::Context {
            context: context.into(),
            source: Box::new(source),
        }
    }

    fn hinted(source: Error, hint: impl Into<String>) -> Self {
        Self::Hinted {
            source: Box::new(source),
            hint: hint.into(),
        }
    }

    fn is_cancelled(&self) -> bool {
        match self {
            Self::Transcription(deepgram_transcription::Error::Cancelled)
            | Self::Dependency(cli_deps::Error::Cancelled) => true,
            Self::Context { source, .. } | Self::Hinted { source, .. } => source.is_cancelled(),
            _ => false,
        }
    }
}

pub async fn entry(
    argv: impl IntoIterator<Item = OsString>,
    context: impl FnOnce() -> Result<Context, Error>,
    mut out: &mut dyn Write,
    err: &mut dyn Write,
    mode: Mode,
    cancel: &CancellationToken,
) -> u8 {
    let mut command = args::command(mode);
    let matches = match command.clone().try_get_matches_from(argv) {
        Ok(matches) => matches,
        Err(error) => return reject(&error, out, err, mode),
    };
    let result = if matches.get_flag("version") {
        writeln!(out, "{}", env!("CARGO_PKG_VERSION")).map_err(Into::into)
    } else if let Some((name, sub)) = matches.subcommand()
        && sub.subcommand().is_none()
        && matches!(
            name,
            "transcript" | "job" | "cache" | "dependency" | "completion"
        )
    {
        command
            .find_subcommand_mut(name)
            .expect("declared group")
            .write_long_help(&mut out)
            .map_err(Into::into)
    } else if let Some(("completion", sub)) = matches.subcommand() {
        let (shell, options) = sub.subcommand().expect("validated shell");
        if options.get_flag("no-descriptions") {
            strip_descriptions(&mut command);
        }
        let shell: clap_complete::Shell = shell.parse().expect("declared completion shell");
        let mut completion = Vec::new();
        clap_complete::generate(shell, &mut command, args::NAME, &mut completion);
        out.write_all(&completion).map_err(Into::into)
    } else if matches.subcommand_name().is_none() {
        command.write_long_help(&mut out).map_err(Into::into)
    } else {
        match cli_command_kit::write_skill(&command, &matches, &args::help_options(), &mut out) {
            Ok(true) => Ok(()),
            Ok(false) => match context() {
                Ok(context) => {
                    let mut printer = Printer { out, err, mode };
                    run(&matches, &context, &mut printer, cancel).await
                }
                Err(error) => Err(error),
            },
            Err(error) => Err(error.into()),
        }
    };
    let Err(error) = result else {
        return 0;
    };
    let mut printer = Printer { out, err, mode };
    let _ = printer.fail(&error.to_string());
    if let Error::Hinted { hint, .. } = &error {
        let _ = printer.hint(hint);
    }
    if error.is_cancelled() { 130 } else { 1 }
}

/// Answers arguments that select no command: requested help, or what is wrong.
fn reject(
    error: &cli_command_kit::clap::Error,
    out: &mut dyn Write,
    err: &mut dyn Write,
    mode: Mode,
) -> u8 {
    let rendered = cli_command_kit::display_message(&error.to_string());
    if matches!(
        error.kind(),
        ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
    ) {
        return u8::from(write!(out, "{rendered}").is_err());
    }
    // The usage comes first, so the reason is the last thing read.
    if let Some((_, usage)) = rendered.split_once("\n\n") {
        let _ = writeln!(err, "{}\n", usage.trim_end());
    }
    let _ = Printer { out, err, mode }.fail(&args::describe(error));
    1
}

fn strip_descriptions(command: &mut cli_command_kit::clap::Command) {
    *command = command
        .clone()
        .about("")
        .long_about("")
        .mut_args(|arg| arg.help("").long_help(""));
    for child in command.get_subcommands_mut() {
        strip_descriptions(child);
    }
}

async fn run(
    matches: &ArgMatches,
    context: &Context,
    printer: &mut Printer<'_>,
    cancel: &CancellationToken,
) -> Result<(), Error> {
    if cancel.is_cancelled() {
        return Err(deepgram_transcription::Error::Cancelled.into());
    }
    match matches.subcommand().expect("domain command") {
        ("transcript", sub) => {
            let args = sub.subcommand().expect("verb").1;
            transcript::create(matches, args, context, printer, cancel).await
        }
        ("job", sub) => history::run(matches, sub, context, printer, cancel).await,
        ("dependency", sub) => dependencies::run(sub, context, printer, cancel).await,
        (_, sub) => {
            let cache = context.cache(matches);
            let directory = cache.directory().display().to_string();
            if sub.subcommand_name() == Some("clear") {
                printer.success(&format!(
                    "Deleted {} cached response(s) from {directory}.",
                    cache.clear()?
                ))?;
            } else {
                printer.fields(&[
                    ("Directory", directory),
                    ("Cached responses", cache.response_count()?.to_string()),
                ])?;
            }
            Ok(())
        }
    }
}
