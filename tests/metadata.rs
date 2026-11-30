use cli_command_kit::Mode;
use deepgram_transcribe_cli::{args, entry};
use tokio_util::sync::CancellationToken;

/// The file `skill` points agents at. The binary does not carry it.
const SKILL: &str = include_str!("../skills/deepgram-transcribe/SKILL.md");

#[tokio::test]
async fn published_skill_and_every_help_path_match_live_interface_offline() {
    let omissions =
        cli_command_kit::skill_omissions(&args::command(Mode::Agent), &args::help_options(), SKILL);
    assert!(omissions.is_empty(), "{omissions:#?}");
    let mut tree = args::command(Mode::Agent);
    tree.build();
    fn paths(
        command: &cli_command_kit::clap::Command,
        path: Vec<String>,
        all: &mut Vec<Vec<String>>,
    ) {
        all.push(path.clone());
        for child in command.get_subcommands() {
            let mut next = path.clone();
            next.push(child.get_name().into());
            paths(child, next, all);
        }
    }
    let mut all = vec![];
    paths(&tree, vec!["deepgram-transcribe".into()], &mut all);
    for mode in [Mode::Human, Mode::Agent] {
        for mut path in all.clone() {
            if !path.iter().any(|part| part == "help") {
                path.push("--help".into());
            }
            let mut out = vec![];
            let mut err = vec![];
            let code = entry(
                path.into_iter().map(Into::into),
                || panic!("metadata must remain offline"),
                &mut out,
                &mut err,
                mode,
                &CancellationToken::new(),
            )
            .await;
            assert_eq!(code, 0, "{}", String::from_utf8_lossy(&err));
            assert!(err.is_empty());
            if mode == Mode::Agent {
                assert!(
                    String::from_utf8(out)
                        .unwrap()
                        .starts_with("ALERT: Agents must read `AGENT=1 deepgram-transcribe skill`")
                );
            }
        }
        let mut out = vec![];
        assert_eq!(
            entry(
                ["deepgram-transcribe", "skill"].map(Into::into),
                || panic!("skill must remain offline"),
                &mut out,
                &mut vec![],
                mode,
                &CancellationToken::new()
            )
            .await,
            0
        );
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("npx skills add alexgorbatchev/deepgram-transcribe-cli "));
    }
}

#[test]
fn skill_install_help_and_existing_completion_work() {
    let binary = env!("CARGO_BIN_EXE_deepgram-transcribe");
    let install = std::process::Command::new(binary)
        .env("AGENT", "0")
        .args(["skill", "install", "--help"])
        .output()
        .unwrap();
    assert!(
        install.status.success(),
        "{}",
        String::from_utf8_lossy(&install.stderr)
    );
    assert!(String::from_utf8(install.stdout).unwrap().contains("<dir>"));

    let parent = std::path::Path::new(binary).parent().unwrap();
    let collision = std::process::Command::new(binary)
        .env("AGENT", "0")
        .args(["skill", "install"])
        .arg(parent)
        .output()
        .unwrap();
    assert!(!collision.status.success());
    let diagnostics = [collision.stdout, collision.stderr].concat();
    assert!(
        String::from_utf8(diagnostics)
            .unwrap()
            .contains("skill destination already exists")
    );

    let completion = std::process::Command::new(binary)
        .env("AGENT", "0")
        .args(["completion", "bash"])
        .output()
        .unwrap();
    assert!(
        completion.status.success(),
        "{}",
        String::from_utf8_lossy(&completion.stderr)
    );
    assert!(
        String::from_utf8(completion.stdout)
            .unwrap()
            .contains("complete ")
    );
}
