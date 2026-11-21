//! Notes (decision D102): what Lucia keeps in her vault, by folder, with a filter, and one note
//! read in place beside the list on a wide screen (`/notes?path=…`). A link from an older board
//! to a goal (`?goal=`) goes on to the goal under Work.

use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::hooks::{use_navigate, use_query_map};
use nypi_board_proto::{VaultFolder, VaultNoteText, VaultView};

use crate::format::{self, markdown};
use crate::{Board, api, parts};

/// What a folder of the vault holds, in words.
fn folder_words(name: &str) -> String {
    let bare = name.trim_end_matches('/');
    let words = match bare.split_once('-').map(|(_, rest)| rest).unwrap_or(bare) {
        "inbox" => "Inbox",
        "projects" => "Projects",
        "workspaces" => "Task workspaces",
        "playbooks" => "Playbooks",
        "entities" => "People and things",
        "archive" => "Archive",
        other => return crate::format::capitalize(&other.replace('-', " ")),
    };
    words.to_string()
}

#[component]
pub fn NotesPage() -> impl IntoView {
    let board = expect_context::<Board>();
    api::live(board, "/api/live", |_| {});
    let query = use_query_map();
    let navigate = use_navigate();
    let path = Memo::new(move |_| query.with(|q| q.get("path")).filter(|p| !p.is_empty()));
    if let Some(goal) = query.with_untracked(|q| q.get("goal")).filter(|g| !g.is_empty()) {
        navigate(&parts::goal_href(&goal), Default::default());
    }
    let filter = RwSignal::new(String::new());
    let vault = RwSignal::new(None::<Result<VaultView, String>>);
    spawn_local(async move {
        vault.set(Some(api::get::<VaultView>(board, "/api/vault").await));
    });
    view! {
        <div class="page notes" class:reading=move || path.with(Option::is_some)>
            <header class="page-head">
                <h1>"Notes"</h1>
                <p class="lede">"What Lucia keeps: projects and their plans, what she found for each task, people and things, playbooks."</p>
                <input class="filter" type="search" placeholder="Find a note" prop:value=move || filter.get() on:input=move |ev| filter.set(event_target_value(&ev))/>
            </header>
            <div class="notes-body">
                <div class="notes-list">
                    {move || match vault.get() {
                        None => view! { <p class="quiet">"Opening the notes…"</p> }.into_any(),
                        Some(Err(error)) => view! { <p class="empty">"The notes could not be read: " {error}</p> }.into_any(),
                        Some(Ok(VaultView { folders, .. })) if folders.iter().all(|f| f.notes.is_empty()) => {
                            view! { <p class="quiet">"No notes yet. Lucia writes them as she works."</p> }.into_any()
                        }
                        Some(Ok(VaultView { folders, .. })) => view! {
                            {folders.into_iter().map(|folder| view! { <Folder folder filter path/> }).collect_view()}
                        }
                        .into_any(),
                    }}
                </div>
                {move || path.get().map(|path| view! { <Reader path/> })}
            </div>
        </div>
    }
}

#[component]
fn Folder(folder: VaultFolder, filter: RwSignal<String>, path: Memo<Option<String>>) -> impl IntoView {
    let board = expect_context::<Board>();
    let prefix = format!("{}/", folder.name.trim_end_matches('/'));
    let VaultFolder { name, notes } = folder;
    let shown = Memo::new(move |_| {
        let needle = filter.get().to_lowercase();
        notes
            .iter()
            .filter(|note| needle.is_empty() || note.path.to_lowercase().contains(&needle))
            .cloned()
            .collect::<Vec<_>>()
    });
    view! {
        <Show when=move || shown.with(|s| !s.is_empty())>
            <section class="folder">
                <h2>{folder_words(&name)} <span class="count">{move || shown.with(Vec::len)}</span></h2>
                <ul class="list">
                    {
                        let prefix = prefix.clone();
                        move || shown.get().into_iter().map(|note| {
                            let title = note.path.strip_prefix(&prefix).unwrap_or(&note.path).trim_end_matches(".md").to_string();
                            let here = path.get().as_deref() == Some(note.path.as_str());
                            let modified = note.modified.clone();
                            view! {
                                <li class="list-row" class:here=here>
                                    <a href=parts::note_href(&note.path)>{title}</a>
                                    <span class="muted">{move || format::ago(&modified, board.clock.get())}</span>
                                </li>
                            }
                        }).collect_view()
                    }
                </ul>
            </section>
        </Show>
    }
}

/// One note, read in place.
#[component]
fn Reader(path: String) -> impl IntoView {
    let board = expect_context::<Board>();
    let note = RwSignal::new(None::<Result<VaultNoteText, String>>);
    {
        let path = path.clone();
        spawn_local(async move {
            note.set(Some(api::get::<VaultNoteText>(board, &format!("/api/vault?path={}", api::encode(&path))).await));
        });
    }
    view! {
        <article class="reader card">
            <header class="reader-head">
                <span class="reader-path">{path.clone()}</span>
                {move || note.with(|n| match n {
                    Some(Ok(n)) if !n.modified.is_empty() => Some(format!("changed {}", format::ago(&n.modified, board.clock.get_untracked()))),
                    _ => None,
                }).map(|m| view! { <span class="muted">{m}</span> })}
                <a class="button quiet" href="/notes">"Close"</a>
            </header>
            {move || match note.get() {
                None => view! { <p class="quiet">"Opening…"</p> }.into_any(),
                Some(Err(error)) => view! { <p class="quiet">"It could not be read: " {error}</p> }.into_any(),
                Some(Ok(note)) if note.text.trim().is_empty() => view! { <p class="quiet">"(empty)"</p> }.into_any(),
                Some(Ok(note)) => view! { <div class="md reader-text" inner_html=markdown(&note.text)></div> }.into_any(),
            }}
        </article>
    }
}
