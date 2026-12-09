//! Headless script command construction and execution.

use super::OutputPolicy;
use crate::process;
use anyhow::{Context, Result};
use std::{io::Write, path::Path, process::Command};

#[derive(Clone, Debug, Default)]
pub struct ScriptOptions<'a> {
    pub user_args: &'a [&'a str],
    pub editor: bool,
    /// Frame limit for scripts that complete synchronously. Leave unset for
    /// asynchronous scripts; one frame is not a wall-clock timeout.
    pub quit_after: Option<u32>,
    pub output: OutputPolicy<'a>,
}

/// Construct a command so callers can choose their own logging or supervision.
pub fn script_command(
    project: &Path,
    executable: &Path,
    script: &str,
    options: &ScriptOptions<'_>,
) -> Command {
    let mut command = Command::new(executable);
    command.args(["--headless", "--path"]).arg(project);
    if options.editor {
        command.arg("--editor");
    }
    if let Some(frames) = options.quit_after {
        command.arg("--quit-after").arg(frames.to_string());
    }
    command.args(["--script", script]);
    if !options.user_args.is_empty() {
        command.arg("--").args(options.user_args);
    }
    command
}

pub fn run_script(
    project: &Path,
    executable: &Path,
    script: &str,
    label: &str,
    options: &ScriptOptions<'_>,
) -> Result<()> {
    let output = script_command(project, executable, script, options)
        .output()
        .with_context(|| format!("run Godot script {script}"))?;
    options.output.ensure_success(&output, label)
}

/// Run a headless Godot script, teeing a timed section and both output streams to `log`.
pub fn run_script_logged(
    project: &Path,
    executable: &Path,
    script: &str,
    label: &str,
    options: &ScriptOptions<'_>,
    log: &mut impl Write,
) -> Result<()> {
    let mut command = script_command(project, executable, script, options);
    let output = process::capture_logged(&mut command, label, log)?;
    options.output.ensure_success(&output, label)
}

/// Construct a headless `--editor --import --quit` command for `project`.
pub fn editor_import_command(project: &Path, executable: &Path) -> Command {
    let mut command = Command::new(executable);
    command
        .args(["--headless", "--editor", "--path"])
        .arg(project)
        .args(["--import", "--quit"]);
    command
}

/// Run a headless editor import pass and validate output with `policy`.
pub fn run_editor_import(
    project: &Path,
    executable: &Path,
    label: &str,
    policy: &OutputPolicy<'_>,
) -> Result<()> {
    let output = editor_import_command(project, executable)
        .output()
        .with_context(|| format!("run {label}"))?;
    policy.ensure_success(&output, label)
}

/// Run a headless editor import pass, writing timed output to `log` and validating with `policy`.
pub fn run_editor_import_logged(
    project: &Path,
    executable: &Path,
    label: &str,
    policy: &OutputPolicy<'_>,
    log: &mut impl Write,
) -> Result<()> {
    let mut command = editor_import_command(project, executable);
    let output = process::capture_logged(&mut command, label, log)?;
    policy.ensure_success(&output, label)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_options_preserve_engine_and_user_argument_boundaries() {
        let options = ScriptOptions {
            user_args: &["--fixture"],
            quit_after: Some(1),
            editor: true,
            ..Default::default()
        };
        let command = script_command(
            Path::new("project with spaces"),
            Path::new("godot"),
            "res://fixture.gd",
            &options,
        );
        let args: Vec<_> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            [
                "--headless",
                "--path",
                "project with spaces",
                "--editor",
                "--quit-after",
                "1",
                "--script",
                "res://fixture.gd",
                "--",
                "--fixture"
            ]
        );
        let command = script_command(
            Path::new("project"),
            Path::new("godot"),
            "res://fixture.gd",
            &ScriptOptions::default(),
        );
        assert!(
            !command
                .get_args()
                .any(|arg| arg == "--" || arg == "--quit-after")
        );
    }

    #[test]
    fn editor_import_command_uses_headless_editor_import_quit() {
        let command = editor_import_command(Path::new("godot"), Path::new("godot4"));
        let args: Vec<_> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            [
                "--headless",
                "--editor",
                "--path",
                "godot",
                "--import",
                "--quit"
            ]
        );
    }
}
