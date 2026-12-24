//! Private credential bytes and their persisted login binding.

use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::config::{self, StateStore};
use crate::session::CredentialSource;

#[derive(Clone, Serialize, Deserialize)]
pub struct TokenSet {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at_unix: u64,
}

impl TokenSet {
    pub fn is_expired(&self) -> bool {
        self.expires_at_unix.saturating_sub(30) <= now_unix()
    }
}

/// Non-secret identity of one completed login. Refresh keeps this generation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionStamp {
    pub server_url: String,
    pub generation: u64,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct SessionBinding {
    #[serde(flatten)]
    pub stamp: SessionStamp,
    pub authority_url: String,
}

/// The tokens of a login, bound to its server and authority.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct StoredCredentials {
    #[serde(flatten)]
    pub tokens: TokenSet,
    pub session: SessionBinding,
}

/// The tokens `credentials` names, or `None` when nothing is stored.
pub fn load_tokens(credentials: &CredentialSource) -> Result<Option<TokenSet>> {
    if let Some(tokens) = invocation_tokens(credentials) {
        return Ok(Some(tokens));
    }
    Ok(CredentialStore::configured()?
        .load()?
        .map(|stored| stored.tokens))
}

/// Present an invocation token as a token set.
///
/// The token belongs to this session alone, so it carries no refresh token and
/// never expires from this program's point of view: there is nothing to refresh
/// it with, and the server decides when it stops being accepted.
pub(super) fn invocation_tokens(credentials: &CredentialSource) -> Option<TokenSet> {
    match credentials {
        CredentialSource::Invocation(secret) => Some(TokenSet {
            access_token: secret.expose().to_string(),
            refresh_token: None,
            expires_at_unix: u64::MAX,
        }),
        CredentialSource::Stored => None,
    }
}

#[derive(Clone)]
pub(super) struct CredentialStore {
    pub state: StateStore,
}

impl CredentialStore {
    pub(super) fn configured() -> Result<Self> {
        Ok(Self {
            state: StateStore::configured()?,
        })
    }

    fn path(&self) -> PathBuf {
        self.state.directory.join("credentials.json")
    }

    pub(super) fn load(&self) -> Result<Option<StoredCredentials>> {
        let path = self.path();
        match fs::read_to_string(&path) {
            Ok(json) => serde_json::from_str(&json).map(Some).with_context(|| {
                format!(
                    "parse credentials {}; run `semctl auth login`",
                    path.display()
                )
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => {
                Err(error).with_context(|| format!("read credentials {}", path.display()))
            }
        }
    }

    /// The caller holds the shared state lock through publication.
    pub(super) fn save(&self, credentials: &StoredCredentials) -> Result<()> {
        let json = serde_json::to_vec_pretty(credentials).context("serialize credentials")?;
        config::atomic_write_private(&self.path(), &json)
    }

    /// The caller advances the generation before removal. A failed removal
    /// therefore leaves unusable credentials instead of reviving an older login.
    pub(super) fn clear(&self) -> Result<()> {
        let path = self.path();
        match fs::remove_file(&path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                Err(error).with_context(|| format!("clear credentials {}", path.display()))
            }
            _ => Ok(()),
        }
    }
}

pub(crate) fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}
