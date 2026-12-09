//! Persistent headless Godot script worker communicating over line-delimited stdio.

use super::{OutputPolicy, ScriptOptions, script_command};
use anyhow::{Context, Result, ensure};
use std::{
    io::{self, BufRead, BufReader, Write},
    path::Path,
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};

/// Request parameters for a single turn against a [`ScriptWorker`].
#[derive(Clone, Debug)]
pub struct WorkerRequest<'a> {
    /// Command line written to the worker's stdin (a trailing newline is added if omitted).
    pub stdin_line: &'a str,
    /// Prefix marking the end of a response (e.g. `"RESULT:"`).
    pub result_prefix: &'a str,
    /// Expected suffix after `result_prefix` on success (e.g. `"ok"`).
    pub ok_status: &'a str,
    /// Maximum wall-clock duration to wait for the result line.
    pub timeout: Duration,
    /// Human-readable label for logs and error messages.
    pub label: &'a str,
    /// Policy checked against all output emitted before the result line.
    pub output_policy: OutputPolicy<'a>,
}

/// Long-lived subprocess (typically headless Godot) with merged stdout/stderr so
/// engine diagnostics remain strictly ordered before completion sentinels.
#[derive(Debug)]
pub struct ScriptWorker {
    child: Child,
    input: ChildStdin,
    output: Receiver<io::Result<Vec<u8>>>,
}

impl ScriptWorker {
    /// Spawn a persistent headless Godot script worker.
    pub fn start(
        project: &Path,
        executable: &Path,
        script: &str,
        options: &ScriptOptions<'_>,
        label: &str,
    ) -> Result<Self> {
        let command = script_command(project, executable, script, options);
        Self::start_command(command, label)
    }

    /// Spawn a worker from an arbitrary preconfigured [`Command`].
    pub fn start_command(mut command: Command, label: &str) -> Result<Self> {
        // A single pipe keeps diagnostics on stderr ordered before the stdout sentinel.
        let (reader, writer) = io::pipe().with_context(|| format!("create pipe for {label}"))?;
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::from(writer.try_clone()?))
            .stderr(Stdio::from(writer))
            .spawn()
            .with_context(|| format!("start {label}"))?;
        let input = child.stdin.take().expect("worker stdin is piped");
        let (sender, output) = mpsc::channel();
        thread::spawn(move || {
            let mut reader = BufReader::new(reader);
            loop {
                let mut line = Vec::new();
                match reader.read_until(b'\n', &mut line) {
                    Ok(0) => break,
                    Ok(_) => {
                        if sender.send(Ok(line)).is_err() {
                            break;
                        }
                    }
                    Err(error) => {
                        let _ = sender.send(Err(error));
                        break;
                    }
                }
            }
        });
        Ok(Self {
            child,
            input,
            output,
        })
    }

    /// Return true once the worker process has terminated.
    pub fn has_exited(&mut self) -> io::Result<bool> {
        Ok(self.child.try_wait()?.is_some())
    }

    /// Send one line to the worker, collect output until `request.result_prefix`,
    /// validate the status and output policy, and return the collected text.
    pub fn run_request(
        &mut self,
        request: &WorkerRequest<'_>,
        mut log: Option<&mut dyn Write>,
    ) -> Result<String> {
        if let Some(log) = log.as_deref_mut() {
            writeln!(log, "===== {} =====", request.label)?;
        }
        let started = Instant::now();
        self.input
            .write_all(request.stdin_line.as_bytes())
            .with_context(|| format!("write request to {}", request.label))?;
        if !request.stdin_line.ends_with('\n') {
            self.input
                .write_all(b"\n")
                .with_context(|| format!("terminate request line for {}", request.label))?;
        }
        self.input
            .flush()
            .with_context(|| format!("flush request to {}", request.label))?;

        let mut collected = Vec::new();
        loop {
            let remaining = request
                .timeout
                .checked_sub(started.elapsed())
                .with_context(|| format!("timed out waiting for {}", request.label))?;
            let bytes = self
                .output
                .recv_timeout(remaining)
                .with_context(|| format!("wait for {}", request.label))??;
            if let Some(log) = log.as_deref_mut() {
                log.write_all(&bytes)?;
            }
            let line = String::from_utf8_lossy(&bytes);
            let trimmed = line.trim_end();
            if let Some(result) = trimmed.strip_prefix(request.result_prefix) {
                if let Some(log) = log.as_deref_mut() {
                    writeln!(log, "elapsed_ms: {}", started.elapsed().as_millis())?;
                    log.flush()?;
                }
                ensure!(
                    result == request.ok_status,
                    "{} failed with status {result:?}",
                    request.label
                );
                let text = String::from_utf8_lossy(&collected).into_owned();
                request
                    .output_policy
                    .ensure_text_success(&text, request.label)?;
                return Ok(text);
            }
            collected.extend(bytes);
        }
    }
}

impl Drop for ScriptWorker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn echo_worker_command() -> Command {
        #[cfg(windows)]
        {
            let mut command = Command::new("cmd");
            command.args([
                "/Q",
                "/C",
                "for /L %i in (1,1,5) do @(set /p line= & echo CONTENT_VALID& echo WORKER_RESULT:ok)",
            ]);
            command
        }
        #[cfg(not(windows))]
        {
            let mut command = Command::new("sh");
            command.args([
                "-c",
                "while IFS= read -r line; do if [ \"$line\" = fail ]; then echo 'ERROR: boom' >&2; echo 'CONTENT_VALID'; echo 'WORKER_RESULT:ok'; else echo 'CONTENT_VALID'; echo 'WORKER_RESULT:ok'; fi; done",
            ]);
            command
        }
    }

    #[test]
    fn worker_exchanges_request_and_validates_marker_and_logs() {
        let mut worker = ScriptWorker::start_command(echo_worker_command(), "test worker").unwrap();
        let mut log = Vec::new();
        let output = worker
            .run_request(
                &WorkerRequest {
                    stdin_line: "import",
                    result_prefix: "WORKER_RESULT:",
                    ok_status: "ok",
                    timeout: Duration::from_secs(5),
                    label: "test turn",
                    output_policy: OutputPolicy {
                        success_marker: Some("CONTENT_VALID"),
                        ..Default::default()
                    },
                },
                Some(&mut log),
            )
            .unwrap();
        assert!(output.contains("CONTENT_VALID"));
        let log_text = String::from_utf8_lossy(&log);
        assert!(log_text.contains("===== test turn ====="));
        assert!(log_text.contains("elapsed_ms:"));
    }
}
