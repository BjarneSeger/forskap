//! Persist the contract even when the artifact is removed but its data is kept.
use forskap_api::plugin::{Compatibility, Manifest, Upgrade};
use semver::Version;
use serde::{Deserialize, Serialize};

use super::{Error, Installation, Registry, Result, State, fingerprint};

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Contract {
    version: Version,
    compatibility: Compatibility,
    credentials: String,
}

impl Contract {
    pub(super) fn new(m: &Manifest) -> Result<Self> {
        let version = Version::parse(&m.version)
            .map_err(|_| Error::InvalidArtifact("expected a SemVer plugin version"))?;
        let mut fields: Vec<_> = m
            .credentials
            .iter()
            .map(|c| (&c.name, c.secret, c.stored))
            .collect();
        // The first visible input currently identifies a direct login.
        let identity = fields
            .iter()
            .find(|(_, secret, stored)| m.authenticate.is_empty() && !secret && !stored)
            .map(|c| c.0);
        fields.sort_unstable();
        Ok(Self {
            version,
            compatibility: m.compatibility.unwrap_or_default(),
            credentials: fingerprint((fields, identity, !m.authenticate.is_empty()))?,
        })
    }

    fn breaking(&self, next: &Self) -> bool {
        self.version.major != next.version.major
            || (self.version.major == 0 && self.version.minor != next.version.minor)
    }

    fn login_changed(&self, next: &Self) -> bool {
        self.credentials != next.credentials || self.compatibility.login != next.compatibility.login
    }
}

impl State {
    pub(in crate::plugins) fn cache_scope(&self, scope: &str) -> String {
        format!("{scope}{}", self.cache_suffix)
    }

    pub(in crate::plugins) fn queue_scope(&self, scope: &str) -> String {
        format!("{scope}{}", self.queue_suffix)
    }
}

impl Registry {
    pub(super) fn upgrade(
        &self,
        name: &str,
        saved: &Installation,
        next: &Contract,
        automatic: bool,
    ) -> Result<Option<Upgrade>> {
        let legacy;
        let old = match &saved.distribution.contract {
            Some(contract) => Some(contract),
            None => {
                legacy = self
                    .get(name)
                    .ok()
                    .filter(|s| s.installation.digest == saved.digest)
                    .map(|s| Contract::new(&s.manifest))
                    .transpose()?;
                legacy.as_ref()
            }
        };
        if let Some(old) = old {
            if automatic && next.version.cmp_precedence(&old.version).is_lt() {
                return Err(Error::ApprovalRequired);
            }
            if !old.breaking(next) {
                if old.compatibility != next.compatibility || old.login_changed(next) {
                    return Err(Error::InvalidArtifact(
                        "changing credentials or compatibility requires a major bump (minor before 1.0)",
                    ));
                }
                return Ok(None);
            }
        }
        if automatic {
            return Err(Error::ApprovalRequired);
        }
        // Without a previous contract, no retained state is safe to reuse.
        let login = old.is_none_or(|old| old.login_changed(next));
        let before = old.map(|o| o.compatibility).unwrap_or_default();
        let cache = login || before.cache == 0 || before.cache != next.compatibility.cache;
        let queue = login || before.queue == 0 || before.queue != next.compatibility.queue;
        Ok(Some(Upgrade {
            from: old.map(|old| old.version.to_string()),
            account: saved.account.clone(),
            linked: saved.link.is_some(),
            login,
            cache,
            queue,
            actions: if queue {
                self.queue_status(name)?.items
            } else {
                Vec::new()
            },
        }))
    }
}
