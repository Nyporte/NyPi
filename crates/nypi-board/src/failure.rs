//! Why a read of the board's gave nothing (decision D135), as the answer it becomes: what could
//! not be read is a 500, what may not be read a 400, and what is not there a 404. A read that
//! failed never becomes an empty or a default view: the page would show it as "nothing there",
//! and a Save made on it would write it over what the user has.

use hyper::StatusCode;
use nypi_vault::vault::VaultError;

/// A read that gave nothing. The words are for the person at the page: what failed, plainly, with
/// no path of this machine and nothing of the file's content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadError {
    /// It is there, or may be, and could not be read.
    Failed(String),
    /// What was asked for may not be read: a path that leaves the vault, for one.
    Refused(String),
    /// There is no such thing.
    NotFound(String),
}

impl ReadError {
    pub fn status(&self) -> StatusCode {
        match self {
            ReadError::Failed(_) => StatusCode::INTERNAL_SERVER_ERROR,
            ReadError::Refused(_) => StatusCode::BAD_REQUEST,
            ReadError::NotFound(_) => StatusCode::NOT_FOUND,
        }
    }

    /// `what` could not be read, for the reason the system gave: its kind alone, since an error's
    /// own text may name a path.
    pub fn io(what: &str, error: &std::io::Error) -> ReadError {
        ReadError::Failed(format!("{what} could not be read: {}", error.kind()))
    }
}

impl std::fmt::Display for ReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReadError::Failed(why) | ReadError::Refused(why) | ReadError::NotFound(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for ReadError {}

/// Always a failure, a missing file too: whether one that is missing means "there is none" is for
/// the read that knows the file to say.
impl From<std::io::Error> for ReadError {
    fn from(error: std::io::Error) -> Self {
        ReadError::io("a file the board shows", &error)
    }
}

/// A genuinely absent vault or layout folder has no notes. Preserve every other storage failure.
pub(super) fn optional_vault_read<T>(read: Result<T, VaultError>) -> Result<Option<T>, ReadError> {
    match read {
        Ok(value) => Ok(Some(value)),
        Err(VaultError::NotFound(_)) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

impl From<VaultError> for ReadError {
    fn from(error: VaultError) -> Self {
        match error {
            VaultError::Refused(why) => ReadError::Refused(why),
            VaultError::NotFound(why) => ReadError::NotFound(why),
            // Its text names the file by its whole path on this machine.
            VaultError::Io(_) => ReadError::Failed("the vault could not be read".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_failure_is_its_own_answer_and_names_no_path() {
        let io = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "/home/someone/.nypi/self.md: denied");
        let failed = ReadError::from(io);
        assert_eq!(failed.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(failed.to_string(), "a file the board shows could not be read: permission denied");
        let vault = |error: VaultError| ReadError::from(error);
        let failed = vault(VaultError::Io("cannot read /home/someone/.nypi/vault/a.md: denied".into()));
        assert_eq!(failed, ReadError::Failed("the vault could not be read".into()));
        assert_eq!(vault(VaultError::Refused("no".into())).status(), StatusCode::BAD_REQUEST);
        assert_eq!(vault(VaultError::NotFound("none".into())).status(), StatusCode::NOT_FOUND);
    }
}
