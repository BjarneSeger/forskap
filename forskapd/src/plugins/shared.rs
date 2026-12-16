//! Shared login format and cross-process mutation lock.
use std::fs::{DirBuilder, File};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Error, Result, distribution::random_id};
use crate::secrets::{Keychain, Unlock};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Login {
    version: u8,
    plugin: String,
    pub account: String,
    pub credentials: Value,
    pub generation: String,
}

pub(super) fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

pub(super) struct Entry<'a> {
    keychain: &'a Keychain,
    plugin: &'a str,
    id: &'a str,
}

impl<'a> Entry<'a> {
    pub fn new(keychain: &'a Keychain, plugin: &'a str, id: &'a str) -> Result<Self> {
        if !cfg!(target_os = "linux") {
            return Err(Error::InvalidConfiguration(
                "shared logins require Linux Secret Service".into(),
            ));
        }
        if !valid_id(id) {
            return Err(Error::InvalidArguments("invalid shared login ID".into()));
        }
        keychain.require()?;
        Ok(Self {
            keychain,
            plugin,
            id,
        })
    }

    pub async fn lock(&self) -> Result<File> {
        let failure = || {
            Error::Keychain(crate::error::Error::Secrets(
                "cannot lock shared login".into(),
            ))
        };
        let state = dirs::state_dir().ok_or_else(failure)?;
        #[cfg(test)]
        let state = match self.keychain {
            Keychain::Fake(fake) => fake.state_dir().to_owned(),
            _ => state,
        };
        let dir = state.join("forskap/standalone");
        let path = dir.join(format!("{}.lock", self.id));
        tokio::task::spawn_blocking(move || -> std::io::Result<File> {
            DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
            let file = File::options()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .mode(0o600)
                .open(path)?;
            file.lock()?;
            Ok(file)
        })
        .await
        .map_err(|_| failure())?
        .map_err(|_| failure())
    }

    pub async fn read(&self, unlock: Unlock) -> Result<Option<Login>> {
        let Some(bytes) = self.keychain.load_shared(self.id, unlock).await? else {
            return Ok(None);
        };
        let login: Login =
            serde_json::from_slice(&bytes).map_err(|_| Error::InvalidKeyringEntry)?;
        if login.version != 1
            || login.plugin != self.plugin
            || login.account.trim().is_empty()
            || !valid_id(&login.generation)
        {
            return Err(Error::InvalidKeyringEntry);
        }
        Ok(Some(login))
    }

    // Caller holds the lock from the matching read through the mutation.
    pub async fn write(&self, account: &str, credentials: Value, unlock: Unlock) -> Result<()> {
        let login = Login {
            version: 1,
            plugin: self.plugin.into(),
            account: account.into(),
            credentials,
            generation: random_id()?,
        };
        self.keychain
            .store_shared(self.id, serde_json::to_vec(&login)?, unlock)
            .await?;
        Ok(())
    }

    pub async fn delete(&self) -> Result<()> {
        self.keychain.delete_shared(self.id, Unlock::Ask).await?;
        Ok(())
    }
}
