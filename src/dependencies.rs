use crate::{Context, Error, output::Printer};
use cli_command_kit::clap::ArgMatches;
use cli_deps::{
    CancellationToken, Config, Dependency, DependencyReport, Manager, PackageInstaller,
};
use regex::Regex;
use std::sync::{Arc, LazyLock};

pub const FFMPEG: &str = "ffmpeg";
pub const FFPROBE: &str = "ffprobe";

/// The version token of the first line ffmpeg and ffprobe print for -version.
static BANNER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\S+ version (\S+)").expect("valid pattern"));
/// A release number at the start of a token: "7.1.1", Debian's "7.1.1-1+b1", the
/// release-branch builds' "n9.0.2-47-gb204e94e90-20261106" and "7.0-static".
static RELEASE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^n?(\d+\.\d+(?:\.\d+)?)(?:[^\d.]|$)").expect("valid pattern"));
/// Master-branch builds, which carry no release number: "N-118000-g5f1c9a2e7b",
/// "git-2020-08-31-4a0bd1b" and "2024-01-21-git-ef4d8b5b09-full_build".
static DEVELOPMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:N-\d+-g[0-9a-f]+|git-\S+|\d{4}-\d{2}-\d{2}-git-\S+)").expect("valid pattern")
});

/// Reads the version from the -version banner of ffmpeg or ffprobe: a release
/// number, the token of a development build, or nothing when the banner is
/// unrecognizable.
pub fn parse_version(_: &str, output: &str) -> String {
    let line = output.trim().lines().next().unwrap_or_default();
    let Some(token) = BANNER.captures(line).map(|banner| banner[1].to_owned()) else {
        return String::new();
    };
    if let Some(release) = RELEASE.captures(&token) {
        release[1].to_owned()
    } else if DEVELOPMENT.is_match(&token) {
        token
    } else {
        String::new()
    }
}

pub fn manager(context: &Context) -> Result<Manager, Error> {
    let installer = Arc::new(PackageInstaller {
        package: FFMPEG.into(),
        runner: context.runner.clone(),
    });
    let dependencies = [FFMPEG, FFPROBE]
        .into_iter()
        .map(|name| {
            let mut dependency = Dependency::new(name, "4.4");
            dependency.version_args = vec!["-version".into()];
            dependency.install_url = "https://ffmpeg.org/download.html".into();
            dependency.parse_version = Some(Arc::new(parse_version));
            dependency.installer = Some(installer.clone());
            dependency
        })
        .collect();
    Ok(Manager::new(Config {
        app_name: crate::args::NAME.into(),
        dependencies,
        runner: Some(context.runner.clone()),
        bin_dir: Some(context.managed_bin.clone()),
        search_path: context.search_path.clone(),
        ..Default::default()
    })?)
}

fn status(report: &DependencyReport) -> &'static str {
    if report.satisfied {
        "ok"
    } else if !report.installed {
        "not installed"
    } else if report.detected_version.is_empty() {
        "version unknown"
    } else {
        "outdated"
    }
}

pub async fn run(
    args: &ArgMatches,
    context: &Context,
    printer: &mut Printer<'_>,
    cancel: &CancellationToken,
) -> Result<(), Error> {
    let manager = manager(context)?;
    let verb = args.subcommand_name().expect("verb");
    if verb == "list" {
        let rows: Vec<_> = manager
            .verify(cancel)
            .await?
            .into_iter()
            .map(|report| {
                let installed = if report.detected_version.is_empty() {
                    "none".into()
                } else {
                    report.detected_version.clone()
                };
                let status = status(&report).into();
                vec![report.name, report.min_version, installed, status]
            })
            .collect();
        printer.table(&["Program", "Needs", "Installed", "Status"], &rows)?;
        return Ok(());
    }

    let (outcome, done, again) = if verb == "install" {
        (
            manager.install_unsatisfied(cancel).await?,
            "Installed",
            "Install",
        )
    } else {
        (manager.update_all(cancel).await?, "Updated", "Update")
    };
    for name in &outcome.completed {
        printer.success(&format!("{done} {name}."))?;
    }
    if !outcome.is_success() {
        let failures: Vec<_> = outcome
            .failures
            .iter()
            .map(|failure| {
                format!(
                    "{}: {} (install manually from https://ffmpeg.org/download.html)",
                    failure.name, failure.error
                )
            })
            .collect();
        return Err(Error::hinted(
            Error::Message(failures.join("; ")),
            format!(
                "{again} it yourself, then run `deepgram-transcribe dependency list` to check."
            ),
        ));
    }
    if outcome.completed.is_empty() {
        printer.success("All required programs are already installed.")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_read_from_distribution_and_development_banners() {
        for (token, expected) in [
            ("7.1.1", "7.1.1"),
            ("7.1.1-1+b1", "7.1.1"),
            ("6.1.1-3ubuntu5", "6.1.1"),
            ("n9.0.2-47-gb204e94e90-20261106", "9.0.2"),
            ("7.0-static", "7.0"),
            ("N-118000-g5f1c9a2e7b", "N-118000-g5f1c9a2e7b"),
            ("git-2020-08-31-4a0bd1b", "git-2020-08-31-4a0bd1b"),
            (
                "2024-01-21-git-ef4d8b5b09-full_build",
                "2024-01-21-git-ef4d8b5b09-full_build",
            ),
            ("custom", ""),
        ] {
            for program in [FFMPEG, FFPROBE] {
                let banner = format!("\n{program} version {token} Copyright (c)\nbuilt with gcc");
                assert_eq!(parse_version(program, &banner), expected);
            }
        }
        assert_eq!(parse_version(FFMPEG, "not a banner"), "");
    }

    #[test]
    fn statuses_describe_each_report() {
        let mut report = DependencyReport {
            name: FFMPEG.into(),
            min_version: "4.4".into(),
            detected_version: String::new(),
            installed: false,
            satisfied: false,
            error: String::new(),
            path: None,
        };
        assert_eq!(status(&report), "not installed");
        report.installed = true;
        assert_eq!(status(&report), "version unknown");
        report.detected_version = "4.0".into();
        assert_eq!(status(&report), "outdated");
        report.satisfied = true;
        assert_eq!(status(&report), "ok");
    }
}
