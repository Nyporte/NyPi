//! What the hub says to a device goes over the link the device is on when it is said, not the
//! one a call or a question began on (decisions D74, D94): a call waits out the lease for its
//! device to come back, a cancel goes over the device's current link or its next one, a question
//! about a folder or an update is answered from the device asked only, on any of its links, and a
//! thread holds a device by its name (`ByName`), whichever link its node is on.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use nypi_node::NodeLink;
use nypi_node::proto::{Call, FromNode, PlaceContext, Report, ToNode};
use tokio::sync::{mpsc, oneshot};

use super::{Nodes, RemoteNode};

/// How long an ACP session waits for its device to be back on a link (a relay link replaced by
/// a direct one, a flapping connection) before it is given up (decision D111).
const ACP_RECONNECT_GRACE: Duration = Duration::from_secs(15);

/// How long a node gets to say what a folder holds.
const CONTEXT_WAIT: Duration = Duration::from_secs(5);

/// Questions put to devices that wait for an answer, by id, each with the device it was put to:
/// an answer counts only from that device, on whichever link it is on when it answers.
pub(super) struct Pending<T>(Mutex<HashMap<String, (String, oneshot::Sender<T>)>>);

impl<T> Default for Pending<T> {
    fn default() -> Self {
        Pending(Mutex::default())
    }
}

impl<T> Pending<T> {
    pub(super) fn ask(&self, id: &str, device: &str) -> oneshot::Receiver<T> {
        let (answer, answered) = oneshot::channel();
        self.0.lock().unwrap().insert(id.to_string(), (device.to_string(), answer));
        answered
    }

    pub(super) fn answer(&self, id: &str, device: &str, value: T) {
        let mut pending = self.0.lock().unwrap();
        if pending.get(id).is_some_and(|(asked, _)| asked == device)
            && let Some((_, waiting)) = pending.remove(id)
        {
            let _ = waiting.send(value);
        }
    }

    pub(super) fn forget(&self, id: &str) {
        self.0.lock().unwrap().remove(id);
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.0.lock().unwrap().len()
    }
}

/// Takes a question off its `Pending` when dropped: a wait given up early (its caller dropped)
/// leaves no entry behind for an answer that never comes.
struct Forget<'a, T> {
    pending: &'a Pending<T>,
    id: &'a str,
}

impl<T> Drop for Forget<'_, T> {
    fn drop(&mut self) {
        self.pending.forget(self.id);
    }
}

/// Takes a call off the calls waiting for their node's words when dropped, however the call
/// ends: at its last word, or because whoever waited for it stopped waiting.
struct CallWaiting<'a> {
    waiting: &'a super::Calls,
    id: String,
}

impl Drop for CallWaiting<'_> {
    fn drop(&mut self) {
        self.waiting.lock().unwrap().remove(&self.id);
    }
}

/// Why a question got no answer.
enum Unanswered {
    /// The device was on no link to put it over.
    Away,
    /// No answer within the time it was given.
    Late,
}

impl RemoteNode {
    /// Ask the node to update to `version` (or the latest release), and wait up to `wait` for
    /// its answer: what it did, or why not (decision D98). Asked of the device, over whichever
    /// link it is on.
    pub async fn update(&self, version: Option<String>, wait: Duration) -> Result<String, String> {
        match self.nodes.upgrade() {
            Some(nodes) => nodes.update(&self.name(), version, wait).await,
            None => Err("the hub is stopping".into()),
        }
    }
}

impl Nodes {
    /// The device's link now, waiting up to `grace` for it to be back on one.
    pub(super) async fn link_within(&self, device: &str, grace: Duration) -> Option<Arc<RemoteNode>> {
        let deadline = tokio::time::Instant::now() + grace;
        loop {
            let linked = self.linked.notified();
            tokio::pin!(linked);
            linked.as_mut().enable();
            if let Some(node) = self.get(device).filter(|node| !node.gone.is_cancelled()) {
                return Some(node);
            }
            if tokio::time::timeout_at(deadline, linked).await.is_err() {
                return None;
            }
        }
    }

    pub(super) fn grace(&self) -> Duration {
        ACP_RECONNECT_GRACE.min(self.lease)
    }

    /// Returns once `device` has been off every link for longer than the grace period: a link
    /// replaced by another, or back within the grace, keeps it waiting.
    pub(super) async fn away_past_grace(&self, device: &str) {
        loop {
            match self.get(device).filter(|node| !node.gone.is_cancelled()) {
                Some(link) => link.gone.cancelled().await,
                None => {
                    if self.link_within(device, self.grace()).await.is_none() {
                        return;
                    }
                }
            }
        }
    }

    /// Say `message` to `device` over the link it is on now, waiting a little for one.
    pub(super) async fn tell(&self, device: &str, message: ToNode) -> bool {
        match self.link_within(device, self.grace()).await {
            Some(node) => node.to_node.send(message).is_ok(),
            None => false,
        }
    }

    /// Put `question` (whose id is `id`) to `device` over the link it is on now, and wait up to
    /// `wait` in all for its answer, which may come back on a later link of the device.
    async fn ask<T>(
        &self,
        pending: &Pending<T>,
        device: &str,
        id: &str,
        question: ToNode,
        wait: Duration,
    ) -> Result<T, Unanswered> {
        let answered = pending.ask(id, device);
        let _forget = Forget { pending, id };
        let asking = async {
            if !self.tell(device, question).await {
                return Err(Unanswered::Away);
            }
            answered.await.map_err(|_| Unanswered::Away)
        };
        tokio::time::timeout(wait, asking).await.unwrap_or(Err(Unanswered::Late))
    }

    /// Ask `device` to update to `version` (or the latest release), and wait up to `wait` for
    /// its answer: what it did, or why not (decision D98).
    pub async fn update(&self, device: &str, version: Option<String>, wait: Duration) -> Result<String, String> {
        let id = format!("u-{}", uuid::Uuid::now_v7().simple());
        let question = ToNode::Update { id: id.clone(), version };
        match self.ask(&self.updates, device, &id, question, wait).await {
            Ok((true, message)) => Ok(message),
            Ok((false, message)) => Err(message),
            Err(Unanswered::Away) => Err("the node's link is gone".into()),
            Err(Unanswered::Late) => Err("the node did not answer in time".into()),
        }
    }

    /// What `folder` on `device` says about how to work in it, or None when the device does not
    /// answer within `CONTEXT_WAIT`.
    async fn place_context_of(&self, device: &str, folder: &str) -> Option<PlaceContext> {
        let id = format!("x-{}", uuid::Uuid::now_v7().simple());
        let question = ToNode::ReadPlaceContext { id: id.clone(), folder: folder.to_string() };
        self.ask(&self.asked, device, &id, question, CONTEXT_WAIT).await.ok()
    }

    /// Withdraw call `id` on `device`, over the link the device is on now, or else the one it
    /// comes back on within the lease: the node keeps a call going that long after its link
    /// drops, and a cancel said on the call's own link would be lost once that link is replaced.
    fn cancel_on(self: &Arc<Self>, device: &str, id: &str) {
        let cancel = ToNode::Cancel { id: id.to_string() };
        if let Some(node) = self.get(device).filter(|node| !node.gone.is_cancelled())
            && node.to_node.send(cancel.clone()).is_ok()
        {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        let (nodes, device) = (self.clone(), device.to_string());
        runtime.spawn(async move {
            if let Some(node) = nodes.link_within(&device, nodes.lease).await {
                let _ = node.to_node.send(cancel);
            }
        });
    }
}

#[async_trait]
impl NodeLink for RemoteNode {
    fn report(&self) -> Report {
        self.report.lock().unwrap().clone()
    }

    async fn call(&self, call: Call, events: mpsc::UnboundedSender<FromNode>) {
        let id = call.id.clone();
        let away = |why: &str| FromNode::Refused { id: id.clone(), reason: format!("{} {why}", self.name()) };
        let (answers, mut heard) = mpsc::unbounded_channel();
        self.waiting.lock().unwrap().insert(id.clone(), answers);
        let _waiting = CallWaiting { waiting: &self.waiting, id: id.clone() };
        if self.gone.is_cancelled() || self.to_node.send(ToNode::Call(call)).is_err() {
            let _ = events.send(away("is not connected"));
        } else {
            loop {
                tokio::select! {
                    event = heard.recv() => {
                        let Some(event) = event else { break };
                        let last = event.ends_call();
                        let _ = events.send(event);
                        if last {
                            break;
                        }
                    }
                    // The node keeps the call going and its result in its journal: wait for it
                    // to come back on a new link. Past the lease, say so, and let the model
                    // decide what to do about a step that may or may not have happened.
                    _ = self.gone.cancelled() => {
                        let back = tokio::time::timeout(self.lease, async {
                            while let Some(event) = heard.recv().await {
                                let last = event.ends_call();
                                let _ = events.send(event);
                                if last {
                                    return true;
                                }
                            }
                            false
                        });
                        if !back.await.unwrap_or(false) {
                            let _ = events.send(away("went away during this call; whether it was carried out is not known"));
                        }
                        break;
                    }
                }
            }
        }
    }

    /// Over the device's link as it is now, not necessarily the one the call went out on.
    fn cancel(&self, id: &str) {
        if let Some(nodes) = self.nodes.upgrade() {
            nodes.cancel_on(&self.name(), id);
        }
    }

    async fn place_context(&self, folder: &str) -> Option<PlaceContext> {
        self.nodes.upgrade()?.place_context_of(&self.name(), folder).await
    }

    async fn open_acp(&self, request: nypi_node::AcpOpenRequest) -> Result<nypi_node::NodeAcpSession, String> {
        match self.nodes.upgrade() {
            Some(nodes) => nodes.open_acp_on(&self.name(), self.peer_key.as_deref(), request).await,
            None => Err("the hub is stopping".into()),
        }
    }
}

/// A device by its name, whichever link its node is on at the moment: what a thread whose place
/// is on that device holds, so the thread outlives the node going away and coming back.
pub(super) struct ByName {
    pub(super) nodes: Arc<Nodes>,
    pub(super) name: String,
    /// A harness opened through this handle always belongs to the original pairing, even between rounds.
    pub(super) peer_key: Option<String>,
}

#[async_trait]
impl NodeLink for ByName {
    /// What the node says now, or what it last said before it went away.
    fn report(&self) -> Report {
        match self.nodes.get(&self.name) {
            Some(node) => node.report(),
            None => {
                self.nodes.known.lock().unwrap().get(&self.name).map(|known| known.report.clone()).unwrap_or(Report {
                    health: None,
                    policy: None,
                    identity: nypi_node::proto::Identity {
                        name: self.name.clone(),
                        kind: nypi_node::proto::DeviceKind::Computer,
                        system: String::new(),
                        version: String::new(),
                        home: None,
                    },
                    tools: Vec::new(),
                    running: Vec::new(),
                    relay: false,
                    harnesses: Vec::new(),
                })
            }
        }
    }

    async fn call(&self, call: Call, events: mpsc::UnboundedSender<FromNode>) {
        match self.nodes.get(&self.name) {
            Some(node) => node.call(call, events).await,
            None => {
                let reason = format!("{} is not connected (nypi devices shows when it was last seen)", self.name);
                let _ = events.send(FromNode::Refused { id: call.id, reason });
            }
        }
    }

    fn cancel(&self, id: &str) {
        self.nodes.cancel_on(&self.name, id);
    }

    async fn place_context(&self, folder: &str) -> Option<PlaceContext> {
        self.nodes.get(&self.name)?;
        self.nodes.place_context_of(&self.name, folder).await
    }

    async fn open_acp(&self, request: nypi_node::AcpOpenRequest) -> Result<nypi_node::NodeAcpSession, String> {
        self.nodes.open_acp_on(&self.name, self.peer_key.as_deref(), request).await
    }
}
