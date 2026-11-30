use cli_command_kit::{
    HelpOptions, Mode, TreeOptions,
    clap::{
        Arg, ArgAction, Command,
        builder::{BoolishValueParser, OsStringValueParser, TypedValueParser},
        error::{ContextKind, ContextValue, ErrorKind},
        value_parser,
    },
};
use deepgram_transcription::{
    DEFAULT_PADDING,
    audio::{DEFAULT_SILENCE_DURATION, DEFAULT_SILENCE_THRESHOLD, TrimMode},
    vad,
};
use std::path::PathBuf;

pub const NAME: &str = "deepgram-transcribe";

pub fn help_options() -> HelpOptions {
    let width = cli_command_kit::terminal_width();
    HelpOptions {
        disable_completion: true,
        skill: Some(
            cli_command_kit::SkillSource::new("alexgorbatchev/deepgram-transcribe-cli", "main")
                .expect("the fixed skill source names a GitHub repository"),
        ),
        tree: TreeOptions {
            terminal_width: Some(if width == 0 { 100 } else { width }),
            hide_generated_commands: true,
            ..Default::default()
        },
        ..Default::default()
    }
}

fn boolean(name: &'static str, help: &'static str) -> Arg {
    Arg::new(name)
        .long(name)
        .action(ArgAction::Set)
        .num_args(0..=1)
        .require_equals(true)
        .default_missing_value("true")
        .default_value("false")
        .value_parser(BoolishValueParser::new())
        .help(help)
}

/// A flag that takes the next argument as its value, even one that starts with a
/// hyphen.
fn value(name: &'static str, help: &'static str) -> Arg {
    Arg::new(name)
        .long(name)
        .allow_hyphen_values(true)
        .help(help)
}

fn text(name: &'static str, default: &'static str, help: &'static str) -> Arg {
    value(name, help).default_value(default)
}

/// A path flag where an empty value means the flag was not given.
fn path(name: &'static str, help: &'static str) -> Arg {
    value(name, help).value_parser(OsStringValueParser::new().map(PathBuf::from))
}

fn number(name: &'static str, default: f64, help: &'static str) -> Arg {
    value(name, help)
        .value_parser(value_parser!(f64))
        .default_value(default.to_string())
}

fn create() -> Command {
    Command::new("create")
        .about("Transcribe an audio file to Markdown or JSON")
        .long_about(
            "Transcribe the speech in an audio file to Markdown or JSON, labelled by speaker.

The transcript is written to stdout unless --output names a file, so it can be
redirected:

  deepgram-transcribe transcript create interview.m4a > interview.md
  deepgram-transcribe transcript create interview.m4a -t Envoy -o notes.md
  deepgram-transcribe transcript create interview.m4a --format json > interview.json

Before upload, the parts of the recording without speech are cut out, which
lowers the cost. Every time in the transcript is still on the original
recording's timeline. A recording in which no speech is found is not uploaded
at all: the transcript is empty and nothing is billed.",
        )
        .arg(
            Arg::new("audio-file")
                .value_name("audio-file")
                .required(true)
                .value_parser(value_parser!(PathBuf))
                .help("Audio to transcribe: mp3, m4a, mp4, wav, flac, ogg or aac"),
        )
        .arg(
            value(
                "term",
                "Additional keyterm to boost recognition, such as a company or person name (repeatable or comma-separated)",
            )
            .short('t')
            .action(ArgAction::Append),
        )
        .arg(path("terms-file", "File of additional keyterms, one per line"))
        .arg(text("model", "nova-3", "Transcription model to use").short('m'))
        .arg(text("language", "en", "Language spoken in the audio").short('l'))
        .arg(path("output", "Write the transcript to this file instead of stdout").short('o'))
        .arg(
            boolean(
                "force",
                "Re-transcribe and be billed again, even on a cache hit",
            )
            .short('f'),
        )
        .arg(boolean("no-diarize", "Disable speaker diarization"))
        .arg(boolean(
            "no-tech-terms",
            "Disable the built-in engineering keyterms",
        ))
        .arg(boolean(
            "no-cache",
            "Bypass the response cache, for both reads and writes",
        ))
        .arg(boolean(
            "no-preprocess",
            "Disable ffmpeg preprocessing before upload",
        ))
        .arg(boolean(
            "no-mono",
            "Keep every channel of trimmed audio instead of merging them into one",
        ))
        .arg(text(
            "format",
            "markdown",
            "Transcript format: markdown or json",
        ))
        .arg(text(
            "trim-mode",
            TrimMode::Vad.as_str(),
            "How to find the audio worth uploading: vad (speech model), silence (volume threshold) or none",
        ))
        .arg(number(
            "trim-padding",
            DEFAULT_PADDING,
            "Seconds of audio kept on each side of what trimming keeps",
        ))
        .arg(number(
            "vad-threshold",
            vad::DEFAULT_THRESHOLD,
            "Speech probability, between 0 and 1, at which the vad mode hears speech",
        ))
        .arg(number(
            "vad-min-speech",
            vad::DEFAULT_MIN_SPEECH,
            "Shortest speech, in seconds, that the vad mode keeps",
        ))
        .arg(number(
            "vad-min-silence",
            vad::DEFAULT_MIN_SILENCE,
            "Shortest pause, in seconds, that the vad mode cuts",
        ))
        .arg(text(
            "silence-threshold",
            DEFAULT_SILENCE_THRESHOLD,
            "Volume below which the silence mode counts audio as silent",
        ))
        .arg(text(
            "silence-duration",
            DEFAULT_SILENCE_DURATION,
            "Shortest silence, in seconds, that the silence mode cuts",
        ))
}

fn completion(mode: Mode) -> Command {
    // Human help lists the commands a reader looks for; agent help is complete.
    let completion = Command::new("completion")
        .about("Generate the autocompletion script for the specified shell")
        .hide(mode == Mode::Human);
    [
        ("bash", "Generate the autocompletion script for bash"),
        ("zsh", "Generate the autocompletion script for zsh"),
        ("fish", "Generate the autocompletion script for fish"),
        (
            "powershell",
            "Generate the autocompletion script for powershell",
        ),
    ]
    .into_iter()
    .fold(completion, |command, (shell, about)| {
        command.subcommand(Command::new(shell).about(about).arg(boolean(
            "no-descriptions",
            "Disable completion descriptions",
        )))
    })
}

pub fn command(mode: Mode) -> Command {
    let root = Command::new(NAME)
        .about("Transcribe speech in an audio file to Markdown")
        .long_about(
            "deepgram-transcribe turns any audio containing speech into a readable Markdown
transcript, labelled with who is speaking and when they spoke.

Responses are cached locally and reused on repeated requests. Use --force for a
fresh transcription, which may be billed again. Job commands report request costs.",
        )
        .args_override_self(true)
        .arg(path("cache-dir", "Directory for the local response cache").global(true))
        .arg(
            text(
                "api-key",
                "",
                "Deepgram API key (defaults to the DEEPGRAM_API_KEY environment variable)",
            )
            .hide_default_value(true)
            .global(true),
        )
        .arg(
            Arg::new("version")
                .long("version")
                .short('v')
                .action(ArgAction::SetTrue)
                .help("Print the version"),
        )
        .subcommand(
            Command::new("transcript")
                .about("Create transcripts from audio")
                .subcommand(create()),
        )
        .subcommand(
            Command::new("job")
                .about("Review past transcriptions and what they cost")
                .subcommand(
                    Command::new("list")
                        .about("List past transcriptions and total spending")
                        .arg(
                            value(
                                "limit",
                                "Show only this many of the most recent transcriptions",
                            )
                            .default_value("0")
                            .value_parser(value_parser!(i64)),
                        ),
                )
                .subcommand(
                    Command::new("inspect")
                        .about("Show the details and cost of one past transcription")
                        .arg(
                            Arg::new("target")
                                .value_name("audio-file|request-id")
                                .required(true)
                                .help("An audio file, matched by its contents, or a request ID from `job list`"),
                        ),
                ),
        )
        .subcommand(
            Command::new("cache")
                .about("Manage the local response cache")
                .subcommand(
                    Command::new("status")
                        .about("Show the cache location and how many responses are stored"),
                )
                .subcommand(
                    Command::new("clear").about("Delete all cached responses and job history"),
                ),
        )
        .subcommand(
            Command::new("dependency")
                .about("Manage required external programs")
                .subcommand(
                    Command::new("list").about("List required programs and their status"),
                )
                .subcommand(
                    Command::new("install").about("Install missing or outdated programs"),
                )
                .subcommand(
                    Command::new("update")
                        .about("Update required programs to their latest versions"),
                ),
        )
        .subcommand(completion(mode));
    cli_command_kit::setup(root, mode, &help_options()).expect("unique skill command")
}

/// Why the arguments were rejected, worded so that programs which look for an
/// unknown flag or command recognize it.
pub fn describe(error: &cli_command_kit::clap::Error) -> String {
    let context = |kind| match error.get(kind) {
        Some(ContextValue::String(value)) => Some(value.as_str()),
        _ => None,
    };
    match error.kind() {
        ErrorKind::UnknownArgument => match context(ContextKind::InvalidArg) {
            Some(flag) if flag.starts_with("--") => format!("unknown flag: {flag}"),
            Some(flag) if flag.starts_with('-') => format!("unknown shorthand flag: {flag}"),
            Some(value) => format!("unexpected argument {value:?}"),
            None => "unexpected argument".into(),
        },
        ErrorKind::InvalidSubcommand => format!(
            "unknown command {:?}",
            context(ContextKind::InvalidSubcommand).unwrap_or_default()
        ),
        _ => {
            let rendered = error.to_string();
            let message = rendered
                .split("\n\n")
                .next()
                .unwrap_or_default()
                .trim_start_matches("error: ");
            message.split_whitespace().collect::<Vec<_>>().join(" ")
        }
    }
}
