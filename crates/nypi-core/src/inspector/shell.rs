//! What a shell command may change, read from its text alone (decision D129): the one list the
//! guard (an unsandboxed command that names NyPi's own folder) and the approval policy (one that
//! names the user's shell or security setup) both go by, so neither misses a writer the other
//! knows. A sandbox, where there is one, is what really keeps files; this is the check without.

/// Program names and shell syntax that change files.
const WRITERS: [&str; 22] = [
    ">", "rm ", "mv ", "cp ", "tee", "sed -i", "perl -i", "truncate", "chmod", "chown", "ln ", "dd ", "install ",
    "touch ", "mkdir", "rmdir", "unlink", "rsync", "-delete", "open(", "python3 ", "python ",
];

/// Whether `command` may write to a file it names.
pub(super) fn may_write(command: &str) -> bool {
    WRITERS.iter().any(|writer| command.contains(writer))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writers_are_known_by_their_text() {
        for command in [
            "echo x > ~/.bashrc",
            "rsync -a a ~/.ssh/",
            "dd if=a of=~/.profile",
            "install -m 600 key ~/.ssh/id",
            "touch ~/.zshrc",
            "python3 -c 'open(\"x\",\"w\")'",
        ] {
            assert!(may_write(command), "{command}");
        }
        for command in ["cat ~/.bashrc", "ls ~/.ssh", "grep x ~/.profile"] {
            assert!(!may_write(command), "{command}");
        }
    }
}
