//! Private standalone integration. The guard pins a review or invocation to a login.
use super::{
    Error, Installation, Permissions, Registry, Result, distribution::random_id, shared,
    worker::Session,
};
use crate::{secrets::Unlock, wasm};
use forskap_api::plugin::Manifest;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Link {
    pub login_id: String,
    binding: String,
    schema: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Preference {
    Standalone,
    Daemon,
    None,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    guard: String,
    login_id: String,
    prefer: Preference,
    account: String,
}

fn schema(m: &Manifest) -> Result<String> {
    let fields: Vec<_> = m
        .credentials
        .iter()
        .map(|c| (&c.name, c.secret, c.stored))
        .collect();
    let mut origins = m.origins.clone();
    origins.sort();
    Ok(wasm::digest(&serde_json::to_vec(&(
        &m.name,
        fields,
        &m.authenticate,
        origins,
    ))?))
}

impl Installation {
    pub(super) fn check_link(&self, m: &Manifest) -> Result<()> {
        let Some(link) = &self.link else {
            return Ok(());
        };
        if !cfg!(target_os = "linux") && !m.credentials.is_empty() {
            return Err(Error::InvalidConfiguration(
                "shared logins require Linux Secret Service".into(),
            ));
        }
        if link.schema != schema(m)?
            || !shared::valid_id(&link.login_id)
            || !shared::valid_id(&link.binding)
        {
            return Err(Error::InvalidConfiguration(
                "credential schema or origins changed, unlink before upgrading".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn guard(&self, permissions: &Permissions) -> Result<String> {
        Ok(wasm::digest(&serde_json::to_vec(&(self, permissions))?))
    }

    pub(super) fn link_info(&self, m: &Manifest, permissions: &Permissions) -> Result<Value> {
        let network: Vec<_> = m
            .origins
            .iter()
            .filter(|url| {
                permissions
                    .network
                    .as_ref()
                    .is_none_or(|allowed| allowed.contains(url))
            })
            .collect();
        Ok(json!({
            "account": self.account.as_deref().unwrap_or_default(),
            "login_id": self.link.as_ref().map(|link| link.login_id.as_str()).unwrap_or_default(),
            "binding": self.link.as_ref().map(|link| link.binding.as_str()).unwrap_or_default(),
            "revision": self.digest,
            "guard": self.guard(permissions)?,
            "network": network,
        }))
    }

    pub(super) fn detach(&mut self) {
        if self.link.take().is_some() {
            self.account = None;
        }
    }
}

impl Registry {
    pub(super) async fn link(
        &self,
        s: &Session,
        options: &Value,
    ) -> Result<(Link, Option<String>)> {
        let info = &s.source.installation;
        let request = Request::deserialize(options).map_err(|_| {
            Error::InvalidArguments("expected guard, login_id, prefer and account".into())
        })?;
        if request.guard != info.guard(&s.config.permissions)? {
            return Err(Error::StaleDescriptor);
        }
        if !info.enabled {
            return Err(Error::Disabled);
        }
        if info.link.is_some() {
            return Err(Error::InvalidArguments("plugin already linked".into()));
        }
        self.action_grants(s)?;
        let link = Link {
            login_id: request.login_id,
            binding: random_id()?,
            schema: schema(&s.manifest)?,
        };
        if s.manifest.credentials.is_empty() {
            if !matches!(request.prefer, Preference::None)
                || !request.account.is_empty()
                || !shared::valid_id(&link.login_id)
            {
                return Err(Error::InvalidArguments("expected an empty login".into()));
            }
            return Ok((link, None));
        }
        let entry = shared::Entry::new(&self.keychain, &s.manifest.name, &link.login_id)?;
        let _lock = entry.lock().await?;
        let current = entry.read(Unlock::Ask).await?;
        match request.prefer {
            Preference::Standalone => {
                let current = current.ok_or(Error::LoginRequired)?;
                if request.account != current.account {
                    return Err(Error::AccountMismatch);
                }
                s.validate_login(&current.account, &current.credentials)?;
            }
            Preference::Daemon => {
                if current.is_some() || info.account.as_ref() != Some(&request.account) {
                    return Err(Error::AccountMismatch);
                }
                let (credentials, _) = self.session_credentials(s).await?;
                self.check(s)?;
                entry
                    .write(&request.account, credentials, Unlock::Ask)
                    .await?;
            }
            Preference::None => {
                if current.is_some() || !request.account.is_empty() || info.account.is_some() {
                    return Err(Error::AccountMismatch);
                }
            }
        }
        self.check(s)?;
        Ok((
            link,
            (!request.account.is_empty()).then_some(request.account),
        ))
    }
}
