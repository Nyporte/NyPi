//! The daemon owns one account worker. A confirmed replacement goes through this service so
//! its old poll, sends and cursor writes finish before the new account becomes active.
use super::{Confirmation, NAME, Wechat, save_binding};
use crate::channels::Channel;
use crate::daemon::{Port, log};
use anyhow::{Result, anyhow};
use nypi_core::config::Paths;
use std::sync::Arc;
use tokio::sync::{Mutex, RwLock, mpsc, oneshot};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

/// This handle is given only to the local user-socket handler. The token stays in the hub.
#[derive(Clone)]
pub(crate) struct Binder {
    changes: mpsc::Sender<Replacement>,
    live: Arc<Live>,
}

struct Replacement {
    confirmed: Confirmation,
    done: oneshot::Sender<Result<()>>,
}

impl Binder {
    pub(crate) async fn deliver(&self, text: &str) -> bool {
        self.live.deliver_notice(text).await
    }

    pub(crate) async fn replace(&self, confirmed: Confirmation) -> Result<()> {
        let (done, result) = oneshot::channel();
        self.changes.send(Replacement { confirmed, done }).await.map_err(|_| anyhow!("hub is stopping"))?;
        result.await.map_err(|_| anyhow!("hub stopped during binding"))?
    }
}

pub(crate) struct Live {
    paths: Paths,
    retry: nypi_ai::retry::RetryPolicy,
    active: RwLock<Option<Arc<Wechat>>>,
    replacements: Mutex<mpsc::Receiver<Replacement>>,
}

impl Live {
    pub(crate) fn new(paths: &Paths, retry: &nypi_ai::retry::RetryPolicy, start_bound: bool) -> (Arc<Self>, Binder) {
        let (send, receive) = mpsc::channel(1);
        let active = if start_bound {
            Wechat::open(paths, retry)
                .map(Arc::new)
                .inspect_err(|_| log("WeChat is unavailable; check its binding with nypi wechat-login"))
                .ok()
        } else {
            None
        };
        let live = Self {
            paths: paths.clone(),
            retry: retry.clone(),
            active: RwLock::new(active),
            replacements: Mutex::new(receive),
        };
        let live = Arc::new(live);
        (live.clone(), Binder { changes: send, live })
    }
}

#[async_trait::async_trait]
impl Channel for Live {
    fn name(&self) -> &'static str {
        NAME
    }

    fn active(&self) -> bool {
        self.active.try_read().is_ok_and(|slot| slot.as_ref().is_some_and(|account| !account.stopped.is_cancelled()))
    }

    async fn deliver_notice(&self, text: &str) -> bool {
        // Hold the read side through the bounded send. A rebind cannot acknowledge a switch
        // while a notice to the old account is still being dispatched.
        match self.active.read().await.as_ref() {
            Some(account) => account.deliver_notice(text).await,
            None => false,
        }
    }

    async fn run(self: Arc<Self>, port: Port, shutdown: CancellationToken) {
        self.serve(shutdown, move |account, stop| account.run(port.clone(), stop)).await;
    }
}

impl Live {
    /// A replacement is acknowledged after its worker is started. A worker belongs to this
    /// service's join set even if its terminal disconnects after confirming the QR.
    async fn serve<F>(&self, shutdown: CancellationToken, start: impl Fn(Arc<Wechat>, CancellationToken) -> F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let mut replacements = self.replacements.lock().await;
        let mut workers = JoinSet::new();
        let mut stop = shutdown.child_token();
        if let Some(account) = self.active.read().await.clone() {
            workers.spawn(start(account, stop.clone()));
        }
        loop {
            let request = tokio::select! {
                biased;
                _ = shutdown.cancelled() => None,
                request = replacements.recv() => request,
            };
            let mut active = self.active.write().await;
            stop.cancel();
            while workers.join_next().await.is_some() {}
            let previously_active = active.take().is_some();
            let Some(request) = request else { break };
            // If confirmation could not be persisted, reopen the last durable binding.
            let saved = save_binding(&self.paths, request.confirmed);
            if saved.is_err() && !previously_active {
                let _ = request.done.send(saved);
                continue;
            }
            let opened = Wechat::open(&self.paths, &self.retry);
            let result = match opened {
                Ok(account) => {
                    stop = shutdown.child_token();
                    let account = Arc::new(account);
                    workers.spawn(start(account.clone(), stop.clone()));
                    *active = Some(account);
                    saved
                }
                Err(error) => saved.and(Err(error)),
            };
            let _ = request.done.send(result);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nypi_core::config::Settings;
    use nypi_vault::secrets::SecretStore;
    use serde_json::json;

    /// Simulated polls have the same stop/join boundary as an iLink poll. The previous worker
    /// writes its last checkpoint on shutdown to exercise a real rebind race, without a network.
    #[tokio::test]
    async fn first_binding_and_rebinding_replace_only_the_account_worker() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths { home: home.path().into() };
        let (live, binder) = Live::new(&paths, &Settings::default().retry, false);
        let stop = CancellationToken::new();
        let service = live.clone();
        let stopping = stop.clone();
        let (events, mut seen) = mpsc::unbounded_channel();
        let running = tokio::spawn(async move {
            service
                .serve(stopping, move |account, ending| {
                    let events = events.clone();
                    async move {
                        let owner = account.state.lock().await.owner.clone();
                        events.send((owner.clone(), true)).unwrap();
                        ending.cancelled().await;
                        let mut state = account.state.lock().await;
                        state.cursor = "final-checkpoint".into();
                        state.save(&account.paths).unwrap();
                        events.send((owner, false)).unwrap();
                    }
                })
                .await
        });
        let confirmation =
            |user: &str, token: &str| json!({"ilink_user_id":user,"ilink_bot_id":"bot","bot_token":token});
        assert!(!live.active());
        binder.replace(Confirmation::read(&confirmation("first", "first-test-token")).unwrap()).await.unwrap();
        assert_eq!(seen.recv().await.unwrap(), ("first".into(), true));
        assert!(live.active());
        let first = super::super::State::load(&paths).unwrap().unwrap();
        binder.replace(Confirmation::read(&confirmation("second", "second-test-token")).unwrap()).await.unwrap();
        assert_eq!(seen.recv().await.unwrap(), ("first".into(), false));
        assert_eq!(seen.recv().await.unwrap(), ("second".into(), true));
        let next = super::super::State::load(&paths).unwrap().unwrap();
        assert_eq!(next.owner, "second");
        assert!(next.cursor.is_empty() && !next.context);
        let from = |user: &str| json!({"message_type":1,"from_user_id":user, "to_user_id":"bot"});
        assert!(next.owns(&from("second")) && !next.owns(&from("first")));
        assert!(SecretStore::open(&paths.home).unwrap().get(&first.handle("bot")).unwrap().is_none());
        assert!(Settings::load(&paths, &paths.home).unwrap().channels.wechat.enabled);
        let initial = super::super::login_lock(&paths).unwrap();
        assert!(super::super::login_lock(&paths).is_err());
        drop(initial);
        stop.cancel();
        running.await.unwrap();
        assert_eq!(seen.recv().await.unwrap(), ("second".into(), false));
        assert!(!live.active());
    }
}
