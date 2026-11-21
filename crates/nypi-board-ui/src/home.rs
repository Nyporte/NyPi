//! Lucia (decision D102): the screen the workspace opens on. What needs the user comes first;
//! then the conversation, with her reply streaming in as she writes it (her reasoning a calm
//! pulse until it is opened, each lookup one quiet line), what she is planning in the background
//! one line under it that opens to the plan as it is written, and the box to talk to her, saying
//! where the user speaks from. On a wide screen a rail beside it shows what is under way.

use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::hooks::use_query_map;
use nypi_board_proto::{Action, ChatTurn, ChatView, LiveEvent, Step};

use crate::flight::{FlightView, Thoughts, tool_words};
use crate::format::{self, markdown};
use crate::needs::NeedsYou;
use crate::parts::{self, activation_href, describe, task_href};
use crate::{Board, api};

#[component]
pub fn HomePage() -> impl IntoView {
    let board = expect_context::<Board>();
    let chat = RwSignal::new(None::<ChatView>);
    let failed = RwSignal::new(None::<String>);
    spawn_local(async move {
        match api::get::<ChatView>(board, "/api/chat").await {
            Ok(found) => {
                api::show_plane(board, found.live.clone(), "chat");
                chat.set(Some(found));
                to_bottom(true);
            }
            Err(error) => failed.set(Some(error)),
        }
    });
    api::live(board, "/api/live?chat=1", move |event| match event {
        LiveEvent::Chat { chat: found } => {
            let follow = near_bottom();
            api::show_plane(board, found.live.clone(), "chat");
            chat.set(Some(*found));
            to_bottom(follow);
        }
        LiveEvent::PlaneDelta { plane, .. } | LiveEvent::PlaneTool { plane, .. } if plane == "chat" => {
            to_bottom(near_bottom())
        }
        LiveEvent::Plane { live } if live.plane == "chat" => to_bottom(near_bottom()),
        _ => {}
    });
    let turns = Memo::new(move |_| {
        chat.with(|c| {
            c.as_ref().map(|c| c.turns.iter().filter(|t| !t.skipped).cloned().collect::<Vec<_>>()).unwrap_or_default()
        })
    });
    let chat_on = Memo::new(move |_| board.now.with(|n| n.planes.chat.on));
    let composer = NodeRef::<leptos::html::Textarea>::new();
    // "/" or ⌘K anywhere puts the cursor in the box.
    let keys = window_event_listener(leptos::ev::keydown, move |ev: web_sys::KeyboardEvent| {
        let typing = ev
            .target()
            .and_then(|t| wasm_bindgen::JsCast::dyn_into::<web_sys::Element>(t).ok())
            .is_some_and(|e| matches!(e.tag_name().as_str(), "INPUT" | "TEXTAREA"));
        if ((ev.key() == "/" && !typing) || (ev.key() == "k" && (ev.meta_key() || ev.ctrl_key())))
            && let Some(element) = composer.get()
        {
            ev.prevent_default();
            let _ = element.focus();
        }
    });
    on_cleanup(move || keys.remove());
    view! {
        <div class="home">
            <div class="conversation">
                <NeedsYou/>
                {move || failed.get().map(|error| view! { <p class="empty">"The conversation could not be read: " {error}</p> })}
                <ol class="thread" aria-label="The conversation">
                    {move || match (chat.with(Option::is_some), turns.with(Vec::is_empty), chat_on.get()) {
                        (false, _, _) if failed.with(Option::is_none) => Some(view! { <li class="thread-note">"Opening the conversation…"</li> }.into_any()),
                        (true, true, true) => Some(view! {
                            <li class="welcome">
                                <img src="/assets/icon.svg" alt="" width="56" height="56"/>
                                <h1>"Hello. What should we work on?"</h1>
                                <p>"Ask Lucia anything, or hand her something to get done. She answers here, and keeps working while you are away."</p>
                            </li>
                        }.into_any()),
                        (true, true, false) => Some(view! {
                            <li class="welcome">
                                <h1>"The conversation shows here"</h1>
                                <p>"With a chat model set (" <code>"chat.model"</code> " in settings), Lucia answers at once and the conversation appears on this page. Until then, what she works on is under Work."</p>
                            </li>
                        }.into_any()),
                        _ => None,
                    }}
                    <For each=move || turns.get() key=|turn| (turn.turn_id.clone(), parts::content_key(turn)) let:turn>
                        <Turn turn/>
                    </For>
                    <Show when=move || board.chat_live.with(Option::is_some)>
                        <li class="turn">
                            <div class="lucia">
                                <div class="speaker">
                                    "Lucia"
                                    {move || board.chat_live.with(|l| l.as_ref().filter(|l| l.origin.starts_with("the Principal")).map(|_| view! { <span class="turn-tag">"update"</span> }))}
                                </div>
                                <FlightView live=board.chat_live/>
                            </div>
                        </li>
                    </Show>
                </ol>
                <Planning/>
                <Composer composer/>
            </div>
            <aside class="rail" aria-label="Under way">
                <Rail/>
            </aside>
        </div>
    }
}

fn near_bottom() -> bool {
    let Some(window) = web_sys::window() else { return false };
    let height = window.document().and_then(|d| d.document_element()).map_or(0, |e| e.scroll_height()) as f64;
    let seen = window.scroll_y().unwrap_or(0.0) + window.inner_height().ok().and_then(|h| h.as_f64()).unwrap_or(0.0);
    height - seen < 320.0
}

/// Scroll to the newest words once the page has drawn them, unless a deep link points elsewhere.
fn to_bottom(go: bool) {
    let pointed = web_sys::window()
        .and_then(|w| w.location().search().ok())
        .is_some_and(|s| s.contains("turn=") || s.contains("approval=") || s.contains("join="));
    if go && !pointed {
        request_animation_frame(|| {
            if let Some(window) = web_sys::window() {
                window.scroll_to_with_x_and_y(0.0, 1e9);
            }
        });
    }
}

/// When something happened: the time today, else the day and the time.
fn happened(time: &str, clock: f64) -> String {
    let day = format::day(time, clock);
    if day == "Today" { format::clock_time(time) } else { format!("{day} {}", format::clock_time(time)) }
}

/// One exchange: what the user said (and where from), and Lucia's reply, with how she arrived
/// at it a click away.
#[component]
fn Turn(turn: ChatTurn) -> impl IntoView {
    let board = expect_context::<Board>();
    let query = use_query_map();
    let ChatTurn {
        turn_id,
        at,
        focus,
        user_text,
        stimulus,
        recalled_memories,
        thinking,
        tool_calls,
        signals,
        reply_text,
        ..
    } = turn;
    let marked = {
        let turn_id = turn_id.clone();
        Memo::new(move |_| query.with(|q| q.get("turn").as_deref() == Some(turn_id.as_str())))
    };
    let element = NodeRef::<leptos::html::Li>::new();
    Effect::new(move |_| {
        if marked.get()
            && let Some(element) = element.get()
        {
            element.scroll_into_view();
        }
    });
    let has_how =
        !thinking.trim().is_empty() || !tool_calls.is_empty() || !signals.is_empty() || !recalled_memories.is_empty();
    let how = has_how.then(|| {
        let count = tool_calls.len();
        let summary = match (count, signals.len()) {
            (0, 0) => "How she answered".to_string(),
            (n, 0) => format!("Looked at {n} thing{}", if n == 1 { "" } else { "s" }),
            (0, _) => "Handed on for planning".to_string(),
            (n, _) => format!("Looked at {n} thing{}, handed on for planning", if n == 1 { "" } else { "s" }),
        };
        let thinking = Signal::stored(thinking.clone());
        view! {
            <details class="how">
                <summary>{summary}</summary>
                <Thoughts text=thinking now=Signal::stored(false)/>
                {(!recalled_memories.is_empty()).then(|| view! {
                    <div class="how-part">
                        <h4>"Remembered"</h4>
                        <ul class="plain-list">{recalled_memories.iter().map(|m| view! { <li>{m.clone()}</li> }).collect_view()}</ul>
                    </div>
                })}
                {(!tool_calls.is_empty()).then(|| view! {
                    <ul class="tool-lines">
                        {tool_calls.iter().map(|call| {
                            let status = if call.is_error || call.timed_out { "failed" } else { "ok" };
                            let words = tool_words(&call.name);
                            view! {
                                <li class=format!("tool-line {status}")>
                                    <details>
                                        <summary>
                                            <span class=format!("tool-mark {}", if status == "ok" { "good" } else { "bad" })>{if status == "ok" { "✓" } else { "✕" }}</span>
                                            <span class="tool-words">{words}</span>
                                            {(words == "Used").then(|| view! { <code class="tool-name">{call.name.clone()}</code> })}
                                            <span class="tool-summary">{call.arguments.split_whitespace().collect::<Vec<_>>().join(" ")}</span>
                                            {call.timed_out.then(|| view! { <span class="tag warn">"ran out of time"</span> })}
                                            <span class="tool-took">{format::seconds(call.duration_ms)}</span>
                                        </summary>
                                        <pre class="tool-output">{if call.output.is_empty() { "(nothing)".to_string() } else { call.output.clone() }}</pre>
                                    </details>
                                </li>
                            }
                        }).collect_view()}
                    </ul>
                })}
                {(!signals.is_empty()).then(|| view! {
                    <ul class="plain-list handed">
                        {signals.iter().map(|signal| view! {
                            <li>
                                "Handed on: " <b>{signal.topic.clone()}</b>
                                {(!signal.activation.is_empty()).then(|| view! { " · " <a href=activation_href(&signal.activation)>"see the plan"</a> })}
                            </li>
                        }).collect_view()}
                    </ul>
                })}
            </details>
        }
    });
    let update = stimulus.as_ref().map(|s| (s.headline.clone(), s.activation.clone()));
    view! {
        <li class="turn" class:marked=move || marked.get() node_ref=element id=format!("turn-{turn_id}")>
            {user_text.filter(|t| !t.trim().is_empty()).map(|text| view! {
                <div class="you">
                    <div class="bubble md" inner_html=markdown(&text)></div>
                    <div class="you-meta">
                        {focus.clone().map(|f| view! { <span class="place" title="Where you were">{f}</span> })}
                        <time title=at.clone()>{happened(&at, board.clock.get_untracked())}</time>
                    </div>
                </div>
            })}
            {(!reply_text.trim().is_empty()).then(|| view! {
                <div class="lucia">
                    <div class="speaker">
                        "Lucia"
                        {update.clone().map(|(headline, activation)| view! {
                            <span class="turn-tag" title=headline.clone()>"update"</span>
                            {(!activation.is_empty()).then(|| view! { <a class="speaker-link" href=activation_href(&activation)>"why"</a> })}
                        })}
                        <time title=at.clone()>{
                            let at = at.clone();
                            move || happened(&at, board.clock.get())
                        }</time>
                    </div>
                    <div class="md reply-text" inner_html=markdown(&reply_text)></div>
                    {how}
                </div>
            })}
        </li>
    }
}

/// What Lucia is planning in the background, one line under the conversation, opening to the plan
/// as it is written.
#[component]
fn Planning() -> impl IntoView {
    let board = expect_context::<Board>();
    let open = RwSignal::new(false);
    let topic = Memo::new(move |_| {
        let live = board.principal_live.with(|l| l.as_ref().map(|l| (l.id.clone(), l.origin.clone())));
        live.or_else(|| board.now.with(|n| n.planes.principal.active.as_ref().map(|a| (a.id.clone(), a.topic.clone()))))
    });
    view! {
        {move || topic.get().map(|(id, origin)| {
            let words = origin.split(" · ").last().unwrap_or(&origin).to_string();
            view! {
                <div class="planning" class:open=move || open.get()>
                    <button type="button" class="planning-line" on:click=move |_| open.update(|o| *o = !*o) aria-expanded=move || open.get().to_string()>
                        <span class="thinking-pulse" aria-hidden="true"><i></i><i></i><i></i></span>
                        <span>"Planning in the background: " <b>{words}</b></span>
                    </button>
                    <a class="planning-link" href=activation_href(&id)>"Open"</a>
                    <Show when=move || open.get()>
                        <FlightView live=board.principal_live/>
                    </Show>
                </div>
            }
        })}
    }
}

/// The places the user can speak from: the hub itself, the connected devices, and the places of
/// earlier messages.
fn places(board: Board) -> Vec<(Option<String>, String)> {
    let mut places: Vec<(Option<String>, String)> = Vec::new();
    board.now.with(|n| {
        for device in n.devices.iter().filter(|d| d.connected) {
            places.push((Some(device.name.clone()), "~".into()));
        }
    });
    places
}

/// The box to talk to Lucia: Enter sends, Shift+Enter is a new line. It says where the user
/// speaks from, and stops what she is answering when asked.
#[component]
fn Composer(composer: NodeRef<leptos::html::Textarea>) -> impl IntoView {
    let board = expect_context::<Board>();
    let text = RwSignal::new(String::new());
    let busy = RwSignal::new(false);
    let picking = RwSignal::new(false);
    let device = RwSignal::new(None::<String>);
    let folder = RwSignal::new(String::new());
    // The conversation's own process, while it answers.
    let answering = Memo::new(move |_| {
        board.now.with(|n| {
            n.processes
                .iter()
                .find(|p| matches!(p.front_end.as_str(), "hub" | "daemon") && p.run_started.is_some())
                .map(|p| p.id.clone())
        })
    });
    let send = move || {
        let said = text.get_untracked();
        if said.trim().is_empty() || busy.get_untracked() {
            return;
        }
        busy.set(true);
        let folder = Some(folder.get_untracked()).filter(|f| !f.trim().is_empty());
        let action = Action::Say { text: said, device: device.get_untracked(), folder };
        api::act(board, action, move |ok| {
            busy.set(false);
            if ok {
                text.set(String::new());
                to_bottom(true);
            }
        });
    };
    let place_label = move || match (device.get(), folder.with(|f| f.trim().to_string())) {
        (None, f) if f.is_empty() => "Anywhere".to_string(),
        (None, f) => f,
        (Some(d), f) if f.is_empty() || f == "~" => d,
        (Some(d), f) => format!("{f} on {d}"),
    };
    view! {
        <form class="composer" on:submit=move |ev| {
            ev.prevent_default();
            send();
        }>
            <div class="composer-box">
                <textarea
                    node_ref=composer
                    rows="1"
                    aria-label="Message Lucia"
                    placeholder="Message Lucia"
                    prop:value=move || text.get()
                    on:input=move |ev| {
                        text.set(event_target_value(&ev));
                        if let Some(area) = composer.get() {
                            let _ = area.style(("height", "auto"));
                            let height = area.scroll_height().min(240);
                            let _ = area.style(("height", format!("{height}px")));
                        }
                    }
                    on:keydown=move |ev: web_sys::KeyboardEvent| {
                        if ev.key() == "Enter" && !ev.shift_key() && !ev.is_composing() {
                            ev.prevent_default();
                            send();
                        }
                    }
                ></textarea>
                <div class="composer-row">
                    <button type="button" class="place-chip" on:click=move |_| picking.update(|p| *p = !*p) aria-expanded=move || picking.get().to_string() title="Where you speak from: Lucia works there">
                        <span aria-hidden="true">"◎"</span>
                        {place_label}
                    </button>
                    {move || answering.get().map(|process| view! {
                        <button type="button" class="stop" on:click=move |_| api::act(board, Action::Stop { process: process.clone() }, |_| {}) title="Stop what she is doing">
                            "Stop"
                        </button>
                    })}
                    <button class="send" type="submit" aria-label="Send" disabled=move || busy.get() || text.with(|t| t.trim().is_empty())>
                        <svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M12 19V5M5 12l7-7 7 7"/></svg>
                    </button>
                </div>
            </div>
            <Show when=move || picking.get()>
                <div class="place-picker">
                    <p class="picker-note">"Lucia works where you speak from: its files, its shell."</p>
                    <div class="picker-options">
                        <button type="button" class:on=move || device.with(Option::is_none) on:click=move |_| device.set(None)>"The hub"</button>
                        {move || places(board).into_iter().map(|(name, _)| {
                            let chosen = name.clone();
                            let shown = name.clone().unwrap_or_default();
                            view! { <button type="button" class:on=move || device.get() == chosen on:click=move |_| device.set(name.clone())>{shown}</button> }
                        }).collect_view()}
                    </div>
                    <label class="picker-folder">
                        <span>"Folder"</span>
                        <input type="text" placeholder="~/projects/site" prop:value=move || folder.get() on:input=move |ev| folder.set(event_target_value(&ev))/>
                    </label>
                    <button type="button" class="quiet" on:click=move |_| picking.set(false)>"Done"</button>
                </div>
            </Show>
        </form>
    }
}

/// Beside the conversation on a wide screen: what is under way and what comes next.
#[component]
fn Rail() -> impl IntoView {
    let board = expect_context::<Board>();
    let running = Memo::new(move |_| {
        board.now.with(|n| {
            n.processes
                .iter()
                .filter(|p| p.task.is_some() && !matches!(p.step, Step::Idle))
                .cloned()
                .collect::<Vec<_>>()
        })
    });
    let upcoming = Memo::new(move |_| board.now.with(|n| n.upcoming.iter().take(3).cloned().collect::<Vec<_>>()));
    let today = Memo::new(move |_| board.now.with(|n| n.today.clone()));
    view! {
        <section class="rail-part">
            <h3>"Under way"</h3>
            {move || {
                let running = running.get();
                if running.is_empty() {
                    return view! { <p class="quiet">"Nothing is running."</p> }.into_any();
                }
                view! {
                    <ul class="rail-list">
                        {running.into_iter().map(|p| {
                            let (label, tone, _) = describe(&p.step);
                            let task = p.task.clone().unwrap();
                            view! {
                                <li>
                                    <a href=task_href(&task.id)>{task.goal}</a>
                                    <span class=format!("rail-step {tone}")>{label}</span>
                                </li>
                            }
                        }).collect_view()}
                    </ul>
                }
                .into_any()
            }}
        </section>
        <Show when=move || upcoming.with(|u| !u.is_empty())>
            <section class="rail-part">
                <h3>"Coming up"</h3>
                <ul class="rail-list">
                    {move || upcoming.get().into_iter().map(|u| view! {
                        <li><span>{u.label}</span><span class="muted">{format::when(&u.at, board.clock.get_untracked())}</span></li>
                    }).collect_view()}
                </ul>
            </section>
        </Show>
        <section class="rail-part">
            <h3>"Today"</h3>
            {move || {
                let t = today.get();
                view! {
                    <dl class="rail-facts">
                        <div><dt>"Done"</dt><dd>{t.done}</dd></div>
                        <div><dt>"Waiting"</dt><dd>{t.blocked + t.continuing}</dd></div>
                        <div><dt>"Failed"</dt><dd>{t.failed}</dd></div>
                        <div><dt>"Spent"</dt><dd>{format::money(t.cost)}</dd></div>
                    </dl>
                }
            }}
            <a class="rail-more" href="/work">"All work →"</a>
        </section>
    }
}
