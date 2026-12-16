//! One active login per installation. The host checks the manifest and grants.

use super::{
    Registry, Source,
    error::{Error, Result},
    shared,
    worker::Session,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_json::json;

use crate::secrets::{Keychain, Unlock};

/// Read afresh for each request, including unattended sync.
pub(crate) async fn load(keychain: &Keychain, installation: &str) -> Result<Value> {
    keychain.require()?;
    let bytes = keychain
        .load_plugin(installation, Unlock::Never)
        .await?
        .ok_or(Error::LoginRequired)?;
    serde_json::from_slice::<Value>(&bytes)
        .ok()
        .filter(Value::is_object)
        .ok_or(Error::InvalidKeyringEntry)
}

pub(crate) async fn store(
    keychain: &Keychain,
    installation: &str,
    credentials: &Value,
) -> Result<()> {
    keychain.require()?;
    if !credentials.is_object() {
        return Err(Error::InvalidArguments(
            "expected a credentials object".into(),
        ));
    }
    keychain
        .store_plugin(installation, serde_json::to_vec(credentials)?, Unlock::Ask)
        .await?;
    Ok(())
}

pub(crate) async fn delete(keychain: &Keychain, installation: &str) -> Result<()> {
    keychain.require()?;
    keychain.delete_plugin(installation, Unlock::Ask).await?;
    Ok(())
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Verified {
    account: String,
    credentials: Value,
}

impl Session {
    pub(super) fn validate_login(&self, account: &str, credentials: &Value) -> Result<()> {
        if self.manifest.authenticate.is_empty() {
            if self.source.account(credentials)? != account {
                return Err(Error::IdentityChanged);
            }
            return Ok(());
        }
        let fields = self.manifest.credentials.iter().filter(|c| c.stored);
        if account.trim().is_empty()
            || credentials
                .as_object()
                .is_none_or(|obj| obj.len() != fields.clone().count())
            || fields.into_iter().any(|c| {
                credentials[&c.name]
                    .as_str()
                    .is_none_or(|v| v.trim().is_empty())
            })
        {
            return Err(Error::InvalidOutput("invalid authentication result".into()));
        }
        Ok(())
    }
}

impl Registry {
    pub(super) fn action_grants(&self, s: &Session) -> Result<()> {
        let permissions = &s.config.permissions;
        if permissions.credentials.as_ref().is_some_and(|allowed| {
            s.manifest
                .credentials
                .iter()
                .any(|c| !allowed.contains(&c.name))
        }) {
            return Err(Error::CredentialDenied);
        }
        if permissions
            .network
            .as_ref()
            .is_some_and(|allowed| s.manifest.origins.iter().any(|url| !allowed.contains(url)))
        {
            return Err(Error::NetworkDenied);
        }
        Ok(())
    }

    pub(super) async fn login(&self, s: &Session, credentials: &Value) -> Result<String> {
        let account = s.source.account(credentials)?;
        let info = &s.source.installation;
        self.keychain.require()?;
        self.action_grants(s)?;
        let handler = &s.manifest.authenticate;
        let verified = if handler.is_empty() {
            Verified {
                account,
                credentials: credentials.clone(),
            }
        } else {
            let input = json!({"credentials":credentials,"settings":s.settings});
            let result = self
                .call_network(s, "authenticate", handler, input, None)
                .await?;
            serde_json::from_value(result)
                .map_err(|_| Error::InvalidOutput("invalid authentication response".into()))?
        };
        s.validate_login(&verified.account, &verified.credentials)?;
        self.check(s)?;
        if let Some(link) = &info.link {
            let entry = shared::Entry::new(&self.keychain, &s.manifest.name, &link.login_id)?;
            let _lock = entry.lock().await?;
            if let Some(previous) = entry.read(Unlock::Ask).await?
                && info.account.as_ref() != Some(&previous.account)
            {
                return Err(Error::IdentityChanged);
            }
            self.check(s)?;
            entry
                .write(&verified.account, verified.credentials, Unlock::Ask)
                .await?;
        } else if handler.is_empty() {
            store(&self.keychain, &info.id, credentials).await?;
        } else {
            store(&self.keychain, &info.id, &serde_json::to_value(&verified)?).await?;
        }
        Ok(verified.account)
    }

    pub(super) async fn logout(&self, source: &Source) -> Result<()> {
        let info = &source.installation;
        let Some(link) = &info.link else {
            return delete(&self.keychain, &info.id).await;
        };
        if source.manifest.credentials.is_empty() {
            return Ok(());
        }
        let entry = shared::Entry::new(&self.keychain, &source.manifest.name, &link.login_id)?;
        let _lock = entry.lock().await?;
        if let Some(previous) = entry.read(Unlock::Ask).await? {
            if info.account.as_ref() != Some(&previous.account) {
                return Err(Error::IdentityChanged);
            }
            entry.delete().await?;
        }
        Ok(())
    }

    pub(super) async fn session_credentials(&self, s: &Session) -> Result<(Value, Option<String>)> {
        self.action_grants(s)?;
        if s.manifest.credentials.is_empty() {
            return Ok((json!({}), None));
        }
        let info = &s.source.installation;
        let account = info.account.as_deref().ok_or(Error::LoginRequired)?;
        let (credentials, generation) = if let Some(link) = &info.link {
            let entry = shared::Entry::new(&self.keychain, &s.manifest.name, &link.login_id)?;
            let login = entry
                .read(Unlock::Never)
                .await?
                .ok_or(Error::LoginRequired)?;
            if login.account != account {
                return Err(Error::IdentityChanged);
            }
            (login.credentials, Some(login.generation))
        } else {
            let values = load(&self.keychain, &info.id).await?;
            if s.manifest.authenticate.is_empty() {
                (values, None)
            } else {
                let verified: Verified =
                    serde_json::from_value(values).map_err(|_| Error::InvalidKeyringEntry)?;
                if verified.account != account {
                    return Err(Error::IdentityChanged);
                }
                (verified.credentials, None)
            }
        };
        s.validate_login(account, &credentials)?;
        Ok((credentials, generation))
    }

    pub(super) async fn renew(
        &self,
        s: &Session,
        credentials: Value,
        generation: Option<&str>,
    ) -> Result<()> {
        self.check(s)?;
        let info = &s.source.installation;
        let verified = Verified {
            account: info.account.clone().ok_or(Error::LoginRequired)?,
            credentials,
        };
        if s.manifest.authenticate.is_empty() {
            return Err(Error::InvalidOutput("unexpected renewal".into()));
        }
        s.validate_login(&verified.account, &verified.credentials)?;
        if let Some(link) = &info.link {
            let entry = shared::Entry::new(&self.keychain, &s.manifest.name, &link.login_id)?;
            let _lock = entry.lock().await?;
            let current = entry
                .read(Unlock::Never)
                .await?
                .ok_or(Error::LoginRequired)?;
            if current.account != verified.account
                || Some(current.generation.as_str()) != generation
            {
                return Err(Error::Superseded("shared login changed"));
            }
            self.check(s)?;
            entry
                .write(&verified.account, verified.credentials, Unlock::Never)
                .await?;
        } else {
            self.keychain
                .store_plugin(&info.id, serde_json::to_vec(&verified)?, Unlock::Never)
                .await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Error as DaemonError;
    use crate::secrets::{Credentials, FakeKeychain, Token};
    use serde_json::json;

    #[tokio::test]
    async fn replacement_and_logout_affect_only_the_requested_installation() {
        let fake = FakeKeychain::locked(Some(Credentials {
            host: "gitlab.test".into(),
            token: Token::new("gitlab-token"),
        }));
        fake.unlock();
        let keychain = Keychain::Fake(fake.clone());
        let first = json!({"user":"alice", "password":"first"});
        let second = json!({"user":"alice", "password":"second"});
        let replacement = json!({"user":"bob", "password":"new"});

        store(&keychain, "one", &first).await.unwrap();
        assert!(load(&keychain, "two").await.is_err());
        store(&keychain, "two", &second).await.unwrap();
        assert_eq!(load(&keychain, "one").await.unwrap(), first);
        store(&keychain, "one", &replacement).await.unwrap();
        assert_eq!(load(&keychain, "one").await.unwrap(), replacement);
        delete(&keychain, "one").await.unwrap();
        delete(&keychain, "one").await.unwrap();
        assert!(load(&keychain, "one").await.is_err());
        assert_eq!(load(&keychain, "two").await.unwrap(), second);
        assert_eq!(fake.held().unwrap().token.expose(), "gitlab-token");
        keychain.delete(Unlock::Ask).await.unwrap();
        assert_eq!(load(&keychain, "two").await.unwrap(), second);
    }

    #[tokio::test]
    async fn only_login_and_logout_may_prompt() {
        let fake = std::sync::Arc::new(FakeKeychain::default());
        let keychain = Keychain::Fake(fake.clone());
        let credentials = json!({"password":"secret"});
        store(&keychain, "one", &credentials).await.unwrap();
        assert_eq!(load(&keychain, "one").await.unwrap(), credentials);
        assert_eq!(fake.asked(), 1);

        fake.lock();
        let error = load(&keychain, "one").await.unwrap_err();
        assert!(matches!(
            error,
            Error::Keychain(DaemonError::KeychainLocked)
        ));
        assert_eq!(fake.asked(), 1);
        assert!(store(&keychain, "one", &json!({})).await.is_err());
        assert!(delete(&keychain, "one").await.is_err());
        assert_eq!(fake.asked(), 3);

        fake.unlock();
        assert_eq!(load(&keychain, "one").await.unwrap(), credentials);
        assert_eq!(fake.asked(), 3);
    }

    #[tokio::test]
    async fn dry_run_stops_before_any_keychain_call() {
        let keychain = Keychain::disabled();
        for error in [
            load(&keychain, "one").await.unwrap_err(),
            store(&keychain, "one", &json!({})).await.unwrap_err(),
            delete(&keychain, "one").await.unwrap_err(),
        ] {
            assert!(matches!(error, Error::Keychain(DaemonError::NoKeychain)));
        }
        assert_eq!(keychain.refused(), 0);
    }

    #[tokio::test]
    async fn invalid_credentials_are_never_returned_or_printed() {
        let keychain = Keychain::Fake(Default::default());
        assert!(store(&keychain, "one", &json!("secret")).await.is_err());
        for bytes in [br#"["secret"]"#.as_slice(), b"secret"] {
            keychain
                .store_plugin("one", bytes.to_vec(), Unlock::Ask)
                .await
                .unwrap();
            let error = load(&keychain, "one").await.unwrap_err();
            assert!(!format!("{error:?}").contains("secret"));
        }
    }
}
