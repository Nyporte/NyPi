//! Full-screen terminal UI (`nypi --tui`): the conversation, a live task panel, and an editor that
//! stays usable while work runs (principles A1, A2, A5). It is an interface like the line-based
//! terminal (client.rs): it holds a link to one thread of the hub, sends what is typed as
//! commands, and draws the thread's records. It drives nothing itself.

mod app;
mod input;
mod view;

use std::io::Write;
use std::time::Duration;

use crossterm::event::{Event, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use futures::StreamExt;
use nypi_core::config::Paths;
use serde_json::json;

use self::app::{App, Level};
use crate::client::{Link, message, new_id};
use crate::commands;
use crate::conversation::{Answering, Typed};

const HELP: &str = "Keys: Enter send · Alt+Enter newline · ↑/↓ history · PgUp/PgDn scroll · Esc clear · \
Ctrl-C abort (quit when idle) · Ctrl-D quit.
While work runs, a message steers it (with chat on, chat decides). /followup <text> queues one for after.
/abort stops what works, the pool's tasks too · /task shows it · other commands wait until it is idle.";

/// Restores the terminal however the UI ends, including a panic.
struct TerminalGuard;

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = crossterm::execute!(std::io::stdout(), crossterm::event::DisableBracketedPaste);
        // Not `ratatui::restore`, which says why it failed: a terminal that was closed takes no
        // words, and a panic here would be a second one.
        let _ = ratatui::try_restore();
    }
}

/// The signals that end the UI from outside (decision D136): being told to stop, and its terminal
/// closing. Left to themselves they would end the process with the terminal as the UI had it, raw
/// and with no echo.
struct Ending {
    terminate: tokio::signal::unix::Signal,
    hangup: tokio::signal::unix::Signal,
}

impl Ending {
    fn new() -> std::io::Result<Ending> {
        use tokio::signal::unix::{SignalKind, signal};
        Ok(Ending { terminate: signal(SignalKind::terminate())?, hangup: signal(SignalKind::hangup())? })
    }

    /// Waits for one; the exit code a shell gives a program it ended.
    async fn came(&mut self) -> i32 {
        use tokio::signal::unix::SignalKind;
        let signal = tokio::select! {
            _ = self.terminate.recv() => SignalKind::terminate(),
            _ = self.hangup.recv() => SignalKind::hangup(),
        };
        128 + signal.as_raw_value()
    }
}

pub async fn run(mut link: Link, paths: &Paths, first: Option<String>, show_thinking: bool) -> anyhow::Result<i32> {
    let hello = link.hello.clone();
    let mut app = App::new(&hello, show_thinking);
    if !hello.has_key {
        app.notice(Level::Warn, format!("No API key found for {}.", app.worker_model));
    }
    // What nobody could be told while no interface was open is told now (decision D57).
    for notice in crate::notify::missed(paths, "the full-screen UI") {
        app.notice(Level::Warn, crate::notify::missed_line(&notice));
    }
    if hello.busy {
        let next = if app.chat_mode() { "what you type goes to chat" } else { "what you type steers it" };
        app.notice(Level::Info, format!("{} is working on a task; {next}. /task shows it.", hello.agent()));
    }
    let mut typing = Typing::default();
    // Before the terminal is changed, so there is no moment a signal would leave it changed.
    let mut ending = Ending::new()?;
    let mut terminal = ratatui::init();
    let guard = TerminalGuard;
    let _ = crossterm::execute!(std::io::stdout(), crossterm::event::EnableBracketedPaste);
    let mut keys = EventStream::new();
    let mut tick = tokio::time::interval(Duration::from_millis(500));
    if let Some(text) = first {
        say(&mut app, text);
    }

    let mut code = 0;
    let mut lost = false;
    while !app.quit {
        for command in app.out.drain(..) {
            link.send(command).await?;
        }
        terminal.draw(|frame| view::draw(frame, &app))?;
        tokio::select! {
            key = keys.next() => {
                match key {
                    Some(Ok(Event::Key(key))) if key.kind != KeyEventKind::Release => on_key(&mut app, key),
                    Some(Ok(Event::Paste(text))) => app.input.insert_str(&text),
                    Some(Ok(_)) => {}
                    Some(Err(_)) | None => break,
                }
                typing.edited(&mut app);
            },
            _ = tokio::time::sleep_until(typing.due.unwrap_or_else(tokio::time::Instant::now)), if typing.due.is_some() => {
                typing.publish(&mut app);
            },
            record = link.next() => match record? {
                Some(record) => app.on_record(&record),
                None => {
                    (code, lost) = (1, true);
                    break;
                }
            },
            signal = ending.came() => {
                code = signal;
                break;
            }
            // Redraws the elapsed time while work runs.
            _ = tick.tick() => {}
        }
    }
    drop(guard);
    // Not `println!`, which panics where there is no terminal any more.
    let tell = |line: &str| drop(writeln!(std::io::stdout(), "{line}"));
    if lost {
        tell("The conversation closed unexpectedly.");
    }
    for line in link.leave().await.lines() {
        tell(&line);
    }
    Ok(code)
}

fn on_key(app: &mut App, key: KeyEvent) {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT) || key.modifiers.contains(KeyModifiers::SHIFT);
    match key.code {
        KeyCode::Char('c') if ctrl => {
            if app.busy() || app.approval.is_some() {
                // Stopping the run denies what it was waiting for; each question goes by its own
                // close, which the hub sends.
                app.send(json!({ "id": new_id(), "type": "abort" }));
                app.notice(Level::Warn, "Aborting");
            } else {
                app.quit = true;
            }
        }
        KeyCode::Char('d') if ctrl && app.input.is_empty() => app.quit = true,
        KeyCode::Char('u') if ctrl => app.input.clear(),
        KeyCode::Char('w') if ctrl => app.input.delete_word(),
        KeyCode::Char('j') if ctrl => app.input.insert('\n'),
        KeyCode::Enter if alt => app.input.insert('\n'),
        KeyCode::Enter => submit(app),
        KeyCode::Char(c) => app.input.insert(c),
        KeyCode::Backspace => app.input.backspace(),
        KeyCode::Delete => app.input.delete(),
        KeyCode::Left => app.input.left(),
        KeyCode::Right => app.input.right(),
        KeyCode::Home => app.input.home(),
        KeyCode::End => app.input.end(),
        KeyCode::Up => app.input.history_prev(),
        KeyCode::Down => app.input.history_next(),
        KeyCode::PageUp => app.scroll_up(10),
        KeyCode::PageDown => app.scroll_down(10),
        KeyCode::Esc => app.input.clear(),
        _ => {}
    }
}

fn submit(app: &mut App) {
    let text = app.input.take();
    let text = text.trim().to_string();
    // While a question waits, the editor answers it: y approves, anything else that is not a
    // command denies, and what was typed is the reason. A command is still a command.
    if text.is_empty() && app.approval.is_none() {
        return;
    }
    match text.as_str() {
        "/help" => return app.notice(Level::Info, format!("{}\n{HELP}", commands::HELP)),
        "/task" => {
            let works = app.describe();
            return app.notice(Level::Info, works);
        }
        _ => {}
    }
    // Behind chat, a command waits for the task to end by itself; a message goes to chat.
    match app.conversation.typed(&text, Answering::Any) {
        Typed::Leave => app.quit = true,
        Typed::Local(note) => app.notice(Level::Info, note),
        Typed::Command(command) => {
            match command["type"].as_str() {
                Some("approval_response") => {
                    let approved = command["approved"] == true;
                    app.notice(Level::Info, if approved { "Approved" } else { "Denied" });
                }
                Some("abort") => {
                    app.notice(Level::Warn, if app.busy() { "Stopping what runs" } else { "Nothing is running" });
                }
                Some("follow_up") => {
                    app.user(command["message"].as_str().unwrap_or_default());
                    app.notice(Level::Info, "Queued for when the task ends");
                }
                Some("prompt") => {
                    let said = command["message"].as_str().unwrap_or_default().to_string();
                    match said.starts_with(['/', '!']) {
                        // A command's answer comes back as a notice; it is not something said.
                        true => {
                            if app.tasks().next().is_some()
                                && !said.starts_with("/admit")
                                && !said.starts_with("/refuse")
                            {
                                app.notice(Level::Info, "Runs when the current task ends");
                            }
                        }
                        false => app.user(&said),
                    }
                }
                _ => {}
            }
            app.send(command);
        }
    }
}

/// A message of the user's, to the thread: chat answers it, or it starts or steers the worker.
fn say(app: &mut App, text: String) {
    app.user(&text);
    app.send(message(&new_id(), &text));
}

/// Drafts, reported once the user pauses so recall runs on a settled draft, not every key
/// (decision D34): the thread answers with what Lucia remembers for it.
#[derive(Default)]
struct Typing {
    seen: String,
    sent: String,
    due: Option<tokio::time::Instant>,
}

const TYPING_PAUSE: Duration = Duration::from_millis(250);

impl Typing {
    fn edited(&mut self, app: &mut App) {
        let text = app.input.text();
        if text == self.seen {
            return;
        }
        if text.trim().is_empty() {
            app.hint = None;
        }
        self.seen = text;
        self.due = Some(tokio::time::Instant::now() + TYPING_PAUSE);
    }

    fn publish(&mut self, app: &mut App) {
        self.due = None;
        let draft = app.input.text();
        // Slash commands and approval answers are not messages to recall for.
        let command = draft.trim_start().starts_with(['/', '!']);
        if draft == self.sent || command || app.approval.is_some() {
            return;
        }
        self.sent = draft.clone();
        app.out.push(json!({ "type": "typing", "text": draft }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nypi_hub::records::{Hello, LaneSummary};

    /// The terminal closing ends the loop, which puts the terminal back, rather than the process
    /// (decision D136).
    #[tokio::test]
    async fn a_hangup_ends_the_screen_and_not_the_process() {
        let mut ending = Ending::new().unwrap();
        // SAFETY: raises a signal this process now handles.
        assert_eq!(unsafe { libc::raise(libc::SIGHUP) }, 0);
        let code = tokio::time::timeout(Duration::from_secs(10), ending.came()).await.unwrap();
        assert_eq!(code, 128 + libc::SIGHUP);
    }

    /// A task the Principal started, known from the greeting alone, is in `/task`, and Ctrl-C
    /// stops it rather than leaving (decision D136).
    #[test]
    fn a_task_of_the_pool_is_shown_and_stopped() {
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        let lanes = vec![LaneSummary { id: "t-1".into(), task: "count the files".into(), trace_id: None }];
        let mut app = App::new(&Hello { chat: Some("fast".into()), busy: true, lanes, ..Default::default() }, false);
        assert!(app.task.is_none(), "it is not the conversation's own run");
        app.input.insert_str("/task");
        submit(&mut app);
        assert!(
            matches!(app.entries.last(), Some(app::Entry::Notice { text, .. })
                if text.starts_with("t-1 · running") && text.ends_with("count the files")),
            "{:?}",
            app.entries
        );
        on_key(&mut app, ctrl_c);
        assert_eq!((app.out.pop().unwrap()["type"].clone(), app.quit), (json!("abort"), false));

        let settled = json!({ "type": "agent_settled", "lane": "t-1", "task": "t-1", "aborted": true });
        app.on_record(&serde_json::from_value(settled).unwrap());
        on_key(&mut app, ctrl_c);
        assert!(app.quit && app.out.is_empty(), "nothing is left to stop");
    }
}
