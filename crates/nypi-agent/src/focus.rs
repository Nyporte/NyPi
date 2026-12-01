//! Where a run works: a folder on the computer the loop runs on, or on a named device. The
//! harness sets it for each run, and it reaches every tool call of that run in its
//! `ToolContext` and every gate that judges one, so two runs that share their tools (a worker's
//! task and chat's quick reads) never share where they work (decision D129).

use std::path::Path;

use serde::{Deserialize, Serialize};

/// A device (None: this computer) and a folder there.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Focus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    pub folder: String,
}

impl Focus {
    /// A folder on this computer.
    pub fn here(folder: &Path) -> Focus {
        Focus { device: None, folder: folder.display().to_string() }
    }
}

impl std::fmt::Display for Focus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.device {
            Some(device) => write!(f, "{} on {device}", self.folder),
            None => write!(f, "{}", self.folder),
        }
    }
}
