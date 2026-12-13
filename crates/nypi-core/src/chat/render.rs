//! What chat's model reads, put into words (decisions D104, D113, D114): its system prompt, the
//! same from turn to turn (the charter, `<self>`, the portrait), and what changes, carried on each
//! turn's message instead (`<runtime_status>`: the date, where the user is, the devices, the
//! tasks, the Principal, the approvals waiting, recent alerts); a stimulus as chat is asked to
//! tell it, `[tN]` citations taken out; and a settled task's result as chat's context holds it.

use nypi_agent::AgentEvent;
use nypi_ai::{ContentBlock, Message};

use crate::config::Settings;
use crate::principal::Stimulus;

/// How the user's attachments are put on a message of theirs (decision D141): as
/// `attachments::materialize` says, the files' places on disk named only when the user is on
/// this computer. Shared by the user's side (a message that joins an answer) and chat's turns.
pub(super) struct Attaching {
    pub(super) paths: crate::config::Paths,
    pub(super) scrubber: std::sync::Arc<nypi_vault::secrets::LiveScrubber>,
    pub(super) place: std::sync::Arc<crate::place::Place>,
}

impl Attaching {
    /// Whether a user at `focus` works on the computer the hub runs on.
    fn local(&self, focus: Option<&crate::place::Focus>) -> bool {
        match focus.and_then(|focus| focus.device.as_deref()) {
            None => true,
            Some(device) => self.place.here_name().as_deref() == Some(device),
        }
    }

    /// Put `attachments` on `message`, said from `focus`.
    pub(super) fn onto(
        &self,
        message: &mut Message,
        attachments: &[crate::attachments::UserAttachment],
        focus: Option<&crate::place::Focus>,
    ) {
        if attachments.is_empty() {
            return;
        }
        let prompts = crate::prompt_book::PromptBook::new(&self.paths);
        let vault_root = self.paths.vault();
        let how = crate::attachments::Materialize {
            vault_root: &vault_root,
            local: self.local(focus),
            scrubber: &self.scrubber,
            prompts: &prompts,
        };
        crate::attachments::materialize(attachments, &how).onto(message);
    }

    /// The user's message of `text` with `attachments`, said from `focus`.
    pub(super) fn message(
        &self,
        text: &str,
        attachments: &[crate::attachments::UserAttachment],
        focus: Option<&crate::place::Focus>,
    ) -> Message {
        let mut message = Message::user_text(text.trim());
        self.onto(&mut message, attachments, focus);
        message
    }
}

/// A long worker report is cut to this many characters in chat's context; the user saw all of it.
const RESULT_CONTEXT_CHARS: usize = 4000;
const GATHERED_CHARS: usize = 600;

/// A system prompt of chat's (`chat` for its replies, `chat-lookup` for its lookups) from its
/// charter (with `<self>`) and the portrait: the same from turn to turn until the user edits the
/// prompt or the portrait changes.
pub(super) fn stable_prompt(
    base: &BasePrompt,
    name: &str,
    portrait: Option<&crate::portrait::Portrait>,
) -> (String, Option<String>) {
    let portrait = portrait
        .and_then(crate::portrait::Portrait::prompt_section)
        .map(|p| {
            let body = base.book.render("portrait-intro", &[("portrait", &p)]);
            format!("\n\n<portrait>\n{body}\n</portrait>")
        })
        .unwrap_or_default();
    let (prompt, warning) = base.render_checked(name);
    (format!("{prompt}{portrait}"), warning)
}

/// What changes from turn to turn, as a turn's message carries it.
pub(super) struct RuntimeStatus {
    pub(super) today: String,
    pub(super) focus: Option<String>,
    pub(super) devices: Option<String>,
    pub(super) tasks: String,
    pub(super) principal: String,
    /// Questions waiting for the user's answer, a line each (decision D114).
    pub(super) approvals: Option<String>,
    /// Warnings and errors of the last hour, a line each.
    pub(super) alerts: Option<String>,
}

pub(super) fn render_runtime_status(status: &RuntimeStatus) -> String {
    let at = status
        .focus
        .as_ref()
        .map(|focus| format!("\n\n## Where\nThe user is at {focus}: relative paths you read start there."))
        .unwrap_or_default();
    let devices =
        status.devices.as_ref().map(|devices| format!("\n\n<devices>\n{devices}\n</devices>")).unwrap_or_default();
    let section = |title: &str, body: &Option<String>| {
        body.as_ref().map(|body| format!("\n\n## {title}\n{body}")).unwrap_or_default()
    };
    let approvals = section("Waiting for the user's approval", &status.approvals);
    let alerts = section("Recent alerts", &status.alerts);
    format!(
        "<runtime_status>\nToday is {}.{at}{devices}\n\n## Tasks\n{}\n\n## Principal\n{}{approvals}{alerts}\n</runtime_status>",
        status.today, status.tasks, status.principal
    )
}

/// Put the turn's status after what the message says (and any memories the valve recalled),
/// so `conversation_slice`, which reads a message's first block, leaves it out.
pub(super) fn attach_status(message: &mut Message, status: String) {
    if let Message::User(user) = message {
        user.content.push(ContentBlock::text(status));
    }
}

/// What chat is asked to tell the user, as the note its turn begins with.
pub(super) fn stimulus_message(
    prompts: &crate::prompt_book::PromptBook,
    agent_name: &str,
    stimulus: &Stimulus,
) -> Message {
    super::history::harness_note(&stimulus_note(prompts, agent_name, stimulus))
}

/// The words of that note, from the `chat-stimulus` prompt.
/// `[tN]` citations are for the Principal's review of a worker's report (decision D87); the
/// user opens the report and its evidence beneath the bubble instead (decision D114), so chat
/// is never shown them.
fn stimulus_note(prompts: &crate::prompt_book::PromptBook, agent_name: &str, stimulus: &Stimulus) -> String {
    let facts: String =
        stimulus.must_convey.iter().map(|fact| format!("- {}", without_citations(fact))).collect::<Vec<_>>().join("\n");
    let headline = without_citations(&stimulus.headline);
    let mut ask =
        stimulus.ask_user.as_ref().map(|ask| format!("\nAsk the user: {}", without_citations(ask))).unwrap_or_default();
    // What `ask_chairman` named the decision as (decision D220): chat says why it is theirs.
    if let Some(matter) = stimulus.category {
        ask.push_str(&format!("\nIt is the user's to decide, as it concerns {}.", matter.told()));
    }
    // The choices ride with the question (decision D144): `chat-stimulus` keeps the placeholders
    // a version of the user's was saved with. The board draws them as cards beneath the reply, but
    // the terminal and Telegram show the same words with nothing beneath: the reply names each one
    // and never points at a button.
    if !stimulus.choices.is_empty() {
        ask.push_str(CHOICES_NOTE);
        for choice in &stimulus.choices {
            ask.push_str(&format!("\n- {}", choice_line(choice)));
        }
    }
    let attached = !stimulus.task_ids.is_empty() || !stimulus.artifacts.is_empty() || stimulus.vault_ref.is_some();
    let vault_note = if attached {
        "\nThe full report, notes, and evidence are attached beneath your message for the user to open.".to_string()
    } else {
        String::new()
    };
    prompts.render(
        "chat-stimulus",
        &[
            ("kind", stimulus.kind.as_str()),
            ("activation", stimulus.activation.as_str()),
            ("headline", headline.as_str()),
            ("facts", &facts),
            ("ask", &ask),
            ("vault_note", &vault_note),
            ("agent_name", agent_name),
        ],
    )
}

/// What the Principal asked chat to tell, in its own words (decision D133): what the user is told
/// when the chat model could not phrase it, or would have skipped what they have to hear.
pub(super) fn stimulus_text(stimulus: &Stimulus) -> String {
    let facts: Vec<String> = stimulus
        .must_convey
        .iter()
        .map(|fact| without_citations(fact).trim().to_string())
        .filter(|fact| !fact.is_empty())
        .collect();
    let facts = match facts.as_slice() {
        [one] => one.clone(),
        several => several.iter().map(|fact| format!("- {fact}")).collect::<Vec<_>>().join("\n"),
    };
    let ask = stimulus.ask_user.as_deref().map(without_citations).unwrap_or_default();
    let choices: Vec<String> = stimulus.choices.iter().map(|choice| format!("- {}", choice_line(choice))).collect();
    let parts = [without_citations(&stimulus.headline), facts, ask, choices.join("\n")];
    let parts: Vec<&str> = parts.iter().map(|part| part.trim()).filter(|part| !part.is_empty()).collect();
    parts.join("\n\n")
}

/// What heads the choices in chat's note (decision D144).
const CHOICES_NOTE: &str = "\nThe choices the user picks from (the board shows them beneath your message; in the terminal \
                            and Telegram your words are all they see, so name each one and never write \"click\", \
                            \"tap\", or \"the buttons below\"):";

/// A choice in a line, as chat's note and the plain fallback name it: its label, whether it is
/// the one recommended, and its trade-off.
fn choice_line(choice: &crate::principal::DecisionChoice) -> String {
    let mut line = without_citations(&choice.label);
    if choice.recommended {
        line.push_str(" (recommended)");
    }
    if let Some(description) = choice.description.as_deref().filter(|d| !d.trim().is_empty()) {
        line.push_str(&format!(": {}", without_citations(description)));
    }
    line
}

/// Whether the user has to hear it whatever the conversation says already: a question only they
/// can answer, a decision with choices to pick from (decision D144), or the answer of a task
/// nobody reviews, which comes to them nowhere else.
pub(super) fn must_be_told(stimulus: &Stimulus) -> bool {
    stimulus.direct.is_some() || stimulus.asks_user()
}

/// What chat read in a turn, in brief, for the Principal.
pub(super) fn gathered(seen: &[AgentEvent]) -> String {
    let lines: Vec<String> = seen
        .iter()
        .filter_map(|event| match event {
            AgentEvent::ToolExecutionEnd { tool_name, output, .. } => {
                Some(format!("- {tool_name}: {}", clip(&nypi_ai::text_of(&output.content), GATHERED_CHARS)))
            }
            _ => None,
        })
        .collect();
    lines.join("\n")
}

pub(super) fn clip(text: &str, chars: usize) -> String {
    if text.chars().count() <= chars {
        return text.to_string();
    }
    format!("{}… [cut]", text.chars().take(chars).collect::<String>())
}

/// How the prompts name the user: "Ana's", or "the user's" without a name.
pub(super) fn user_ref(settings: &Settings) -> String {
    match &settings.user_name {
        Some(name) => format!("{name}'s"),
        None => "the user's".to_string(),
    }
}

/// Chat's charter and who Lucia is: the head of its system prompt.
pub(super) struct BasePrompt {
    pub(super) book: crate::prompt_book::PromptBook,
    pub(super) agent_name: String,
    pub(super) user_ref: String,
    /// Lucia's `self.md`, read again at every turn like the charter, so a lesson written since
    /// the last turn is in the next one's prompt (decision D131).
    pub(super) self_file: std::path::PathBuf,
}

impl BasePrompt {
    pub(super) fn render_checked(&self, name: &str) -> (String, Option<String>) {
        let (rendered, warning) = self
            .book
            .render_checked(name, &[("agent_name", self.agent_name.as_str()), ("user_ref", self.user_ref.as_str())]);
        let mut prompt = rendered.trim().to_string();
        prompt.push_str(&self_section(&self.self_file));
        (prompt, warning)
    }
}

/// The `<self>` section of a plane's system prompt, from `self.md` as it reads now: empty when
/// there is none. The same text gives the same section, so the cached prompt holds until the
/// file changes.
pub(crate) fn self_section(file: &std::path::Path) -> String {
    let text = std::fs::read_to_string(file).unwrap_or_default();
    match text.trim() {
        "" => String::new(),
        text => format!("\n\n<self>\n{text}\n</self>"),
    }
}

/// A task's result as chat's context holds it: the user has seen the report already.
pub(super) fn settled_note(status: &crate::status::RunStatus, answer: &str) -> Message {
    let mut answer: String = answer.trim().to_string();
    if answer.chars().count() > RESULT_CONTEXT_CHARS {
        answer =
            format!("{}… [cut; the user saw all of it]", answer.chars().take(RESULT_CONTEXT_CHARS).collect::<String>());
    }
    super::history::harness_note(&format!(
        "[task result, already shown to the user · {}: {}]\n{answer}",
        status.kind.label(),
        status.text
    ))
}

/// Text with its `[tN]` citations taken out, and the space before each.
pub(super) fn without_citations(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("[t") {
        let after = &rest[at + 2..];
        let digits = after.chars().take_while(char::is_ascii_digit).count();
        if digits > 0 && after[digits..].starts_with(']') {
            out.push_str(rest[..at].trim_end_matches(' '));
            rest = &after[digits + 1..];
        } else {
            out.push_str(&rest[..at + 2]);
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(tasks: &str, principal: &str) -> String {
        render_runtime_status(&RuntimeStatus {
            today: "2026-11-23 Monday".into(),
            focus: Some("/work/site".into()),
            devices: None,
            tasks: tasks.into(),
            principal: principal.into(),
            approvals: None,
            alerts: None,
        })
    }

    /// The system prompt holds nothing that changes from turn to turn (decision D113): tasks
    /// starting and the Principal waking change only the status a turn's message carries.
    #[test]
    fn the_system_prompt_stays_the_same_while_the_work_changes() {
        let home = tempfile::tempdir().unwrap();
        let base = BasePrompt {
            book: crate::prompt_book::PromptBook::new(&crate::config::Paths { home: home.path().to_path_buf() }),
            agent_name: "Lucia".into(),
            user_ref: "the user's".into(),
            self_file: home.path().join("self.md"),
        };
        std::fs::write(home.path().join("self.md"), "I keep things short.\n").unwrap();
        let (before, warning) = stable_prompt(&base, "chat", None);
        assert!(warning.is_none());
        let idle = status("Idle.", "idle");
        let busy = status("- t-1 working: count the files", "active: a-1 (user signal)");
        let (after, _) = stable_prompt(&base, "chat", None);
        assert_eq!(before, after);
        assert!(before.contains("<self>\nI keep things short.\n</self>"), "{before}");
        // The charter names the status's parts; their contents are never in it.
        for volatile in ["Today is", "## Where\n", "<devices>\n", "## Tasks\n", "## Principal\n", "</runtime_status>"] {
            assert!(!before.contains(volatile), "{volatile} in {before}");
        }
        assert_ne!(idle, busy);
        assert!(
            busy.starts_with("<runtime_status>\nToday is 2026-11-23 Monday.\n\n## Where\nThe user is at /work/site")
        );
        assert!(
            busy.contains("## Tasks\n- t-1 working") && busy.ends_with("active: a-1 (user signal)\n</runtime_status>")
        );
    }

    fn with_choices() -> Stimulus {
        Stimulus {
            activation: "a-1".into(),
            kind: "question".into(),
            headline: "The importer fix is ready [t2]".into(),
            must_convey: vec!["Tests pass on nypi/fix-importer [t4].".into()],
            choices: vec![
                crate::principal::DecisionChoice {
                    label: "Merge it".into(),
                    reply: "Merge nypi/fix-importer into main.".into(),
                    description: Some("All 212 tests pass [t4].".into()),
                    recommended: true,
                },
                crate::principal::DecisionChoice {
                    label: "Not now".into(),
                    reply: "Keep the branch for now.".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        }
    }

    /// Chat is told the choices, each named and the recommendation marked, never `[tN]`, and that
    /// its words must stand without the board's cards: no "click the button below" (decision D144).
    #[test]
    fn a_stimulus_with_choices_names_them_and_never_points_at_buttons() {
        let home = tempfile::tempdir().unwrap();
        let book = crate::prompt_book::PromptBook::new(&crate::config::Paths { home: home.path().to_path_buf() });
        let note = stimulus_note(&book, "Lucia", &with_choices());
        assert!(note.contains("The choices the user picks from (the board shows them beneath your message; in the terminal and Telegram your words are all they see"), "{note}");
        assert!(note.contains("never write \"click\", \"tap\", or \"the buttons below\"):\n- Merge it"), "{note}");
        assert!(note.contains("never tell them to click, tap, or use buttons"), "{note}");
        assert!(note.contains("\n- Merge it (recommended): All 212 tests pass.\n- Not now"), "{note}");
        assert!(!note.contains("[t2]") && !note.contains("[t4]"), "{note}");
        let plain = stimulus_note(&book, "Lucia", &Stimulus { choices: Vec::new(), ..with_choices() });
        assert!(!plain.contains("The choices the user picks from"), "{plain}");
        // What `ask_chairman` named the decision as is said to chat (decision D220).
        assert!(!note.contains("It is the user's to decide"), "{note}");
        let money = Some(crate::principal::ChairmanMatter::Money);
        let asked = stimulus_note(&book, "Lucia", &Stimulus { category: money, ..with_choices() });
        assert!(
            asked.contains("It is the user's to decide, as it concerns money or a commercial commitment."),
            "{asked}"
        );
    }

    /// The plain words, for a channel with no buttons or a phrasing that failed, name the choices,
    /// and a decision is never skipped (decision D144).
    #[test]
    fn a_decision_is_told_plainly_with_its_choices_and_never_skipped() {
        let stimulus = with_choices();
        assert_eq!(
            stimulus_text(&stimulus),
            "The importer fix is ready\n\nTests pass on nypi/fix-importer.\n\n- Merge it (recommended): All 212 \
             tests pass.\n- Not now"
        );
        assert!(must_be_told(&stimulus));
        assert!(!must_be_told(&Stimulus { choices: Vec::new(), ..stimulus }));
    }

    #[test]
    fn citations_never_reach_chat() {
        assert_eq!(
            without_citations("The tests pass [t3] and the build too [t12]."),
            "The tests pass and the build too."
        );
        assert_eq!(without_citations("arr[t] and [tx] stay"), "arr[t] and [tx] stay");
    }
}
