//! Work (decision D102): what Lucia is doing and for which goal. What runs now comes first, each
//! with its step and a way to stop it or tell it something; then the goals, short, medium, and
//! long, each with its next step, due date, plan, and the tasks that serve it; then tasks for no
//! goal, what comes next on the schedule, and the day in numbers.

use leptos::prelude::*;
use nypi_board_proto::{Action, GoalCard, GoalGroup, Process, Step, TaskNode};

use crate::format::{self, capitalize};
use crate::parts::{self, NoteDrawer, StepLine, activation_href, describe, task_href};
use crate::{Board, api};

#[component]
pub fn WorkPage() -> impl IntoView {
    let board = expect_context::<Board>();
    // Every process, so each running card shows the words being written.
    api::live(board, "/api/live?watch=*", |_| {});
    let running = Memo::new(move |_| {
        board
            .now
            .with(|n| n.processes.iter().filter(|p| p.run_started.is_some()).map(|p| p.id.clone()).collect::<Vec<_>>())
    });
    // Every open goal, also those with no task now: the home screen's tree has only those with.
    let goals = RwSignal::new(Vec::<GoalCard>::new());
    leptos::task::spawn_local(async move {
        if let Ok(vault) = api::get::<nypi_board_proto::VaultView>(board, "/api/vault").await {
            goals.set(vault.goals.into_iter().filter(|goal| !goal.done).collect());
        }
    });
    let groups = Memo::new(move |_| {
        board.now.with(|n| {
            let mut groups = n.campaigns.clone();
            if groups.is_empty() && !n.graph.is_empty() {
                groups.push(GoalGroup { goal: None, tasks: n.graph.clone() });
            }
            goals.with(|goals| {
                for goal in goals {
                    if !groups.iter().any(|g| g.goal.as_ref().is_some_and(|known| known.id == goal.id)) {
                        groups.push(GoalGroup { goal: Some(goal.clone()), tasks: Vec::new() });
                    }
                }
            });
            groups.sort_by_key(|g| (g.goal.is_none(), g.goal.as_ref().map(|goal| term_order(&goal.term)).unwrap_or(9)));
            groups
        })
    });
    let upcoming = Memo::new(move |_| board.now.with(|n| n.upcoming.clone()));
    view! {
        <div class="page">
            <header class="page-head">
                <h1>"Work"</h1>
                <p class="lede">{move || {
                    let (run, goals) = (running.with(Vec::len), groups.with(|g| g.iter().filter(|g| g.goal.is_some()).count()));
                    match (run, goals) {
                        (0, 0) => "Nothing is under way.".to_string(),
                        (0, g) => format!("Nothing running right now · {g} goal{} in hand", if g == 1 { "" } else { "s" }),
                        (r, g) => format!("{r} running · {g} goal{} in hand", if g == 1 { "" } else { "s" }),
                    }
                }}</p>
            </header>
            <Show when=move || running.with(|r| !r.is_empty())>
                <section class="section">
                    <h2>"Running now"</h2>
                    <div class="cards">
                        <For each=move || running.get() key=|id| id.clone() let:id>
                            <RunCard id/>
                        </For>
                    </div>
                </section>
            </Show>
            <section class="section">
                <h2>"Goals"</h2>
                {move || {
                    let groups = groups.get();
                    if groups.is_empty() {
                        return view! { <p class="quiet">"No goals or open tasks yet. Tell Lucia what you are working toward, and she keeps it here."</p> }.into_any();
                    }
                    view! { <div class="goals">{groups.into_iter().map(|group| view! { <Goal group/> }).collect_view()}</div> }.into_any()
                }}
            </section>
            <Show when=move || upcoming.with(|u| !u.is_empty())>
                <section class="section">
                    <h2>"Coming up"</h2>
                    <ul class="list">
                        {move || upcoming.get().into_iter().map(|u| view! {
                            <li class="list-row"><span>{u.label}</span><span class="muted">{format::when(&u.at, board.clock.get_untracked())}</span></li>
                        }).collect_view()}
                    </ul>
                </section>
            </Show>
            <Today/>
        </div>
    }
}

fn term_order(term: &str) -> u8 {
    match term {
        "short" => 0,
        "medium" => 1,
        "long" => 2,
        _ => 3,
    }
}

fn term_word(term: &str) -> &'static str {
    match term {
        "short" => "This week",
        "medium" => "This quarter",
        "long" => "Long run",
        _ => "Goal",
    }
}

/// A run under way: what it is for, its step, and Stop and Tell.
#[component]
fn RunCard(id: String) -> impl IntoView {
    let board = expect_context::<Board>();
    let process = Memo::new({
        let id = id.clone();
        move |_| board.now.with(|n| n.processes.iter().find(|p| p.id == id).cloned())
    });
    let telling = RwSignal::new(false);
    let message = RwSignal::new(String::new());
    let confirm = RwSignal::new(false);
    let (stop_id, tell_id) = (id.clone(), id.clone());
    let tell = move || {
        let text = message.get_untracked();
        if text.trim().is_empty() {
            return;
        }
        api::act(board, Action::Message { process: tell_id.clone(), text }, move |ok| {
            if ok {
                message.set(String::new());
                telling.set(false);
            }
        });
    };
    let tell_key = tell.clone();
    let tell_click = tell.clone();
    let title = move || {
        process.with(|p| {
            p.as_ref().map(|p| match &p.task {
                Some(task) => {
                    view! { <a class="run-title" href=task_href(&task.id)>{task.goal.clone()}</a> }.into_any()
                }
                None => view! { <span class="run-title">{where_from(p)}</span> }.into_any(),
            })
        })
    };
    view! {
        <article class="card run">
            <header class="run-head">
                {title}
                <span class="muted">{move || process.with(|p| p.as_ref().map(|p| format::since(p.run_started.as_deref().unwrap_or_default(), board.clock.get())))}</span>
            </header>
            {move || process.get().map(|process| view! { <StepLine process/> })}
            {move || process.with(|p| match p.as_ref().map(|p| &p.step) {
                Some(Step::Writing { tail, .. }) if !tail.is_empty() => Some(view! { <p class="run-tail">{parts::tail_of(tail, 240)}</p> }),
                _ => None,
            })}
            <div class="run-foot">
                <span class="muted">{move || process.with(|p| p.as_ref().map(|p| format!("{} · {}", where_from(p), format::money(p.run_cost))))}</span>
                <span class="grow"></span>
                <Show when=move || !telling.get()>
                    <button class="quiet" on:click=move |_| telling.set(true)>"Tell her…"</button>
                    <button class="danger-quiet" on:click={
                        let stop_id = stop_id.clone();
                        move |_| {
                            if confirm.get_untracked() {
                                confirm.set(false);
                                api::act(board, Action::Stop { process: stop_id.clone() }, |_| {});
                            } else {
                                confirm.set(true);
                            }
                        }
                    }>{move || if confirm.get() { "Stop it?" } else { "Stop" }}</button>
                </Show>
            </div>
            <Show when=move || telling.get()>
                <div class="tell">
                    <input
                        type="text"
                        placeholder="Something she should know before her next step"
                        prop:value=move || message.get()
                        on:input=move |ev| message.set(event_target_value(&ev))
                        on:keydown={
                            let tell_key = tell_key.clone();
                            move |ev: web_sys::KeyboardEvent| {
                                if ev.key() == "Enter" {
                                    tell_key();
                                }
                            }
                        }
                    />
                    <button class="primary" on:click={
                        let tell_click = tell_click.clone();
                        move |_| tell_click()
                    }>"Send"</button>
                    <button class="quiet" on:click=move |_| telling.set(false)>"Cancel"</button>
                </div>
            </Show>
        </article>
    }
}

/// Where a run comes from, in words.
fn where_from(process: &Process) -> String {
    match process.front_end.as_str() {
        "hub" | "daemon" => "The conversation".into(),
        "telegram" => "Telegram".into(),
        "tui" | "cli" => "A terminal".into(),
        "print" | "rpc" => "A program".into(),
        "specialist" | "delegate" => format!("{}, a specialist", capitalize(&process.agent)),
        "dmn" => "Idle time".into(),
        other => capitalize(other),
    }
}

#[component]
fn Goal(group: GoalGroup) -> impl IntoView {
    let board = expect_context::<Board>();
    let GoalGroup { goal, tasks } = group;
    let open = tasks.iter().filter(|t| !matches!(t.state.as_str(), "done" | "failed" | "cancelled")).count();
    let head = match goal.clone() {
        Some(GoalCard { id, term, text, done, due, next, .. }) => view! {
            <header class="goal-head" id=format!("goal-{id}")>
                <span class=format!("term term-{term}")>{term_word(&term)}</span>
                <h3 class:done=done>{text}</h3>
                {due.map(|due| view! { <span class="tag warn" title=due.clone()>"due " {format::day(&due, board.clock.get_untracked())}</span> })}
            </header>
            {next.map(|next| view! { <p class="goal-next"><span class="muted">"Next: "</span>{next}</p> })}
        }
        .into_any(),
        None => view! {
            <header class="goal-head"><h3 class="muted">"Not for a goal"</h3></header>
        }
        .into_any(),
    };
    let plan = goal
        .as_ref()
        .and_then(|g| parts::plan_path(g).map(|path| view! { <NoteDrawer path title="The plan".to_string()/> }));
    view! {
        <article class="card goal">
            {head}
            {if tasks.is_empty() {
                view! { <p class="quiet">"No task for it right now."</p> }.into_any()
            } else {
                view! {
                    <ul class="task-list">{tasks.into_iter().map(|task| view! { <TaskRow task/> }).collect_view()}</ul>
                }
                .into_any()
            }}
            <footer class="goal-foot">
                {(open > 0).then(|| view! { <span class="muted">{open} " open"</span> })}
                {plan}
            </footer>
        </article>
    }
}

fn state_word(state: &str) -> String {
    match state {
        "running" => "Working".into(),
        "waiting" | "planned" => "Waiting".into(),
        "blocked" => "Needs you".into(),
        "continuing" => "Continues later".into(),
        "stalled" => "Stopped moving".into(),
        other => capitalize(other),
    }
}

#[component]
fn TaskRow(task: TaskNode) -> impl IntoView {
    let board = expect_context::<Board>();
    let inset = format!("padding-left:{}rem", task.depth.min(6) as f32 * 1.1);
    let process = task.process.clone();
    let step = move || {
        let id = process.as_ref()?;
        let (label, tone, _) =
            board.now.with(|n| n.processes.iter().find(|p| &p.id == id).map(|p| describe(&p.step)))?;
        (tone != "idle").then(|| view! { <span class=format!("live-step {tone}")>{label}</span> })
    };
    view! {
        <li class="task-row" style=inset>
            <span class=format!("state-dot {}", parts::state_class(&task.state)) title=state_word(&task.state)></span>
            <a class="task-title" href=task_href(&task.id)>{task.goal.clone()}</a>
            <span class="task-state">{state_word(&task.state)}</span>
            {step}
            {(!task.place.is_empty()).then(|| view! { <span class="place" title="Where it works">{task.place.clone()}</span> })}
            {task.waits.clone().map(|waits| view! { <span class="muted">"waits on " {waits}</span> })}
            {task.activation.clone().map(|a| view! { <a class="why-link" href=activation_href(&a) title="Why it was started">"why"</a> })}
        </li>
    }
}

#[component]
fn Today() -> impl IntoView {
    let board = expect_context::<Board>();
    view! {
        {move || {
            let today = board.now.with(|n| n.today.clone());
            let runs = today.done + today.blocked + today.failed + today.continuing;
            view! {
                <section class="section">
                    <h2>"Today"</h2>
                    <dl class="stats">
                        <div><dt>"Finished"</dt><dd>{today.done}</dd></div>
                        <div><dt>"Waiting on you"</dt><dd>{today.blocked}</dd></div>
                        <div><dt>"Continues later"</dt><dd>{today.continuing}</dd></div>
                        <div><dt>"Failed"</dt><dd>{today.failed}</dd></div>
                        <div><dt>"Steps taken"</dt><dd>{today.tool_calls}</dd></div>
                        <div><dt>"Spent"</dt><dd>{format::money(today.cost)}</dd><small class="muted">{format!("{} a day this week", format::money(today.cost_week_average))}</small></div>
                    </dl>
                    {(runs == 0).then(|| view! { <p class="quiet">"No task finished today yet."</p> })}
                </section>
            }
        }}
    }
}
