//! A binding selects one generation of secrets. Rebinding never reuses a previous owner's
//! cursor or reply context. The two token values are individually scrubbed by the secret store.
use super::api;
use anyhow::Result;
use chrono::{DateTime, Utc};
use nypi_core::config::Paths;
use nypi_vault::secrets::{Handle, Secret, SecretStore};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io;

/// Checked once while the old account can still receive messages. The token stays private.
pub(crate) struct Confirmation {
    pub(super) owner: String,
    bot: String,
    base: String,
    token: Secret,
}

impl Confirmation {
    pub(super) fn read(reply: &Value) -> Result<Self> {
        Ok(Self {
            owner: api::field(reply, "ilink_user_id")?.into(),
            bot: api::field(reply, "ilink_bot_id")?.into(),
            base: api::origin(reply["baseurl"].as_str().unwrap_or(api::ORIGIN))?,
            token: Secret::new(api::field(reply, "bot_token")?),
        })
    }
}

/// No Debug implementation: the cursor and account identifiers stay private.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct State {
    generation: String,
    pub owner: String,
    pub bot: String,
    pub base: String,
    pub cursor: String,
    pub inbound: Option<DateTime<Utc>>,
    pub context: bool,
    pub authorized: bool,
    pub last_poll: Option<DateTime<Utc>>,
    /// Avoid duplicate inputs if the hub stopped between messages of the same page.
    pub processed: std::collections::VecDeque<String>,
}

impl State {
    pub fn bind(paths: &Paths, store: &SecretStore, confirmed: Confirmation) -> Result<Self> {
        let state = Self {
            generation: uuid::Uuid::new_v4().simple().to_string(),
            owner: confirmed.owner,
            bot: confirmed.bot,
            base: confirmed.base,
            cursor: String::new(),
            inbound: None,
            context: false,
            authorized: true,
            last_poll: None,
            processed: Default::default(),
        };
        // Switch the account pointer only after sealing the new token. Keep the previous
        // binding usable if writing the new pointer fails.
        let previous = Self::load(paths)?;
        store.set(&state.handle("bot"), confirmed.token.expose())?;
        if let Err(error) = state.save(paths) {
            let _ = store.remove(&state.handle("bot"));
            return Err(error.into());
        }
        if let Some(previous) = previous {
            store.remove(&previous.handle("context"))?;
            store.remove(&previous.handle("bot"))?;
        }
        Ok(state)
    }

    pub fn handle(&self, kind: &str) -> Handle {
        Handle { scope: "wechat".into(), name: format!("{kind}-{}", self.generation) }
    }

    pub fn load(paths: &Paths) -> io::Result<Option<Self>> {
        let bytes = match std::fs::read(paths.home.join("wechat/account.json")) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "unreadable WeChat binding"))
    }

    pub fn save(&self, paths: &Paths) -> io::Result<()> {
        nypi_vault::atomic::write_private(&paths.home.join("wechat/account.json"), &serde_json::to_vec(self)?)
    }

    /// Require a direct user message from the identity established by the confirmed QR scan.
    pub fn owns(&self, m: &Value) -> bool {
        m["message_type"].as_i64() == Some(1)
            && m["from_user_id"].as_str() == Some(self.owner.as_str())
            && (m["group_id"].is_null() || m["group_id"] == "")
            && (m["to_user_id"].is_null() || m["to_user_id"] == "" || m["to_user_id"] == self.bot)
    }

    /// A conservative local send cutoff. The service itself may close a window sooner.
    pub fn fresh(&self, now: DateTime<Utc>) -> bool {
        self.authorized
            && self.context
            && self.inbound.is_some_and(|at| (0..86_400).contains(&(now - at).num_seconds()))
    }

    /// Use the message's creation time. A replayed or delayed batch cannot reopen a window.
    pub fn receive(&mut self, store: &SecretStore, m: &Value, now: DateTime<Utc>) -> Result<()> {
        let at = m["create_time_ms"].as_i64().and_then(DateTime::from_timestamp_millis);
        if at.zip(self.inbound).is_some_and(|(a, b)| a < b) {
            return Ok(());
        }
        self.context = false;
        self.inbound = at.filter(|at| *at <= now);
        if let Some(token) = m["context_token"].as_str().filter(|s| !s.is_empty()) {
            store.set(&self.handle("context"), token)?;
            self.context = self.inbound.is_some();
        }
        Ok(())
    }
}
