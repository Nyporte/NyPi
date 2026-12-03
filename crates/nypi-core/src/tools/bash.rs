//! `bash`: run a shell command in the working directory with merged stdout/stderr, tail
//! truncation, a full-output spill file, optional timeout, and process-group kill on abort.
//! `run_process` is shared with command tools. What a command writes is kept within bounds
//! (`output_log`), and the command is over when it ends: a process it left running in the
//! background goes on, but its output is read no more (decision D133).

use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::Duration;

use anyhow::Context as _;
use async_trait::async_trait;
use nypi_agent::{Tool, ToolContext, ToolOutput};
use nypi_ai::ToolDefinition;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::output_log::{MAX_SPILL, OutputLog};
use super::truncate::{DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES, format_size, truncate_tail};

pub struct BashTool {
    pub cwd: PathBuf,
    /// The command runs under this (decision D62).
    pub sandbox: crate::sandbox::Sandbox,
}

/// A year: beyond this a timeout is not a limit, and `Duration` cannot hold what a model may send.
const MAX_TIMEOUT_SECONDS: f64 = 365.0 * 86_400.0;

/// After the command ended, how long its output may stay quiet before it is taken as whole, and
/// how long it is read at most (Pi waits for the same quiet, 100 ms). Something it left running
/// may hold the output open for days.
const QUIET: Duration = Duration::from_millis(100);
const DRAIN: Duration = Duration::from_secs(1);

/// How the command ended.
pub(crate) enum Outcome {
    Exited(Option<i32>),
    TimedOut(u64),
    Aborted,
}

#[async_trait]
impl Tool for BashTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "bash".into(),
            description: format!(
                "Execute a bash command in the current working directory. Returns stdout and stderr. Output is truncated to last {DEFAULT_MAX_LINES} lines or {}KB (whichever is hit first). If truncated, full output is saved to a temp file. Optionally provide a timeout in seconds.{}",
                DEFAULT_MAX_BYTES / 1024,
                self.sandbox.note()
            ),
            parameters: json!({
                "type": "object",
                "required": ["command"],
                "properties": {
                    "command": { "type": "string", "description": "Shell command to execute" },
                    "timeout": { "type": "number", "description": "Timeout in seconds (optional, no default timeout)" }
                }
            }),
        }
    }

    async fn execute(&self, args: Value, ctx: ToolContext) -> anyhow::Result<ToolOutput> {
        let command = args["command"].as_str().unwrap_or_default().to_string();
        // A timeout the clock cannot hold (the model can send any number) is no timeout.
        let timeout = args["timeout"].as_f64().filter(|t| *t > 0.0 && *t <= MAX_TIMEOUT_SECONDS);
        let mut cmd = self.sandbox.command("bash");
        cmd.arg("-c").arg(&command).current_dir(&self.cwd);
        let result = run_process(cmd, None, timeout, &ctx).await?;
        let mut output = ToolOutput::text(result.text).with_details(json!({
            "command": command,
            "exitCode": result.exit_code,
            "fullOutputPath": result.full_output_path,
        }));
        output.is_error = result.is_error;
        Ok(output)
    }
}

/// What a finished process produced, formatted for the model.
pub(crate) struct ProcessResult {
    pub text: String,
    pub is_error: bool,
    pub exit_code: Option<i32>,
    pub full_output_path: Option<PathBuf>,
}

/// What a finished process produced, before formatting (Pi's `BashResult`).
pub(crate) struct Captured {
    /// Merged stdout and stderr, the tail kept when it is long.
    pub output: String,
    pub outcome: Outcome,
    pub truncated: bool,
    /// The whole output, when `output` is only its tail.
    pub full_output_path: Option<PathBuf>,
    /// The file at `full_output_path` stops at `MAX_SPILL`.
    full_output_cut: bool,
    /// A process the command left running still held its output when reading stopped.
    left_running: bool,
    /// Lines in the whole output, and how many `output` keeps.
    total_lines: usize,
    kept_lines: usize,
}

impl Captured {
    /// The process's exit code; None when it was killed or cannot tell.
    pub fn exit_code(&self) -> Option<i32> {
        match self.outcome {
            Outcome::Exited(code) => code,
            _ => None,
        }
    }
}

/// Run a prepared command with stdout and stderr merged, tail truncation with a full-output
/// spill file, an optional timeout, and a process-group kill on timeout or `cancel`, or when the
/// future is dropped before the command ended. `stdin` is written and closed; without it stdin is
/// empty. `progress` sees the end of the output so far, twice a second. With `clean`, the output is cleaned first (`clean_output`), spill file included.
pub(crate) async fn capture(
    mut cmd: std::process::Command,
    stdin: Option<String>,
    timeout: Option<f64>,
    cancel: &tokio_util::sync::CancellationToken,
    clean: bool,
    mut progress: impl FnMut(&str),
) -> anyhow::Result<Captured> {
    let (reader, writer) = std::io::pipe().context("Cannot create output pipe")?;
    // Read without a thread: only this end is non-blocking, the command's own is an ordinary pipe.
    let mut reader = tokio::net::unix::pipe::Receiver::from_owned_fd(reader.into())?;
    cmd.stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(writer.try_clone()?)
        .stderr(writer)
        // Own process group, so abort and timeout can kill the whole tree.
        .process_group(0);
    let program = cmd.get_program().to_string_lossy().into_owned();
    let mut child = tokio::process::Command::from(cmd)
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("Cannot start {program}"))?;
    // Declared after the child, so it goes first when this future is dropped: the group is killed
    // while its leader is still there to hold the number.
    let mut group = Group(child.id());
    // Fed beside the reading, and no longer than this call: a process left running may never read
    // what it was given.
    let pipe = child.stdin.take();
    let feeding = async move {
        if let (Some(input), Some(mut pipe)) = (stdin, pipe) {
            let _ = pipe.write_all(input.as_bytes()).await;
        }
    };
    tokio::pin!(feeding);
    let mut fed = false;

    let mut log = OutputLog::new(clean);
    let mut piece = vec![0u8; 64 << 10];
    let mut open = true;

    let deadline = async {
        match timeout {
            Some(seconds) => tokio::time::sleep(Duration::from_secs_f64(seconds)).await,
            None => std::future::pending().await,
        }
    };
    tokio::pin!(deadline);
    let mut ticker = tokio::time::interval(Duration::from_millis(500));
    ticker.tick().await;
    // A quiet command is not reported again on every tick (decision D105): each report is an
    // event the session, the board, and the audit log all carry.
    let mut reported_len = 0usize;
    let outcome = loop {
        tokio::select! {
            status = child.wait() => break Outcome::Exited(status.ok().and_then(|s| s.code())),
            _ = &mut deadline => break Outcome::TimedOut(timeout.unwrap_or_default() as u64),
            _ = cancel.cancelled() => break Outcome::Aborted,
            read = reader.read(&mut piece), if open => match read {
                Ok(0) | Err(_) => open = false,
                Ok(read) => log.push(&piece[..read]),
            },
            _ = &mut feeding, if !fed => fed = true,
            _ = ticker.tick() => {
                if log.len() != reported_len {
                    reported_len = log.len();
                    progress(log.tail());
                }
            }
        }
    };
    if !matches!(outcome, Outcome::Exited(_)) {
        group.kill();
        let _ = child.wait().await;
    }
    // Ended and waited for: its number may be another's from now on, and what it left running on
    // purpose goes on.
    group.let_go();

    let end = tokio::time::Instant::now() + DRAIN;
    while open {
        let quiet = (tokio::time::Instant::now() + QUIET).min(end);
        // The read is tried before the clock, so what is already in the pipe is always taken once.
        match tokio::time::timeout_at(quiet, reader.read(&mut piece)).await {
            Ok(Ok(0)) | Ok(Err(_)) => open = false,
            Ok(Ok(read)) => {
                log.push(&piece[..read]);
                if tokio::time::Instant::now() >= end {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    drop(reader);
    let kept = log.finish();
    Ok(Captured {
        output: kept.text,
        outcome,
        truncated: kept.truncated,
        full_output_path: kept.path,
        full_output_cut: kept.path_cut,
        left_running: open,
        total_lines: kept.total_lines,
        kept_lines: kept.kept_lines,
    })
}

/// The process group of a running command, killed when it is dropped before `let_go`: whoever
/// awaited the command gave up on it, and nothing of it may go on unseen.
struct Group(Option<u32>);

impl Group {
    fn kill(&self) {
        if let Some(pid) = self.0 {
            // The group made by process_group(0), and what bubblewrap gave a session of its own.
            crate::sandbox::kill_group(pid);
        }
    }

    fn let_go(&mut self) {
        self.0 = None;
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Run a prepared command (see `capture`), partial output streamed to `ctx`, and format what it
/// produced for the model.
pub(crate) async fn run_process(
    cmd: std::process::Command,
    stdin: Option<String>,
    timeout: Option<f64>,
    ctx: &ToolContext,
) -> anyhow::Result<ProcessResult> {
    let progress =
        |text: &str| ctx.update(ToolOutput::text(truncate_tail(text, DEFAULT_MAX_LINES, DEFAULT_MAX_BYTES).text));
    let captured = capture(cmd, stdin, timeout, &ctx.cancel, false, progress).await?;
    let mut text = if captured.output.is_empty() { "(no output)".to_string() } else { captured.output.clone() };
    if captured.truncated {
        let total = captured.total_lines;
        // One line longer than the limit shows only its end, as Pi says it.
        let shown = if captured.kept_lines == 1 && captured.output.len() >= DEFAULT_MAX_BYTES {
            format!("Showing last {} of line {total}", format_size(captured.output.len()))
        } else {
            let first = total - captured.kept_lines + 1;
            format!("Showing lines {first}-{total} of {total} ({} limit)", format_size(DEFAULT_MAX_BYTES))
        };
        let whole = match &captured.full_output_path {
            Some(path) if captured.full_output_cut => {
                format!("The first {} of the output: {}", format_size(MAX_SPILL), path.display())
            }
            Some(path) => format!("Full output: {}", path.display()),
            None => "The full output could not be saved".into(),
        };
        text.push_str(&format!("\n\n[{shown}. {whole}]"));
    }
    if captured.left_running {
        text.push_str(
            "\n\n[A process the command left running in the background still held its output, which is read no more: \
             its next write to it fails. To keep such a process going, send its output to a file: cmd > file 2>&1 &]",
        );
    }

    let (is_error, exit_code) = match captured.outcome {
        Outcome::Exited(Some(0)) => (false, Some(0)),
        Outcome::Exited(code) => {
            text.push_str(&format!(
                "\n\nCommand exited with code {}",
                code.map_or("unknown".into(), |c| c.to_string())
            ));
            (true, code)
        }
        Outcome::TimedOut(seconds) => {
            text.push_str(&format!("\n\nCommand timed out after {seconds} seconds"));
            (true, None)
        }
        Outcome::Aborted => {
            text.push_str("\n\nCommand aborted");
            (true, None)
        }
    };
    Ok(ProcessResult { text, is_error, exit_code, full_output_path: captured.full_output_path })
}

/// Output as Pi stores the user's own commands (`bash-executor.ts`): terminal escape sequences
/// stripped, binary control characters dropped, and carriage returns removed.
pub(crate) fn clean_output(text: &str) -> String {
    static ESCAPES: OnceLock<regex::Regex> = OnceLock::new();
    // Pi's `ansiRegex` (from ansi-regex): OSC sequences up to their terminator, and CSI and
    // related sequences with their parameters and final byte.
    let escapes = ESCAPES.get_or_init(|| {
        let st = r"(?:\x07|\x1B\\|\x{9C})";
        let csi = r"(?:(?:\x1B\[|\x{9B})[<=>]|[\x1B\x{9B}][\[\]()#;?]*)(?:\d{1,4}(?:[;:]\d{0,4})*)?";
        let fin = r"[\dA-PR-TZcf-nq-uy=><~]";
        regex::Regex::new(&format!(r"(?:\x1B\][\s\S]*?{st})|{csi}{fin}")).expect("escape pattern compiles")
    });
    let text = if text.contains(['\x1B', '\u{9B}']) { escapes.replace_all(text, "") } else { text.into() };
    text.chars()
        .filter(|c| !matches!(c, '\x00'..='\x08' | '\x0B' | '\x0C' | '\x0D'..='\x1F' | '\u{FFF9}'..='\u{FFFB}'))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_command_output_is_cleaned_as_pi_cleans_it() {
        let raw = "\x1B[1;31merror\x1B[0m: bad\r\n\x1B]0;title\x07done\x01\x02\tok\n\u{FFFA}end";
        assert_eq!(clean_output(raw), "error: bad\ndone\tok\nend");
        assert_eq!(clean_output("plain text\n"), "plain text\n");
    }

    #[tokio::test]
    async fn a_quiet_command_reports_progress_only_when_its_output_grows() {
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", "sleep 1.2; echo done; sleep 0.8"]);
        let cancel = tokio_util::sync::CancellationToken::new();
        let mut reports: Vec<String> = Vec::new();
        let captured = capture(cmd, None, None, &cancel, false, |text| reports.push(text.to_string())).await.unwrap();
        assert!(matches!(captured.outcome, Outcome::Exited(Some(0))));
        assert_eq!(captured.output, "done");
        // Four ticks pass in two seconds; the two before the output and the one after it are silent.
        assert!(reports.iter().all(|text| !text.is_empty()), "no empty snapshot: {reports:?}");
        assert!(reports.windows(2).all(|pair| pair[0] != pair[1]), "no repeated snapshot: {reports:?}");
        assert_eq!(reports, ["done\n"], "one report, when the output grew");
    }
    fn alive(pid: i32) -> bool {
        // SAFETY: signal 0 only asks whether the process is there.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    /// The pid a command wrote to `file`, once it is there.
    async fn written_pid(file: &std::path::Path) -> i32 {
        for _ in 0..200 {
            if let Ok(pid) = std::fs::read_to_string(file).unwrap_or_default().trim().parse() {
                return pid;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the command wrote no pid")
    }

    async fn gone(pid: i32) -> bool {
        for _ in 0..200 {
            if !alive(pid) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        false
    }

    fn shell(script: &str, pid_file: &std::path::Path) -> std::process::Command {
        let mut cmd = std::process::Command::new("bash");
        cmd.args(["-c", script]).env("PID_FILE", pid_file);
        cmd
    }

    /// A process left in the background with the command's output does not hold the call, is not
    /// killed for it, and is read no more: the pipe is closed, which its next write shows.
    #[tokio::test]
    async fn a_background_process_keeps_neither_the_call_nor_the_pipe() {
        let dir = tempfile::tempdir().unwrap();
        let cancel = tokio_util::sync::CancellationToken::new();
        let quiet_file = dir.path().join("quiet");
        let started = std::time::Instant::now();
        let quiet = shell("sleep 30 & echo $! > \"$PID_FILE\"; echo started", &quiet_file);
        let captured = capture(quiet, None, None, &cancel, false, |_| {}).await.unwrap();
        assert!(started.elapsed() < Duration::from_secs(10));
        assert_eq!(captured.output, "started");
        assert!(captured.left_running);
        let pid = written_pid(&quiet_file).await;
        assert!(alive(pid), "what a command leaves running on purpose goes on");
        // SAFETY: a process this test started.
        unsafe { libc::kill(pid, libc::SIGKILL) };

        let writing_file = dir.path().join("writing");
        let script = "(while :; do echo more || exit; sleep 0.05; done) & echo $! > \"$PID_FILE\"; echo started";
        let captured = capture(shell(script, &writing_file), None, None, &cancel, false, |_| {}).await.unwrap();
        assert!(captured.output.starts_with("started") || captured.output.starts_with("more"));
        assert!(started.elapsed() < Duration::from_secs(15), "even one that writes without end");
        assert!(gone(written_pid(&writing_file).await).await, "nobody holds the other end of its pipe");
    }

    /// A call that is given up on leaves nothing of its command running.
    #[tokio::test]
    async fn a_dropped_call_kills_the_whole_group() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("pid");
        let cancel = tokio_util::sync::CancellationToken::new();
        let cmd = shell("sleep 60 & echo $! > \"$PID_FILE\"; sleep 60", &file);
        let running = capture(cmd, None, None, &cancel, false, |_| {});
        let pid = tokio::select! {
            _ = running => panic!("it runs for a minute"),
            pid = written_pid(&file) => pid,
        };
        assert!(gone(pid).await, "its children too");
    }

    /// Far more output than is kept: the end is shown, the rest is in a file, and a reader of the
    /// progress is given no more than the end.
    #[tokio::test]
    async fn a_long_output_is_shown_by_its_end_and_kept_in_a_file() {
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", "i=0; while [ $i -lt 40 ]; do head -c 100000 /dev/zero | tr '\\0' x; echo; i=$((i+1)); done; sleep 1; echo end"]);
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let cancel = tokio_util::sync::CancellationToken::new();
        let ctx = ToolContext::new("c".into(), "bash".into(), cancel.clone(), tx);
        let result = run_process(cmd, None, None, &ctx).await.unwrap();
        assert!(
            result.text.contains("end\n\n[Showing lines 41-41 of 41 (50.0KB limit). Full output: "),
            "{}",
            result.text
        );
        let path = result.full_output_path.unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 40 * 100_001 + 4);
        std::fs::remove_file(path).unwrap();

        let mut cmd = std::process::Command::new("cat");
        cmd.env_clear();
        let mut longest = 0;
        let input = "a line of input\n".repeat(50_000);
        let captured =
            capture(cmd, Some(input.clone()), None, &cancel, false, |text| longest = longest.max(text.len()))
                .await
                .unwrap();
        assert!(captured.truncated && longest < 1 << 20);
        let path = captured.full_output_path.unwrap();
        assert!(std::fs::read_to_string(&path).unwrap() == input, "all of stdin came through");
        std::fs::remove_file(path).unwrap();
    }
}
