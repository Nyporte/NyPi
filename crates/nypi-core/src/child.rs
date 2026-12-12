//! A program NyPi keeps running beside it (an MCP server, a coding harness), with everything it
//! starts in a process group of its own, so that stopping it stops them all (decision D134): what
//! was asked for is often a wrapper (`npx`, `uvx`, a shell, the sandbox), and killing only the
//! wrapper leaves the program it started running with nobody to stop it.

use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};

/// The program and its group, killed when this is dropped.
pub struct GroupChild {
    child: Child,
    /// The group the program leads, until it was killed.
    group: Option<u32>,
}

impl GroupChild {
    /// Start `command` at the head of a process group of its own.
    pub fn spawn(command: &mut Command) -> std::io::Result<GroupChild> {
        command.kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);
        let child = command.spawn()?;
        Ok(GroupChild { group: child.id(), child })
    }

    /// The pipes that were asked for, each given once.
    pub fn pipes(&mut self) -> (Option<ChildStdin>, Option<ChildStdout>, Option<ChildStderr>) {
        (self.child.stdin.take(), self.child.stdout.take(), self.child.stderr.take())
    }

    /// Wait for the group leader's exit status while its descendants remain under the guard.
    pub async fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        self.child.wait().await
    }

    /// Whether the program still runs. One found to have ended has its group killed at once: what
    /// it left behind is nobody's, and later its number may be another program's.
    pub fn is_running(&mut self) -> bool {
        if matches!(self.child.try_wait(), Ok(None)) {
            return true;
        }
        self.stop();
        false
    }

    /// Kill the program and everything in its group. Only the first call does anything.
    pub fn stop(&mut self) {
        if let Some(group) = self.group.take() {
            crate::sandbox::kill_group(group);
            let _ = self.child.start_kill();
        }
    }
}

impl Drop for GroupChild {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::process::Stdio;
    use std::time::Duration;

    use tokio::io::{AsyncReadExt, BufReader};

    use super::*;

    /// A shell that starts a program and either waits for it or leaves it behind; the pipe both
    /// hold ends only when neither is there.
    async fn started(script: &str) -> (GroupChild, BufReader<ChildStdout>) {
        let mut command = Command::new("sh");
        command.args(["-c", script]).stdout(Stdio::piped());
        let mut child = GroupChild::spawn(&mut command).unwrap();
        let mut out = BufReader::new(child.pipes().1.unwrap());
        let ready = nypi_node::lines::read_line(&mut out, 64).await.unwrap();
        assert_eq!(ready.as_deref(), Some("ready"));
        (child, out)
    }

    async fn ends(mut out: BufReader<ChildStdout>) {
        let rest = tokio::time::timeout(Duration::from_secs(10), out.read_to_end(&mut Vec::new())).await;
        rest.expect("nothing of the group is left holding the pipe").unwrap();
    }

    #[tokio::test]
    async fn what_a_wrapper_started_ends_with_it() {
        let (mut child, out) = started("sleep 600 & echo ready; wait").await;
        assert!(child.is_running());
        drop(child);
        ends(out).await;
    }

    #[tokio::test]
    async fn what_a_wrapper_left_behind_ends_when_the_wrapper_is_found_gone() {
        let (mut child, out) = started("sleep 600 & echo ready").await;
        tokio::time::timeout(Duration::from_secs(10), async {
            while child.is_running() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the wrapper ended by itself");
        ends(out).await;
    }
}
