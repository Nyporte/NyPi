//! The hub a terminal holds while it is open (decision D153). Where no hub runs, the terminal
//! that starts a conversation becomes the home's one hub for as long as it lives: the daemon's own
//! service (`serve_parts`), on the hub's socket and beating as the daemon does, so another
//! terminal, `nypi send`, and the hub's commands reach it as they reach the daemon, the supervisor
//! starts no second hub beside it, and no other process writes the planes' files. It starts no channel automatically (a local WeChat login can activate its account),
//! takes no machine, and hosts no board: those are the daemon's (`nypi hub run`). A hub
//! held for one printed answer (`nypi -p`) runs neither the scheduler nor the watchdog, a life too
//! short to take on what they find.

use super::*;

/// The hub this process holds, until `close`.
pub struct Hosted {
    primary: Arc<PrimaryStream>,
    shutdown: CancellationToken,
    serving: Option<tokio::task::JoinHandle<Ended>>,
}

impl Hosted {
    /// Hold the home's hub in this process on `runtime`, its conversation. `rounds` says whether
    /// it runs the scheduler and the watchdog; `admin` is how it runs the hub's commands for the
    /// user. An error when another hub holds the home (its socket answers).
    pub async fn start(runtime: Runtime, rounds: bool, admin: Admin) -> anyhow::Result<Hosted> {
        let paths = runtime.paths.clone();
        let listener = super::claim(&paths)?;
        let shutdown = CancellationToken::new();
        let (opened, open) = oneshot::channel();
        let mut network = Network::direct_only(None);
        network.admin = admin;
        let parts = Parts {
            channels: false,
            telegram: None,
            nodes: None,
            network,
            rounds,
            opened: Some(opened),
            node_socket: None,
            node_serving: None,
        };
        let serving = tokio::spawn(serve_parts(runtime, listener, shutdown.clone(), parts));
        let primary = match open.await {
            Ok(Ok(primary)) => primary,
            // The service ended before its conversation was up: nothing of it runs, and what
            // says a hub is here went with it (taken away by the service while it still held the
            // socket, never after), so the next start finds the home free.
            failed => {
                let _ = serving.await;
                return Err(match failed {
                    Ok(Err(why)) => anyhow::anyhow!("the hub could not start: {why}"),
                    _ => anyhow::anyhow!("the hub stopped as it started"),
                });
            }
        };
        Ok(Hosted { primary, shutdown, serving: Some(serving) })
    }

    /// End the hub: its conversation closes as a terminal's always did (a run under way is
    /// stopped, and reflections on the last tasks save what they learned), then the service
    /// stops, and what says a hub is here is taken away (by the service, while it still holds
    /// the socket: a successor that starts once it is let go keeps its own). What its
    /// reflections had to say.
    pub async fn close(mut self) -> Vec<String> {
        let said = self.primary.thread().close().await;
        self.shutdown.cancel();
        if let Some(serving) = self.serving.take() {
            let _ = serving.await;
        }
        said
    }
}

impl Drop for Hosted {
    /// Not closed (the process is ending another way): the service stops, as the daemon's does,
    /// and a task it cut off is resumed by the next hub.
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}
