//! The NyPi workspace (decisions D56 and D102), compiled to WebAssembly and served by `nypi board`:
//! the same page in NyPi.app's window, a desktop browser, and a phone. It is built around the
//! conversation with Lucia and what waits on the user; everything deeper is a step away:
//!
//! - **Lucia** (`/`): what needs the user (approvals, join requests, blocked work), the
//!   conversation with her reply streaming in, and where the user speaks from;
//! - **Work** (`/work`): what runs now, the goals with their tasks, and what comes next; a task's
//!   report and evidence on its own page (`/task/:id`);
//! - **Notes** (`/notes`): Lucia's notes, read in place;
//! - **Activity** (`/activity`): what happened, and how Lucia planned (`/activation/:id`);
//! - **Devices** (`/devices`) and **System** (`/system`, the program as a map, decision D65).
//!
//! Deep links open straight on one thing: `/?approval=<id>`, `/?join=<code>`, `/?turn=<id>`,
//! `/task/<id>`, `/notes?path=<note>`. The older addresses (`/chat`, `/vault`, `/principal`) still
//! lead to where their content is now. What is live comes over one server-sent event stream per
//! screen; actions go back as JSON posts carrying the board's CSRF value.

mod activity;
mod api;
mod devices;
mod flight;
mod format;
mod home;
mod needs;
mod notes;
mod parts;
mod principal;
pub mod system;
mod task;
mod work;

use leptos::prelude::*;
use leptos_router::components::{Redirect, Route, Router, Routes};
use leptos_router::hooks::use_location;
use leptos_router::path;
use nypi_board_proto::{Now, PlaneLive};

/// What every screen shares.
#[derive(Clone, Copy)]
pub struct Board {
    pub now: RwSignal<Now>,
    /// The first home screen arrived.
    pub loaded: RwSignal<bool>,
    /// The live stream is open.
    pub connected: RwSignal<bool>,
    pub locked: RwSignal<bool>,
    pub csrf: RwSignal<String>,
    /// Milliseconds since the epoch, ticking each second, so "3 min ago" stays true.
    pub clock: RwSignal<f64>,
    /// The last action's result: (ok, message, when).
    pub toast: RwSignal<Option<(bool, String, f64)>>,
    /// What chat and the Principal are doing this moment (decisions D88 and D101), kept apart
    /// from `now` because it changes many times a second.
    pub chat_live: RwSignal<Option<PlaneLive>>,
    pub principal_live: RwSignal<Option<PlaneLive>>,
    /// The page runs inside NyPi.app's window.
    pub in_app: bool,
}

#[wasm_bindgen::prelude::wasm_bindgen(start)]
pub fn start() {
    console_error_panic_hook::set_once();
    leptos::mount::mount_to_body(App);
}

fn in_app() -> bool {
    web_sys::window()
        .and_then(|window| window.navigator().user_agent().ok())
        .is_some_and(|agent| agent.contains("NyPiApp"))
}

#[component]
fn App() -> impl IntoView {
    let board = Board {
        now: RwSignal::new(Now::default()),
        loaded: RwSignal::new(false),
        connected: RwSignal::new(false),
        locked: RwSignal::new(false),
        csrf: RwSignal::new(String::new()),
        clock: RwSignal::new(format::now_ms()),
        toast: RwSignal::new(None),
        chat_live: RwSignal::new(None),
        principal_live: RwSignal::new(None),
        in_app: in_app(),
    };
    provide_context(board);
    api::hello(board);
    if board.in_app
        && let Some(body) = web_sys::window().and_then(|w| w.document()).and_then(|d| d.body())
    {
        let _ = body.class_list().add_1("in-app");
    }
    let _ = set_interval_with_handle(move || board.clock.set(format::now_ms()), std::time::Duration::from_secs(1));
    // The tab (and the app's window) says how many things wait.
    Effect::new(move |_| {
        let waiting = board.now.with(|n| n.inbox.len());
        let title = if waiting > 0 { format!("({waiting}) NyPi") } else { "NyPi".to_string() };
        if let Some(document) = web_sys::window().and_then(|w| w.document()) {
            document.set_title(&title);
        }
    });
    view! {
        <Router>
            <div class="shell">
                <Sidebar/>
                <div class="stage">
                    <MobileBar/>
                    <main>
                        <Show when=move || board.locked.get()>
                            <section class="locked">
                                <h1>"This page needs a key"</h1>
                                <p>"Open the link " <code>"nypi board --link"</code> " prints on the hub: it carries the key, once."</p>
                            </section>
                        </Show>
                        <Routes fallback=|| view! { <p class="empty">"There is nothing here."</p> }>
                            <Route path=path!("/") view=home::HomePage/>
                            <Route path=path!("/work") view=work::WorkPage/>
                            <Route path=path!("/task/:id") view=task::TaskPage/>
                            <Route path=path!("/notes") view=notes::NotesPage/>
                            <Route path=path!("/activity") view=activity::ActivityPage/>
                            <Route path=path!("/activation/:id") view=principal::ActivationPage/>
                            <Route path=path!("/devices") view=devices::DevicesPage/>
                            <Route path=path!("/system") view=system::SystemPage/>
                            // The addresses of the board before D102.
                            <Route path=path!("/chat") view=|| view! { <Redirect path="/"/> }/>
                            <Route path=path!("/vault") view=notes::NotesPage/>
                            <Route path=path!("/principal") view=|| view! { <Redirect path="/activity?view=plans"/> }/>
                        </Routes>
                    </main>
                </div>
                <TabBar/>
            </div>
            <Toast/>
        </Router>
    }
}

/// Where a screen is in the navigation.
#[derive(Clone, Copy, PartialEq)]
enum Place {
    Lucia,
    Work,
    Notes,
    Activity,
    Devices,
    System,
}

fn place_of(path: &str) -> Place {
    match path {
        _ if path.starts_with("/work") || path.starts_with("/task/") => Place::Work,
        _ if path.starts_with("/notes") || path.starts_with("/vault") => Place::Notes,
        _ if path.starts_with("/activity") || path.starts_with("/activation/") || path.starts_with("/principal") => {
            Place::Activity
        }
        _ if path.starts_with("/devices") => Place::Devices,
        _ if path.starts_with("/system") => Place::System,
        _ => Place::Lucia,
    }
}

/// Things that wait on the user, and work under way, for the navigation's marks.
fn counts(board: Board) -> (Signal<usize>, Signal<usize>) {
    let waiting = Signal::derive(move || board.now.with(|n| n.inbox.len()));
    let running =
        Signal::derive(move || board.now.with(|n| n.processes.iter().filter(|p| p.run_started.is_some()).count()));
    (waiting, running)
}

#[component]
fn NavLink(
    href: &'static str,
    place: Place,
    label: &'static str,
    icon: &'static str,
    #[prop(optional)] mark: Option<Signal<usize>>,
    #[prop(optional)] live: Option<Signal<usize>>,
) -> impl IntoView {
    let location = use_location();
    let here = move || place_of(&location.pathname.get()) == place;
    view! {
        <a href=href class="nav-link" class:here=here aria-current=move || here().then_some("page")>
            <span class="nav-icon" aria-hidden="true" inner_html=icon></span>
            <span class="nav-label">{label}</span>
            {mark.map(|mark| view! {
                <Show when=move || { mark.get() > 0 }>
                    <span class="nav-badge" title="Needs you">{move || mark.get()}</span>
                </Show>
            })}
            {live.map(|live| view! {
                <Show when=move || { live.get() > 0 }>
                    <span class="nav-live" title="Under way"></span>
                </Show>
            })}
        </a>
    }
}

#[component]
fn Sidebar() -> impl IntoView {
    let board = expect_context::<Board>();
    let (waiting, running) = counts(board);
    view! {
        <aside class="sidebar">
            <a class="brand" href="/">
                <img src="/assets/icon.svg" alt="" width="28" height="28"/>
                <span>"NyPi"</span>
            </a>
            <nav class="nav">
                <NavLink href="/" place=Place::Lucia label="Lucia" icon=icons::CHAT mark=waiting/>
                <NavLink href="/work" place=Place::Work label="Work" icon=icons::WORK live=running/>
                <NavLink href="/notes" place=Place::Notes label="Notes" icon=icons::NOTES/>
                <NavLink href="/activity" place=Place::Activity label="Activity" icon=icons::ACTIVITY/>
            </nav>
            <nav class="nav nav-quiet">
                <NavLink href="/devices" place=Place::Devices label="Devices" icon=icons::DEVICES/>
                <NavLink href="/system" place=Place::System label="System" icon=icons::SYSTEM/>
            </nav>
            <ConnectionLine/>
        </aside>
    }
}

/// Whether the page hears the hub live.
#[component]
fn ConnectionLine() -> impl IntoView {
    let board = expect_context::<Board>();
    view! {
        <div class="connection" class:up=move || board.connected.get() title="The page updates by itself while this is on">
            <span class="connection-dot"></span>
            {move || if board.connected.get() { "Live" } else { "Reconnecting…" }}
        </div>
    }
}

/// The phone's bar at the top: the screen's name and whether it is live.
#[component]
fn MobileBar() -> impl IntoView {
    let location = use_location();
    let title = move || match place_of(&location.pathname.get()) {
        Place::Lucia => "Lucia",
        Place::Work => "Work",
        Place::Notes => "Notes",
        Place::Activity => "Activity",
        Place::Devices => "Devices",
        Place::System => "System",
    };
    view! {
        <header class="mobile-bar">
            <img src="/assets/icon.svg" alt="" width="24" height="24"/>
            <span class="mobile-title">{title}</span>
            <ConnectionLine/>
        </header>
    }
}

/// The phone's tabs at the bottom.
#[component]
fn TabBar() -> impl IntoView {
    let board = expect_context::<Board>();
    let (waiting, running) = counts(board);
    view! {
        <nav class="tabbar">
            <NavLink href="/" place=Place::Lucia label="Lucia" icon=icons::CHAT mark=waiting/>
            <NavLink href="/work" place=Place::Work label="Work" icon=icons::WORK live=running/>
            <NavLink href="/notes" place=Place::Notes label="Notes" icon=icons::NOTES/>
            <NavLink href="/activity" place=Place::Activity label="Activity" icon=icons::ACTIVITY/>
            <NavLink href="/devices" place=Place::Devices label="Devices" icon=icons::DEVICES/>
        </nav>
    }
}

#[component]
fn Toast() -> impl IntoView {
    let board = expect_context::<Board>();
    let shown = move || board.toast.get().filter(|(_, _, at)| board.clock.get() - at < 5000.0);
    view! {
        <div class="toast-area" aria-live="polite">
            {move || shown().map(|(ok, message, _)| view! { <div class="toast" class:bad=!ok>{message}</div> })}
        </div>
    }
}

/// The navigation's line icons, drawn in the current text colour.
mod icons {
    pub const CHAT: &str = r#"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><path d="M4 5.5A2.5 2.5 0 0 1 6.5 3h11A2.5 2.5 0 0 1 20 5.5v8a2.5 2.5 0 0 1-2.5 2.5H10l-4.5 4v-4H6.5A2.5 2.5 0 0 1 4 13.5z"/></svg>"#;
    pub const WORK: &str = r#"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><path d="M4 7h16v12H4z"/><path d="M9 7V5h6v2"/><path d="M4 12h16"/></svg>"#;
    pub const NOTES: &str = r#"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><path d="M6 3h9l3 3v15H6z"/><path d="M9 10h6M9 14h6M9 18h4"/></svg>"#;
    pub const ACTIVITY: &str = r#"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><path d="M3 12h4l3-7 4 14 3-7h4"/></svg>"#;
    pub const DEVICES: &str = r#"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="5" width="13" height="9" rx="1.5"/><path d="M7 18h5M9.5 14v4"/><rect x="17" y="9" width="4" height="10" rx="1"/></svg>"#;
    pub const SYSTEM: &str = r#"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"><circle cx="6" cy="6" r="2.5"/><circle cx="18" cy="6" r="2.5"/><circle cx="12" cy="18" r="2.5"/><path d="M8.5 6h7M7.2 8.2l3.6 7.6M16.8 8.2l-3.6 7.6"/></svg>"#;
}
