//! What waits on the user (decision D102), at the top of the conversation: a tool call to allow
//! or refuse, a machine or browser asking to join, a task that asked something or stopped, an
//! alert. Each card says what it is in plain words and carries its answer, so the user acts where
//! they look. A deep link (`?approval=<id>`, `?join=<code>`) brings its card into view, marked.

use leptos::prelude::*;
use leptos_router::hooks::use_query_map;
use nypi_board_proto::{Action, InboxItem};

use crate::format::{self, capitalize};
use crate::parts::task_href;
use crate::{Board, api};

/// The card a deep link points at, if any.
fn pointed(query: &leptos_router::params::ParamsMap, item: &InboxItem) -> bool {
    match item {
        InboxItem::Approval { id, .. } => query.get("approval").as_deref() == Some(id.as_str()),
        InboxItem::Join { code, .. } => query.get("join").as_deref() == Some(code.as_str()),
        InboxItem::Blocked { task, .. } | InboxItem::Stuck { task, .. } => {
            query.get("task").as_deref() == Some(task.id.as_str())
        }
        InboxItem::Alert { .. } => false,
    }
}

#[component]
pub fn NeedsYou() -> impl IntoView {
    let board = expect_context::<Board>();
    let items = Memo::new(move |_| board.now.with(|n| n.inbox.clone()));
    view! {
        <Show when=move || items.with(|items| !items.is_empty())>
            <section class="needs" aria-label="Needs you">
                <h2 class="needs-head">
                    <span class="spark" aria-hidden="true"></span>
                    {move || match items.with(Vec::len) {
                        1 => "One thing needs you".to_string(),
                        n => format!("{n} things need you"),
                    }}
                </h2>
                <For each=move || items.get() key=InboxItem::key let:item>
                    <NeedCard item/>
                </For>
            </section>
        </Show>
    }
}

#[component]
fn NeedCard(item: InboxItem) -> impl IntoView {
    let board = expect_context::<Board>();
    let query = use_query_map();
    let busy = RwSignal::new(false);
    let key = item.key();
    let marked = {
        let item = item.clone();
        Memo::new(move |_| query.with(|q| pointed(q, &item)))
    };
    let element = NodeRef::<leptos::html::Article>::new();
    Effect::new(move |_| {
        if marked.get()
            && let Some(element) = element.get()
        {
            element.scroll_into_view();
        }
    });
    let acknowledge = move |key: String| {
        busy.set(true);
        api::act(board, Action::Acknowledge { key }, move |_| busy.set(false));
    };
    let body = match item {
        InboxItem::Approval { id, agent, tool, summary, reason, task, since, .. } => {
            let denying = RwSignal::new(false);
            let why = RwSignal::new(String::new());
            let approve = {
                let id = id.clone();
                move |_| {
                    busy.set(true);
                    api::act(board, Action::Approve { id: id.clone() }, move |ok| busy.set(ok));
                }
            };
            let deny = move |_| {
                let reason = Some(why.get_untracked()).filter(|r| !r.trim().is_empty());
                busy.set(true);
                api::act(board, Action::Deny { id: id.clone(), reason }, move |ok| busy.set(ok));
            };
            view! {
                <div class="need-top">
                    <span class="need-kind">"Allow this?"</span>
                    <span class="need-age">{move || format::since(&since, board.clock.get())}</span>
                </div>
                <p class="need-title">{capitalize(&agent)} " wants to " <b>{crate::flight::tool_words(&tool).to_lowercase()}</b> {(crate::flight::tool_words(&tool) == "Used").then(|| format!(" {tool}"))}</p>
                <pre class="need-command">{summary}</pre>
                {(!reason.is_empty()).then(|| view! { <p class="need-why">{reason.clone()}</p> })}
                {task.map(|t| view! { <a class="need-link" href=task_href(&t.id)>"For: " {t.goal}</a> })}
                <Show
                    when=move || denying.get()
                    fallback=move || {
                        let approve = approve.clone();
                        view! {
                            <div class="need-actions">
                                <button class="primary" on:click=approve disabled=move || busy.get()>"Allow"</button>
                                <button on:click=move |_| denying.set(true) disabled=move || busy.get()>"Don't allow…"</button>
                            </div>
                        }
                    }
                >
                    <div class="need-actions deny">
                        <input
                            type="text"
                            placeholder="Why not? Lucia reads this"
                            prop:value=move || why.get()
                            on:input=move |ev| why.set(event_target_value(&ev))
                        />
                        <button class="danger" on:click=deny.clone() disabled=move || busy.get()>"Don't allow"</button>
                        <button class="quiet" on:click=move |_| denying.set(false)>"Back"</button>
                    </div>
                </Show>
            }
            .into_any()
        }
        InboxItem::Join { asker, name, system, from, code, expires, .. } => {
            let answer = move |action: Action| {
                busy.set(true);
                api::act(board, action, move |ok| busy.set(ok));
            };
            let (admit, exec_only, refuse) = (code.clone(), code.clone(), code.clone());
            let browser = asker == "browser";
            let who = if browser { "A browser".to_string() } else { name.clone() };
            let spaced = if code.len() == 6 { format!("{} {}", &code[..3], &code[3..]) } else { code.clone() };
            view! {
                <div class="need-top">
                    <span class="need-kind">{if browser { "A browser asks to see this" } else { "A computer asks to join" }}</span>
                    <span class="need-age" title="The request ends then">{move || format!("ends {}", format::ago(&expires, board.clock.get()))}</span>
                </div>
                <p class="need-title">{who} <span class="muted">" · " {system} " · from " {from}</span></p>
                <p class="need-code" aria-label="Its code">{spaced}</p>
                <p class="need-why">"Let it in only if this is the code on its screen."</p>
                <div class="need-actions">
                    <button class="primary" on:click=move |_| answer(Action::Admit { code: admit.clone(), exec_only: false }) disabled=move || busy.get()>
                        {if browser { "Let it in" } else { "Admit as my computer" }}
                    </button>
                    {(!browser).then(|| view! {
                        <button on:click=move |_| answer(Action::Admit { code: exec_only.clone(), exec_only: true }) disabled=move || busy.get()
                            title="It only carries out work; it cannot talk to Lucia">"Only to run work"</button>
                    })}
                    <button class="danger-quiet" on:click=move |_| answer(Action::Refuse { code: refuse.clone() }) disabled=move || busy.get()>"Refuse"</button>
                </div>
            }
            .into_any()
        }
        InboxItem::Blocked { task, question, since } => view! {
            <div class="need-top">
                <span class="need-kind">"Lucia asks"</span>
                <span class="need-age">{move || format::ago(&since, board.clock.get())}</span>
            </div>
            <p class="need-title">{if question.is_empty() { "She is waiting for you.".to_string() } else { question }}</p>
            <a class="need-link" href=task_href(&task.id)>"For: " {task.goal.clone()}</a>
            <div class="need-actions">
                <a class="button primary" href=task_href(&task.id)>"See the task"</a>
                <button class="quiet" on:click=move |_| acknowledge(key.clone()) disabled=move || busy.get()>"Dismiss"</button>
            </div>
            <p class="need-why">"Answer her below: the conversation goes on with you."</p>
        }
        .into_any(),
        InboxItem::Stuck { task, state, note, since } => view! {
            <div class="need-top">
                <span class="need-kind bad">{if state == "stalled" { "Stopped moving".to_string() } else { capitalize(&state) }}</span>
                <span class="need-age">{move || format::ago(&since, board.clock.get())}</span>
            </div>
            <p class="need-title">{task.goal.clone()}</p>
            {(!note.is_empty()).then(|| view! { <p class="need-why">{note.clone()}</p> })}
            <div class="need-actions">
                <a class="button" href=task_href(&task.id)>"See the task"</a>
                <button class="quiet" on:click=move |_| acknowledge(key.clone()) disabled=move || busy.get()>"Dismiss"</button>
            </div>
        }
        .into_any(),
        InboxItem::Alert { level, message, since, .. } => view! {
            <div class="need-top">
                <span class=format!("need-kind {}", if level == "error" { "bad" } else { "" })>{if level == "error" { "Something went wrong" } else { "Worth knowing" }}</span>
                <span class="need-age">{move || format::ago(&since, board.clock.get())}</span>
            </div>
            <p class="need-title">{message}</p>
            <div class="need-actions">
                <button class="quiet" on:click=move |_| acknowledge(key.clone()) disabled=move || busy.get()>"Dismiss"</button>
            </div>
        }
        .into_any(),
    };
    view! {
        <article class="need" node_ref=element class:marked=move || marked.get() class:busy=move || busy.get()>
            {body}
        </article>
    }
}
