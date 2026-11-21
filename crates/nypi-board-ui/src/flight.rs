//! A reply being written, as every screen shows it (decisions D101 and D102): the reasoning as a
//! calm pulse that opens on a click to the thoughts as they come, each tool call as one quiet line
//! with what it did in plain words, and the reply itself streaming in with a caret. It follows a
//! flight (`PlaneLive`) that the live stream keeps current piece by piece.

use leptos::prelude::*;
use nypi_board_proto::{PlaneLive, ToolLive};

use crate::format::{markdown, seconds};

/// What a tool does, in the user's words.
pub fn tool_words(name: &str) -> &'static str {
    match name {
        "read" | "vault_read" => "Read",
        "ls" | "find" | "vault_list" => "Looked through",
        "grep" | "vault_search" => "Searched",
        "bash" => "Ran",
        "edit" | "write" | "vault_write" | "vault_edit" => "Wrote",
        "memory" | "recall" => "Remembered",
        "http_request" | "web_fetch" | "fetch" => "Fetched",
        "web_search" => "Searched the web for",
        "tasks_inspect" | "task_status" | "inspect_task_evidence" => "Checked on",
        "start_task" | "delegate" => "Started a task:",
        "signal_principal" => "Handed on for planning:",
        "stimulate_chat" => "Asked to tell you:",
        "goals" | "goal_update" => "Updated a goal:",
        "schedule" => "Scheduled",
        "conclude_activation" => "Concluded:",
        _ => "Used",
    }
}

/// One tool call, as a line.
#[component]
pub fn ToolLine(tool: ToolLive) -> impl IntoView {
    let ToolLive { name, summary, status, duration_ms, .. } = tool;
    let words = tool_words(&name);
    let shown = if words == "Used" { name.clone() } else { String::new() };
    let mark = match status.as_str() {
        "running" => view! { <span class="tool-spin" aria-label="Under way"></span> }.into_any(),
        "failed" => view! { <span class="tool-mark bad" aria-label="Failed">"✕"</span> }.into_any(),
        _ => view! { <span class="tool-mark good" aria-label="Done">"✓"</span> }.into_any(),
    };
    view! {
        <li class=format!("tool-line {status}") title=name.clone()>
            {mark}
            <span class="tool-words">{words}</span>
            {(!shown.is_empty()).then(|| view! { <code class="tool-name">{shown.clone()}</code> })}
            <span class="tool-summary">{summary}</span>
            {duration_ms.map(|ms| view! { <span class="tool-took">{seconds(ms)}</span> })}
        </li>
    }
}

/// Reasoning, closed by default: a pulse while it is being written, a quiet line after, and
/// the thoughts themselves on a click.
#[component]
pub fn Thoughts(#[prop(into)] text: Signal<String>, #[prop(into)] now: Signal<bool>) -> impl IntoView {
    let open = RwSignal::new(false);
    let label = move || match (now.get(), open.get()) {
        (true, false) => "Thinking",
        (true, true) => "Thinking — hide",
        (false, false) => "Thought it through",
        (false, true) => "Hide the thoughts",
    };
    view! {
        <Show when=move || now.get() || !text.with(|t| t.trim().is_empty())>
            <div class="thoughts" class:open=move || open.get() class:now=move || now.get()>
                <button type="button" class="thoughts-toggle" aria-expanded=move || open.get().to_string() on:click=move |_| open.update(|o| *o = !*o)>
                    <span class="thinking-pulse" aria-hidden="true"><i></i><i></i><i></i></span>
                    <span>{label}</span>
                </button>
                <Show when=move || open.get()>
                    <div class="thoughts-text md" inner_html=move || markdown(&text.get())></div>
                </Show>
            </div>
        </Show>
    }
}

/// A reply under way: its thoughts, its tool calls, and the text so far.
#[component]
pub fn FlightView(#[prop(into)] live: Signal<Option<PlaneLive>>) -> impl IntoView {
    let thinking = Signal::derive(move || live.with(|l| l.as_ref().map(|l| l.thinking.clone()).unwrap_or_default()));
    let thinking_now = Signal::derive(move || {
        live.with(|l| {
            l.as_ref()
                .is_some_and(|l| l.thinking_now || (l.step == "Thinking" && l.text.is_empty() && l.tools.is_empty()))
        })
    });
    let tools = Memo::new(move |_| live.with(|l| l.as_ref().map(|l| l.tools.clone()).unwrap_or_default()));
    // An older hub sends only the end of the text.
    let text = Memo::new(move |_| {
        live.with(|l| {
            l.as_ref().map(|l| if l.text.is_empty() { l.tail.clone() } else { l.text.clone() }).unwrap_or_default()
        })
    });
    view! {
        <div class="flight">
            <Thoughts text=thinking now=thinking_now/>
            <Show when=move || tools.with(|t| !t.is_empty())>
                <ul class="tool-lines">
                    <For each=move || tools.get() key=|tool| (tool.call_id.clone(), tool.status.clone()) let:tool>
                        <ToolLine tool/>
                    </For>
                </ul>
            </Show>
            <Show when=move || text.with(|t| !t.trim().is_empty())>
                <div class="md reply-text streaming" inner_html=move || markdown(&text.get())></div>
            </Show>
        </div>
    }
}
