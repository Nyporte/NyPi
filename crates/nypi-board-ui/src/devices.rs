//! Devices (decision D102): the machines and browsers that belong to the user's hub, whether each
//! is there now, what it runs and what it can do, and the requests to join, answered here as on
//! the conversation's screen. How the parts of the program connect is one step further, on System.

use leptos::prelude::*;
use nypi_board_proto::{DeviceCard, InboxItem};

use crate::Board;
use crate::format::{self, capitalize};
use crate::needs::NeedsYou;

#[component]
pub fn DevicesPage() -> impl IntoView {
    let board = expect_context::<Board>();
    crate::api::live(board, "/api/live", |_| {});
    let devices = Memo::new(move |_| {
        let mut devices = board.now.with(|n| n.devices.clone());
        devices.sort_by_key(|d| (!d.connected, d.name.clone()));
        devices
    });
    let joins =
        Memo::new(move |_| board.now.with(|n| n.inbox.iter().any(|item| matches!(item, InboxItem::Join { .. }))));
    view! {
        <div class="page">
            <header class="page-head">
                <h1>"Devices"</h1>
                <p class="lede">"Your hub holds the conversation and everything Lucia keeps. Each computer linked to it carries out work there, under its own rules."</p>
            </header>
            <Show when=move || joins.get()>
                <NeedsYou/>
            </Show>
            {move || {
                let devices = devices.get();
                if devices.is_empty() {
                    return view! {
                        <div class="card empty-card">
                            <h3>"Only this hub so far"</h3>
                            <p>"To link another computer, run " <code>"nypi node up"</code> " there. It asks to join, and the request shows here with a six-digit code to compare."</p>
                        </div>
                    }
                    .into_any();
                }
                view! { <div class="cards devices">{devices.into_iter().map(|device| view! { <Device device/> }).collect_view()}</div> }.into_any()
            }}
            <p class="page-foot"><a href="/system">"How the parts of NyPi connect →"</a></p>
        </div>
    }
}

fn kind_words(kind: &str) -> &'static str {
    match kind {
        "android" => "Android phone",
        "iphone" => "iPhone",
        "browser" => "Browser",
        _ => "Computer",
    }
}

#[component]
fn Device(device: DeviceCard) -> impl IntoView {
    let board = expect_context::<Board>();
    let DeviceCard { name, kind, system, version, connected, since, tools, paired, running } = device;
    let how = if paired.is_empty() {
        "linked on this machine".to_string()
    } else {
        format!("linked as {}", paired.join(" and "))
    };
    view! {
        <article class="card device" class:away=!connected>
            <header class="device-head">
                <span class=format!("presence {}", if connected { "on" } else { "off" }) aria-hidden="true"></span>
                <h3>{name}</h3>
                <span class="muted">{kind_words(&kind)}</span>
            </header>
            <p class="device-line">
                {if connected { "Here" } else { "Away" }}
                " · "
                {move || if connected { format!("since {}", format::ago(&since, board.clock.get())) } else { format!("last seen {}", format::ago(&since, board.clock.get())) }}
                {(running > 0).then(|| format!(" · {running} call{} under way", if running == 1 { "" } else { "s" }))}
            </p>
            <dl class="device-facts">
                {(!system.is_empty()).then(|| view! { <div><dt>"System"</dt><dd>{system.clone()}</dd></div> })}
                {(!version.is_empty()).then(|| view! { <div><dt>"NyPi"</dt><dd>{version.clone()}</dd></div> })}
                <div><dt>"Link"</dt><dd>{capitalize(&how)}</dd></div>
            </dl>
            {(!tools.is_empty()).then(|| view! {
                <details class="device-tools">
                    <summary>{format!("Can do {} thing{}", tools.len(), if tools.len() == 1 { "" } else { "s" })}</summary>
                    <p class="muted">{tools.join(", ")}</p>
                </details>
            })}
        </article>
    }
}
