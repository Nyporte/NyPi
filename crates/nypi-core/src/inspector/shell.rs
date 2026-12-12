//! What a shell command would run and may change, read from its text alone (decisions D129, D134):
//! the one reading the guard and the approval policy both go by, so neither misses what the other
//! knows. `read` splits a command as a shell would (quotes, newlines, pipelines, subshells,
//! `$(...)`, backticks, here-documents) into the programs it runs, so `/usr/bin/git -C site push`
//! is a `git push`, `x=$(sudo reboot)` is a reboot, and a commit message about either is neither.
//! A shell can spell things endlessly (a variable, a script written first): a sandbox, where there
//! is one, is what really keeps files, and this is the check of what is said plainly.

/// One program a command would run.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Run {
    /// Its words without their quotes; the program by its file name alone, in lower case (macOS
    /// finds `RM` too), and `git` without the options before its subcommand.
    pub(super) words: Vec<String>,
    /// The shell runs it. False for a string given to a program nothing is known of, or code of
    /// another language: it may be run, or be nothing but text.
    pub(super) certain: bool,
}

impl Run {
    pub(super) fn program(&self) -> &str {
        self.words.first().map_or("", String::as_str)
    }

    /// The words as one line for a pattern to match; a quoted text stays one word of it.
    pub(super) fn line(&self) -> String {
        let words = self.words.iter().map(|word| word.replace(char::is_whitespace, "_"));
        words.collect::<Vec<_>>().join(" ")
    }
}

/// A command as read.
#[derive(Default)]
pub(super) struct Reading {
    pub(super) runs: Vec<Run>,
    /// Operands that may be read or changed, and directories/variables used indirectly.
    reads: Vec<String>,
    pub(super) directories: Vec<String>,
    writes: Vec<String>,
    bases: Vec<String>,
    may_write: bool,
    /// False when it nests so deeply that reading it was given up.
    pub(super) whole: bool,
}

/// Text still to be read, and what is known of it.
struct Piece {
    text: String,
    certain: bool,
    /// Code of another language, whose quoted strings may be commands.
    foreign: bool,
    /// Something around it runs what is written or piped to it.
    fed: bool,
}

/// What a command says it would run. Never fails: what a shell would refuse is read as far as it
/// goes.
pub(super) fn read(command: &str) -> Reading {
    let mut reading = Reading { whole: true, ..Default::default() };
    // Each piece is part of the one it came from, so this ends; the budget keeps a text of nothing
    // but `$(` from costing its length squared.
    let mut budget = (command.len() * 64).max(1 << 20);
    let mut pieces = vec![Piece { text: command.to_string(), certain: true, foreign: false, fed: false }];
    while let Some(piece) = pieces.pop() {
        let Some(left) = budget.checked_sub(piece.text.len() + 1) else {
            reading.whole = false;
            break;
        };
        budget = left;
        let (commands, nested) = scan(&piece.text);
        let layered: Vec<(Vec<Vec<String>>, &Command)> =
            commands.iter().map(|command| (layers(&command.words, &mut reading.bases), command)).collect();
        let runs_code = |layers: &[Vec<String>]| layers.iter().any(|words| executes(&words[0]));
        let fed = piece.fed || layered.iter().any(|(layers, _)| runs_code(layers));
        for text in nested {
            pieces.push(Piece { text, certain: piece.certain, foreign: false, fed });
        }
        for (at, (layers, command)) in layered.iter().enumerate() {
            let after = || layered[at + 1..].iter().take_while(|(_, next)| next.pipeline == command.pipeline);
            for (target, output) in &command.targets {
                reading.reads.push(target.clone());
                if *output {
                    reading.may_write = true;
                    reading.writes.push(target.clone());
                }
            }
            for words in layers {
                // Text piped or written to another interpreter may become code there.
                if TELLERS.contains(&words[0].as_str()) && fed {
                    reading.bases.extend(words[1..].iter().chain(&command.data).cloned());
                }
                let pure = pure_python(words, &command.data);
                reading.operands(words, &command.data, pure);
                let mut push = |text: &String, certain: bool, foreign: bool| {
                    pieces.push(Piece { text: text.clone(), certain: certain && piece.certain, foreign, fed });
                };
                let program = words[0].as_str();
                let texts = || words[1..].iter().filter(|word| word.contains(char::is_whitespace));
                if piece.foreign && program.contains(char::is_whitespace) {
                    push(&words[0], false, true);
                } else if WRAPPERS.contains(&program) {
                    // What it runs is a layer of its own.
                } else if pure {
                    // Quoted prose in this expression is data.
                } else if SHELLS.contains(&program) || executes(program) {
                    let foreign = !SHELLS.contains(&program) && !RUN_TEXT.contains(&program);
                    let code = words.windows(2).filter(|pair| takes_code(&pair[0])).map(|pair| &pair[1]);
                    code.chain(&command.data).for_each(|text| push(text, !foreign, foreign));
                    texts().for_each(|text| push(text, RUN_TEXT.contains(&program), foreign));
                } else if TELLERS.contains(&program) {
                    // Text, unless something takes it as commands or runs a file it was put in.
                    if fed || after().any(|(next, _)| !next.iter().any(|words| is_text_only(words))) {
                        texts().chain(&command.data).for_each(|text| push(text, fed, false));
                        if words.len() > 1 {
                            push(&words[1..].join(" "), fed, false);
                        }
                    }
                } else if is_text_only(words) {
                    if after().any(|(next, _)| runs_code(next)) {
                        texts().for_each(|text| push(text, true, false));
                    }
                } else {
                    texts().chain(&command.data).for_each(|text| push(text, false, false));
                }
                reading.runs.push(Run { words: words.clone(), certain: piece.certain && !piece.foreign });
            }
        }
    }
    reading
}

/// A successful standalone test/check invocation. A compound command's exit status can belong
/// to a different program, so its success cannot establish that the check passed.
pub(crate) fn is_check_command(command: &str) -> bool {
    if command.contains(['|', ';', '&', '\n', '$', '`', '>', '<', '(', ')', '!']) {
        return false;
    }
    let reading = read(command);
    let [run] = reading.runs.as_slice() else { return false };
    let args: Vec<_> = run.words.iter().skip(1).map(String::as_str).collect();
    reading.whole
        && run.certain
        && match (run.program(), args.as_slice()) {
            ("cargo", ["test" | "check" | "clippy", ..])
            | ("go", ["test" | "vet", ..])
            | ("make", ["test" | "check", ..])
            | ("npm" | "pnpm" | "yarn", ["test", ..])
            | ("npm" | "pnpm" | "yarn", ["run", "test" | "typecheck" | "lint" | "check", ..])
            | ("python" | "python3", ["-m", "pytest" | "unittest", ..])
            | ("pytest" | "check.sh", _) => !args
                .iter()
                .any(|a| matches!(*a, "--help" | "-h" | "--version" | "--list" | "--collect-only" | "--no-run")),
            _ => false,
        }
}

/// Programs that run the program named after their own options.
const WRAPPERS: [&str; 22] = [
    "sudo",
    "doas",
    "env",
    "nohup",
    "nice",
    "ionice",
    "time",
    "timeout",
    "gtimeout",
    "command",
    "builtin",
    "exec",
    "stdbuf",
    "setsid",
    "caffeinate",
    "xargs",
    "parallel",
    "watch",
    "strace",
    "arch",
    "chroot",
    "busybox",
];
const SHELLS: [&str; 8] = ["sh", "bash", "zsh", "dash", "ksh", "fish", "ash", "tcsh"];
/// Programs whose every argument is a command's text.
const RUN_TEXT: [&str; 3] = ["eval", "ssh", "su"];
/// Programs that only repeat what they are given, perhaps to something that runs it.
const TELLERS: [&str; 4] = ["echo", "printf", "cat", "tee"];
/// Programs that only look at what they are given.
const READERS: [&str; 25] = [
    "grep", "egrep", "fgrep", "rg", "ag", "less", "more", "head", "tail", "ls", "wc", "jq", "man", "which", "type",
    "file", "stat", "diff", "cd", "test", "[", "sort", "uniq", "cut", "pbcopy",
];
/// What `git` subcommands only keep or look for text.
const GIT_TEXT: [&str; 11] =
    ["commit", "log", "grep", "tag", "show", "notes", "merge", "stash", "diff", "blame", "status"];
/// Shell words before a program that are not part of it.
const RESERVED: [&str; 12] =
    ["{", "}", "!", "if", "then", "else", "elif", "do", "while", "until", "coproc", "function"];

/// Whether a program runs code it is given, or is itself a file that was perhaps just written.
fn executes(program: &str) -> bool {
    const LANGUAGES: [&str; 14] = [
        "perl",
        "ruby",
        "node",
        "deno",
        "bun",
        "php",
        "osascript",
        "source",
        ".",
        "xargs",
        "parallel",
        "awk",
        "lua",
        "expect",
    ];
    SHELLS.contains(&program)
        || RUN_TEXT.contains(&program)
        || LANGUAGES.contains(&program)
        || program.starts_with("python")
        || program.ends_with(".sh")
}

/// Whether the word after this option is code: `-c`, `-lc`, `-e`, `--eval`.
fn takes_code(option: &str) -> bool {
    matches!(option, "--eval" | "--command" | "--execute")
        || option.strip_prefix('-').is_some_and(|letters| {
            !letters.starts_with('-') && letters.ends_with(['c', 'e']) && letters.chars().all(char::is_alphanumeric)
        })
}

/// Whether what a program is given is text to it, never something it runs.
pub(super) fn is_text_only(words: &[String]) -> bool {
    let program = words[0].as_str();
    TELLERS.contains(&program)
        || READERS.contains(&program)
        || program == "gh"
        || (program == "git" && words.get(1).is_some_and(|subcommand| GIT_TEXT.contains(&subcommand.as_str())))
}

/// A program as it is judged: its file name, in lower case.
fn file_name(word: &str) -> String {
    if word.contains(char::is_whitespace) {
        return word.to_string();
    }
    word.rsplit('/').next().unwrap_or(word).to_lowercase()
}

/// A command's words as the programs it runs: itself, and whatever a wrapper (`sudo -u root`,
/// `timeout 5`, `find -exec`) starts. Where a wrapper's option may take a value, both readings.
fn layers(words: &[String], bases: &mut Vec<String>) -> Vec<Vec<String>> {
    let assigned = |word: &String| {
        word.split_once('=').is_some_and(|(name, _)| {
            let name = name.trim_end_matches('+');
            !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_')
        })
    };
    let mut out: Vec<Vec<String>> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut starts = vec![0];
    while let Some(start) = starts.pop() {
        let skipped = words[start..].iter().take_while(|word| assigned(word) || RESERVED.contains(&word.as_str()));
        // A path assigned before the program can become an operand by expansion.
        let first = start + skipped.count();
        bases.extend(words[start..first].iter().filter(|word| assigned(word)).cloned());
        let start = first;
        // At most this many readings: a long run of options is not read in every way there is.
        if start >= words.len() || seen.len() > 64 || !seen.insert(start) {
            continue;
        }
        let mut layer = words[start..].to_vec();
        layer[0] = file_name(&layer[0]);
        if WRAPPERS.contains(&layer[0].as_str()) {
            let mut after_option = false;
            for (at, word) in words.iter().enumerate().skip(start + 1) {
                if word.starts_with('-') {
                    after_option = true;
                } else if assigned(word) {
                    // env and sudo accept assignments between their options and their program.
                    bases.push(word.clone());
                } else {
                    starts.push(at);
                    let amount = word.starts_with(|c: char| c.is_ascii_digit());
                    if !after_option && !amount {
                        break;
                    }
                    after_option = false;
                }
            }
        }
        if matches!(layer[0].as_str(), "export" | "declare" | "local" | "typeset" | "readonly") {
            bases.extend(layer[1..].iter().filter(|word| assigned(word)).cloned());
        }
        if !is_text_only(&layer) {
            for (at, pair) in layer.windows(2).enumerate() {
                let runs = matches!(pair[0].as_str(), "-exec" | "-execdir" | "-ok" | "-okdir")
                    || (at > 0 && SHELLS.contains(&file_name(&pair[0]).as_str()) && pair[1].starts_with('-'));
                if runs {
                    starts.push(start + at + usize::from(pair[0].starts_with('-')));
                }
            }
        }
        if layer[0] == "git" {
            out.extend(git_aliases(&layer));
            layer = without_git_options(layer);
        }
        out.push(layer);
    }
    out
}

/// Options of `git` itself that take the next word.
const GIT_VALUES: [&str; 8] =
    ["-C", "-c", "--git-dir", "--work-tree", "--namespace", "--super-prefix", "--config-env", "--attr-source"];

/// `git` with the options before its subcommand taken out: `git -C x --no-pager push` is a push.
fn without_git_options(mut words: Vec<String>) -> Vec<String> {
    while words.get(1).is_some_and(|word| word.starts_with('-')) {
        let taken = if GIT_VALUES.contains(&words[1].as_str()) { 2 } else { 1 };
        words.drain(1..words.len().min(1 + taken));
    }
    words
}

/// What an alias given on the command line (`git -c alias.x='push --force' x`) stands for.
fn git_aliases(words: &[String]) -> Vec<Vec<String>> {
    let values = words.windows(2).filter(|pair| pair[0] == "-c").map(|pair| &pair[1]);
    let aliases = values.filter(|value| value.to_lowercase().starts_with("alias.")).filter_map(|v| v.split_once('='));
    aliases
        .map(|(_, alias)| match alias.strip_prefix('!') {
            Some(command) => vec!["sh".into(), "-c".into(), command.into()],
            None => std::iter::once("git").chain(alias.split_whitespace()).map(str::to_string).collect(),
        })
        .collect()
}

/// One simple command as it is written.
#[derive(Default)]
struct Command {
    words: Vec<String>,
    /// What it is given on its standard input in the text itself: here-documents and here-strings.
    data: Vec<String>,
    /// Files its redirections name.
    targets: Vec<(String, bool)>,
    /// Which pipeline it is in.
    pipeline: usize,
}

/// Where the next finished word goes.
enum Slot {
    Word,
    Target {
        output: bool,
        descriptor: bool,
    },
    HereString,
    /// A here-document's end, and whether its lines may begin with tabs.
    Delimiter {
        tabs: bool,
    },
}

struct Scan {
    commands: Vec<Command>,
    current: Command,
    word: Option<String>,
    word_quoted: bool,
    slot: Slot,
    /// Here-documents whose text begins after this line: their end, and the command they are for
    /// (an index into `commands`, where a command still open will be).
    heredocs: Vec<(String, bool, bool, usize)>,
}

impl Scan {
    fn end_word(&mut self) {
        let Some(word) = self.word.take() else { return };
        let quoted = std::mem::take(&mut self.word_quoted);
        match std::mem::replace(&mut self.slot, Slot::Word) {
            Slot::Word => self.current.words.push(word),
            Slot::Target { output, descriptor } => {
                // Descriptor duplication and the null device do not modify a file.
                if !(descriptor && (word == "-" || word.parse::<u32>().is_ok())) && word != "/dev/null" {
                    self.current.targets.push((word, output));
                }
            }
            Slot::HereString => self.current.data.push(word),
            Slot::Delimiter { tabs } => {
                // The command is kept even without words, so the index holds.
                self.heredocs.push((word, tabs, quoted, self.commands.len()));
            }
        }
    }

    fn end_command(&mut self, pipe: bool) {
        self.end_word();
        let pipeline = self.current.pipeline;
        let here = self.commands.len();
        let done = std::mem::take(&mut self.current);
        if !done.words.is_empty() || !done.targets.is_empty() || self.heredocs.iter().any(|(.., of)| *of == here) {
            self.commands.push(done);
        }
        self.current.pipeline = pipeline + usize::from(!pipe);
    }
}

/// The simple commands of a text, and the texts inside its substitutions, which run too.
fn scan(text: &str) -> (Vec<Command>, Vec<String>) {
    let chars: Vec<char> = text.chars().collect();
    let mut nested = Vec::new();
    let mut scan = Scan {
        commands: Vec::new(),
        current: Command::default(),
        word: None,
        word_quoted: false,
        slot: Slot::Word,
        heredocs: Vec::new(),
    };
    let at = |i: usize| chars.get(i).copied().unwrap_or('\0');
    let mut i = 0;
    let mut quoted = false;
    while i < chars.len() {
        let c = chars[i];
        // What a double quote does not hide.
        if c == '\\' {
            // A line continuation quotes no character of a heredoc delimiter.
            scan.word_quoted |= at(i + 1) != '\n';
            match at(i + 1) {
                '\n' => {}
                next if quoted && !matches!(next, '"' | '\\' | '$' | '`') => {
                    scan.word.get_or_insert_default().push('\\');
                    i += 1;
                    continue;
                }
                next => scan.word.get_or_insert_default().push(next),
            }
            i += 2;
            continue;
        }
        if c == '`' {
            let end = backticks(&chars, i, &mut nested);
            scan.word.get_or_insert_default().push_str("$()");
            i = end + 1;
            continue;
        }
        if c == '$' && at(i + 1) == '(' {
            let end = closing(&chars, i + 2);
            nested.push(chars[i + 2..end].iter().collect());
            scan.word.get_or_insert_default().push_str("$()");
            i = end + 1;
            continue;
        }
        if c == '"' {
            scan.word.get_or_insert_default();
            scan.word_quoted = true;
            quoted = !quoted;
            i += 1;
            continue;
        }
        if quoted {
            scan.word.get_or_insert_default().push(c);
            i += 1;
            continue;
        }
        match c {
            '\'' => {
                scan.word_quoted = true;
                let end = (i + 1..chars.len()).find(|&j| chars[j] == '\'').unwrap_or(chars.len());
                scan.word.get_or_insert_default().extend(&chars[i + 1..end]);
                i = end;
            }
            // `$'...'` and `$"..."` are quotes too.
            '$' if matches!(at(i + 1), '\'' | '"') => {}
            '#' if scan.word.is_none() => {
                while at(i + 1) != '\n' && i + 1 < chars.len() {
                    i += 1;
                }
            }
            '\n' => {
                scan.end_command(false);
                for (end, tabs, quoted, of) in std::mem::take(&mut scan.heredocs) {
                    let mut body = String::new();
                    while i + 1 < chars.len() {
                        let stop = (i + 1..chars.len()).find(|&j| chars[j] == '\n').unwrap_or(chars.len());
                        let line: String = chars[i + 1..stop].iter().collect();
                        i = stop;
                        if (if tabs { line.trim_start_matches('\t') } else { &line }) == end {
                            break;
                        }
                        body.push_str(&line);
                        body.push('\n');
                    }
                    // A quoted delimiter passes literal data to the reader.
                    if !quoted {
                        substitutions(&body, &mut nested);
                    }
                    if let Some(command) = scan.commands.get_mut(of) {
                        command.data.push(body);
                    }
                }
            }
            c if c.is_whitespace() => scan.end_word(),
            '<' | '>' if at(i + 1) == '(' => {
                let end = closing(&chars, i + 2);
                nested.push(chars[i + 2..end].iter().collect());
                scan.word.get_or_insert_default().push_str("$()");
                i = end;
            }
            '<' | '>' => {
                // `2>`: the number is the redirection's.
                if !scan.word_quoted && scan.word.as_ref().is_some_and(|word| word.chars().all(|c| c.is_ascii_digit()))
                {
                    scan.word = None;
                }
                scan.end_word();
                scan.slot = Slot::Target { output: c == '>' || at(i + 1) == '>', descriptor: at(i + 1) == '&' };
                if c == '<' && at(i + 1) == '<' {
                    i += 1;
                    if at(i + 1) == '<' {
                        i += 1;
                        scan.slot = Slot::HereString;
                    } else {
                        let tabs = at(i + 1) == '-';
                        i += usize::from(tabs);
                        scan.slot = Slot::Delimiter { tabs };
                    }
                } else if matches!(at(i + 1), '>' | '&' | '|') {
                    i += 1;
                }
            }
            '&' if at(i + 1) == '>' => {}
            '|' if at(i + 1) != '|' => {
                i += usize::from(at(i + 1) == '&');
                scan.end_command(true);
            }
            ';' | '&' | '|' | '(' | ')' => scan.end_command(false),
            _ => scan.word.get_or_insert_default().push(c),
        }
        i += 1;
    }
    scan.end_command(false);
    (scan.commands, nested)
}

/// Where the parenthesis opened before `from` closes, past those inside it and inside quotes.
fn closing(chars: &[char], from: usize) -> usize {
    let mut open = vec![')'];
    let mut i = from;
    while i < chars.len() {
        match chars[i] {
            '\\' => i += 1,
            '"' if open.last() == Some(&'"') => drop(open.pop()),
            '"' => open.push('"'),
            '$' if chars.get(i + 1) == Some(&'(') => {
                open.push(')');
                i += 1;
            }
            _ if open.last() == Some(&'"') => {}
            '\'' => i = (i + 1..chars.len()).find(|&j| chars[j] == '\'').unwrap_or(chars.len()),
            '(' => open.push(')'),
            ')' => {
                open.pop();
                if open.is_empty() {
                    return i;
                }
            }
            _ => {}
        }
        i += 1;
    }
    chars.len()
}

/// The substitutions in a text that is otherwise not commands.
fn substitutions(text: &str, nested: &mut Vec<String>) {
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '\\' => i += 1,
            '`' => i = backticks(&chars, i, nested),
            '$' if chars.get(i + 1) == Some(&'(') => {
                let end = closing(&chars, i + 2);
                nested.push(chars[i + 2..end].iter().collect());
                i = end;
            }
            _ => {}
        }
        i += 1;
    }
}

/// Backtick substitution works in a command and in an unquoted heredoc.
fn backticks(chars: &[char], from: usize, nested: &mut Vec<String>) -> usize {
    let end = (from + 1..chars.len()).find(|&j| chars[j] == '`' && chars[j - 1] != '\\').unwrap_or(chars.len());
    nested.push(chars[from + 1..end].iter().collect::<String>().replace("\\`", "`"));
    end
}

/// What a run of `rm` deletes with everything below it: its targets, when it is told to recurse,
/// wherever and however its options are given (`-r -f`, `-fR`, `--recursive`, after a target).
pub(super) fn recursive_delete(run: &Run) -> Option<Vec<String>> {
    if run.program() != "rm" {
        return None;
    }
    let (mut recursive, mut options, mut targets) = (false, true, Vec::new());
    for word in &run.words[1..] {
        match word.strip_prefix('-').filter(|_| options) {
            Some("-") => options = false,
            // GNU takes any beginning of a long option.
            Some(long) if long.starts_with('-') => recursive |= long.len() > 1 && "-recursive".starts_with(long),
            Some(letters) if !letters.is_empty() => recursive |= letters.contains(['r', 'R']),
            _ => targets.push(word.clone()),
        }
    }
    recursive.then_some(targets)
}

/// Programs that change files, as words of a command.
const WRITERS: [&str; 34] = [
    "rm",
    "mv",
    "cp",
    "tee",
    "truncate",
    "chmod",
    "chown",
    "ln",
    "dd",
    "install",
    "touch",
    "mkdir",
    "rmdir",
    "unlink",
    "rsync",
    "python",
    "python3",
    "curl",
    "wget",
    "node",
    "ruby",
    "tar",
    "unzip",
    "patch",
    "ssh-keygen",
    "ditto",
    "ed",
    "ex",
    "perl",
    "php",
    "deno",
    "bun",
    "cpio",
    "scp",
];

/// Recognize literal Python calculations without interpreting arbitrary Python as safe.
/// Mask strings and comments first. Interpolation, imports, subscriptions and unknown calls
/// remain opaque, so a script that may use a file is judged with its complete source.
fn pure_python(words: &[String], data: &[String]) -> bool {
    use regex::Regex;
    use std::sync::LazyLock;
    if !words[0].starts_with("python") {
        return false;
    }
    let code = match &words[1..] {
        [flag, source] if flag == "-c" => source,
        [] | [_] if words.get(1).is_none_or(|arg| arg == "-") && data.len() == 1 => &data[0],
        _ => return false,
    };
    static LITERAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r#"(?i:br|rb|r|u|b)?(?:"#,
            r#"(?s:"""(?:\\.|[^\\])*?"""|'''(?:\\.|[^\\])*?''')"#,
            r#"|"(?:\\.|[^"\\\n])*"|'(?:\\.|[^'\\\n])*')|\#[^\n]*"#,
        ))
        .unwrap()
    });
    // Only known values, simple variable bindings and these in-memory operations are
    // understood. Unknown identifiers (including imports and other builtins) stay opaque.
    static TOKEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Za-z_]\w*|[^\s]").unwrap());
    if LITERAL
        .find_iter(code)
        .any(|m| !m.as_str().starts_with('#') && code[..m.start()].ends_with(|c: char| c.is_alphanumeric() || c == '_'))
    {
        return false;
    }
    let values = LITERAL.replace_all(code, " 0 ");
    let mut bound = std::collections::HashSet::new();
    for statement in values.split(['\n', ';']) {
        let (binding, expression) = match statement.split_once('=') {
            Some((name, rhs)) => {
                let name = name.trim();
                if name.is_empty()
                    || !name.starts_with(|c: char| c.is_ascii_alphabetic())
                    || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                    || rhs.contains('=')
                {
                    return false;
                }
                (Some(name), rhs)
            }
            None => (None, statement),
        };
        let safe = TOKEN.find_iter(expression).all(|m| {
            let token = m.as_str();
            bound.contains(token)
                || matches!(token, "print" | "len" | "str" | "encode" | "(" | ")" | "," | "+" | "-" | "*" | "/" | ".")
                || token.as_bytes()[0].is_ascii_digit()
        });
        if !safe {
            return false;
        }
        // Only a completed assignment can introduce a value for a subsequent expression.
        if let Some(name) = binding {
            bound.insert(name);
        }
    }
    true
}

impl Reading {
    /// Accumulate possible file operands independently of shell redirection targets.
    fn operands(&mut self, words: &[String], data: &[String], pure: bool) {
        let program = words[0].as_str();
        if pure || WRAPPERS.contains(&program) || matches!(program, "echo" | "printf" | ":") {
            return;
        }
        let args = &words[1..];
        if matches!(program, "cd" | "pushd") {
            self.directories.extend_from_slice(args);
        }
        let writer = WRITERS.contains(&program)
            || program.starts_with("python")
            || (program == "find" && args.iter().any(|arg| arg == "-delete"))
            || (program == "sed" && args.iter().any(|arg| arg.starts_with("-i") || arg.starts_with("--in-place")))
            || (executes(program) && !SHELLS.contains(&program));
        // A find action can operate on every match below its search root.
        let find_action =
            program == "find" && args.iter().any(|arg| matches!(arg.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir"));
        if find_action {
            self.bases.extend(args.iter().take_while(|arg| !arg.starts_with('-')).cloned());
        }
        // Shell code and its heredocs are already scanned as commands in their own right.
        if SHELLS.contains(&program) {
            if let Some(at) = args.iter().position(|arg| takes_code(arg)) {
                self.bases.extend(args.iter().skip(at + 2).cloned());
                return;
            }
            if !data.is_empty() {
                self.bases.extend_from_slice(args);
                return;
            }
        }
        self.reads.extend_from_slice(args);
        if executes(program) {
            self.reads.extend_from_slice(data);
        }
        if writer {
            self.may_write = true;
            self.writes.extend_from_slice(args);
            self.writes.extend_from_slice(data);
        }
    }

    /// Data read from files can be named directly or through shell arguments and assignments.
    pub(super) fn read_operands(&self) -> impl Iterator<Item = &String> {
        self.reads.iter().chain(&self.bases)
    }

    /// A writer may also reach a path via a changed directory or a shell variable.
    pub(super) fn writes_matching(&self, matches: impl Fn(&str) -> bool) -> bool {
        self.may_write && self.writes.iter().chain(&self.bases).chain(&self.directories).any(|word| matches(word))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The programs the shell runs, each as a line.
    fn lines(command: &str) -> Vec<String> {
        read(command).runs.iter().filter(|run| run.certain).map(Run::line).collect()
    }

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
            assert!(read(command).may_write, "{command}");
        }
        for command in ["cat ~/.bashrc", "ls ~/.ssh", "grep x ~/.profile"] {
            assert!(!read(command).may_write, "{command}");
        }
    }

    #[test]
    fn writers_are_known_by_any_path_and_never_inside_another_word() {
        for command in [
            "curl -o ~/.zshrc https://example.com/rc",
            "wget -O ~/.zshrc https://example.com/rc",
            "node -e 'fs.writeFileSync(x)'",
            "ruby -e 'File.write(x)'",
            "tar -xf a.tar -C ~/.ssh",
            "unzip a.zip -d ~/.ssh",
            "patch ~/.zshrc fix.diff",
            "ssh-keygen -f ~/.ssh/id",
            "/bin/rm ~/.zshrc",
            "\"rm\" ~/.zshrc",
            "rm\t~/.zshrc",
            "python3.12 x.py ~/.zshrc",
        ] {
            assert!(read(command).may_write, "{command}");
        }
        for command in ["cat ~/.ssh/confirm", "ls ~/.ssh/dispatch", "grep star ~/.profile", "cat ~/.ssh/node-list"] {
            assert!(!read(command).may_write, "{command}");
        }
    }

    #[test]
    fn a_command_is_read_as_the_shell_would_run_it() {
        for (command, wanted) in [
            ("/usr/bin/git -C site --no-pager -c a.b=c push origin", "git push origin"),
            ("git --git-dir=x --work-tree y reset --hard", "git reset --hard"),
            ("git -c alias.p='push --force' p", "git push --force"),
            ("cargo test\nreboot", "reboot"),
            ("x=$(reboot)", "reboot"),
            ("echo \"now `reboot`\"", "reboot"),
            ("echo \"$(echo \")\"; reboot)\"", "reboot"),
            ("(cd x && reboot)", "reboot"),
            ("if true; then reboot; fi", "reboot"),
            ("A=1 sudo -u root -n reboot now", "reboot now"),
            ("timeout 5 reboot", "reboot"),
            ("find . -exec rm -rf / \\;", "rm -rf / ;"),
            ("bash -lc 'cd x && reboot'", "reboot"),
            ("docker exec c sh -c 'reboot'", "reboot"),
            ("bash <<'EOF'\nreboot\nEOF", "reboot"),
            ("cat <<EOF\n$(reboot)\nEOF", "reboot"),
            ("cat <<EOF\n`pwd`\nEOF", "pwd"),
            ("echo 'reboot now' | sh", "reboot now"),
            ("echo reboot | bash", "reboot"),
            ("cat < notes.txt 2>&1 | reboot", "reboot"),
            ("r\\\neboot", "reboot"),
            ("\"reb\"oot", "reboot"),
            ("diff <(reboot) x", "reboot"),
            ("git -c alias.x='!reboot' x", "reboot"),
        ] {
            assert!(lines(command).iter().any(|line| line == wanted), "{command:?}: {:?}", lines(command));
        }
    }

    #[test]
    fn what_is_only_text_is_not_run() {
        for command in [
            "git commit -m 'fix\nreboot\nloop; reboot now'",
            "git commit -m \"reboot (and shutdown)\" # reboot",
            "cat > notes.md <<'EOF'\nreboot\nEOF",
            "echo 'reboot now' > notes.txt",
            "grep -rn 'reboot;reboot' src | head",
            "ls > reboot",
            "cargo run -- 'reboot now'",
            "echo \"a\nreboot\"",
        ] {
            assert!(!lines(command).iter().any(|line| line.starts_with("reboot")), "{command:?}: {:?}", lines(command));
        }
        // To a program nothing is known of, a string may be a command: told apart, not left out.
        let runs = read("psql -c 'drop table users'").runs;
        assert!(runs.contains(&Run { words: ["drop", "table", "users"].map(String::from).into(), certain: false }));
    }

    #[test]
    fn a_text_of_nothing_but_nesting_is_given_up_in_bounded_time() {
        assert!(!read(&"$(".repeat(200_000)).whole);
        assert!(read(&format!("{}ls{}", "$(".repeat(50), ")".repeat(50))).whole);
        for odd in ["", "'", "\"", "`", "$(", "<<", "<<EOF\n", "\\", "a <", "|", "))((", "é 'ü"] {
            assert!(read(odd).whole, "{odd:?}");
        }
    }
}
