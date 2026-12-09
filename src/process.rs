use anyhow::{Context, Result};
use std::{
    env,
    ffi::{OsStr, OsString},
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    time::Instant,
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Program {
    path: PathBuf,
}

impl Program {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl From<&str> for Program {
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

impl From<String> for Program {
    fn from(value: String) -> Self {
        Self::new(value)
    }
}

impl From<PathBuf> for Program {
    fn from(value: PathBuf) -> Self {
        Self::new(value)
    }
}

impl From<&Path> for Program {
    fn from(value: &Path) -> Self {
        Self::new(value)
    }
}

impl From<OsString> for Program {
    fn from(value: OsString) -> Self {
        Self::new(PathBuf::from(value))
    }
}

/// Resolve the active Cargo executable, respecting `CARGO` when invoked under Cargo.
pub fn cargo_program() -> Program {
    cargo_program_with(|name| env::var_os(name))
}

fn cargo_program_with(mut environment: impl FnMut(&str) -> Option<OsString>) -> Program {
    environment("CARGO")
        .filter(|value| !value.is_empty())
        .map(Program::from)
        .unwrap_or_else(|| Program::new("cargo"))
}

/// Run a program with inherited stdio.
pub fn run(program: impl Into<Program>, cwd: &Path, args: &[String]) -> Result<()> {
    let program = program.into();
    let status = Command::new(program.path())
        .args(args)
        .current_dir(cwd)
        .status()
        .with_context(|| format!("failed to start {}", program.path().display()))?;

    if status.success() {
        Ok(())
    } else {
        anyhow::bail!(
            "{} {} failed with status {}",
            program.path().display(),
            args.join(" "),
            status
        )
    }
}

/// Validate an exit status while retaining both output streams in diagnostics.
pub fn ensure_success(output: &Output, label: &str) -> Result<()> {
    if output.status.success() {
        return Ok(());
    }
    anyhow::bail!(
        "{label} failed with {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// Run a program and capture stdout, including stderr in errors.
pub fn capture_stdout(program: impl Into<Program>, cwd: &Path, args: &[&str]) -> Result<String> {
    let program = program.into();
    let output = Command::new(program.path())
        .args(args)
        .current_dir(cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .with_context(|| format!("failed to start {}", program.path().display()))?;

    ensure_success(
        &output,
        &format!("{} {}", program.path().display(), args.join(" ")),
    )?;

    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Run a command, write a timestamped section and both output streams to `log`,
/// and return the captured `Output` for caller-specific validation.
pub fn capture_logged(command: &mut Command, label: &str, log: &mut impl Write) -> Result<Output> {
    writeln!(log, "===== {label} =====")?;
    let started = Instant::now();
    let output = command.output().with_context(|| format!("run {label}"))?;
    writeln!(log, "elapsed_ms: {}", started.elapsed().as_millis())?;
    log.write_all(&output.stdout)?;
    log.write_all(&output.stderr)?;
    log.flush()?;
    Ok(output)
}

/// Convenience wrapper for `cargo <args...>` in `cwd`, respecting `CARGO`.
pub fn run_cargo(cwd: &Path, args: &[&str]) -> Result<()> {
    let args = args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>();
    run(cargo_program(), cwd, &args)
}

pub fn string_args<const N: usize>(args: [&str; N]) -> Vec<String> {
    args.into_iter().map(String::from).collect()
}

pub fn push_os_arg(args: &mut Vec<String>, value: impl AsRef<OsStr>) {
    args.push(value.as_ref().to_string_lossy().into_owned());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stores_program_path() {
        let program = Program::new("godot");
        assert_eq!(program.path(), Path::new("godot"));
    }

    #[test]
    fn accepts_pathbuf_as_program() {
        let program: Program = PathBuf::from("cargo").into();
        assert_eq!(program.path(), Path::new("cargo"));
    }

    #[test]
    fn cargo_program_prefers_nonempty_env_override() {
        assert_eq!(
            cargo_program_with(|_| Some(OsString::from("/custom/cargo"))).path(),
            Path::new("/custom/cargo")
        );
        assert_eq!(
            cargo_program_with(|_| Some(OsString::new())).path(),
            Path::new("cargo")
        );
        assert_eq!(cargo_program_with(|_| None).path(), Path::new("cargo"));
    }
}
