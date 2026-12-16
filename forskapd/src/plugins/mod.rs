//! Daemon-owned plugin registry. A snapshot holds one immutable installation and login.
mod actions;
mod auth;
mod cache;
mod distribution;
mod error;
mod link;
mod shared;
#[cfg(all(test, target_os = "linux"))]
mod shared_interop;
#[cfg(test)]
mod tests;
mod validate;
mod worker;

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use base64::{Engine as _, engine::general_purpose::STANDARD};
pub(crate) use error::Error;
use error::Result;
use fjall::{Database, Keyspace};
use forskap_api::plugin::Manifest;
use reqwest::cookie::Jar;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Mutex, Notify};

use crate::{config::SharedConfig, secrets::Keychain, wasm};

#[derive(Debug, Default, Clone, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Overrides {
    source: Option<distribution::Config>,
    settings: BTreeMap<String, Value>,
    sync: BTreeMap<String, Schedule>,
    permissions: Permissions,
    search: Option<bool>,
    timezone: Option<String>,
}

#[derive(Debug, Default, Clone, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
struct Schedule {
    interval_secs: Option<u64>,
    stale_after_secs: Option<u64>,
    retention_secs: Option<u64>,
    window_days: Option<u32>,
}

#[derive(Debug, Default, Clone, Deserialize, Serialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
struct Permissions {
    network: Option<Vec<String>>,
    credentials: Option<Vec<String>>,
}

#[derive(Serialize, Deserialize, Clone)]
struct Installation {
    id: String,
    digest: String,
    enabled: bool,
    account: Option<String>,
    #[serde(default)]
    link: Option<link::Link>,
    #[serde(default)]
    login_revision: String,
    #[serde(default)]
    private_login: bool,
    removed: bool,
    #[serde(default)]
    distribution: distribution::State,
}

struct Source {
    installation: Installation,
    manifest: Manifest,
    module: Arc<wasm::Plugin>,
    cookies: std::sync::Mutex<(Option<String>, Arc<Jar>)>,
    writer: Mutex<()>,
}

impl Source {
    fn new(installation: Installation, manifest: Manifest, module: Arc<wasm::Plugin>) -> Self {
        Self {
            installation,
            manifest,
            module,
            cookies: Default::default(),
            writer: Mutex::new(()),
        }
    }

    fn cookies(&self, generation: Option<&str>) -> Arc<Jar> {
        let mut saved = self.cookies.lock().unwrap();
        if saved.0.as_deref() != generation {
            *saved = (generation.map(str::to_owned), Arc::default());
        }
        saved.1.clone()
    }

    fn scope(&self) -> String {
        format!(
            "{}/{}",
            self.installation.id,
            self.installation.account.as_deref().unwrap_or_default()
        )
    }

    fn account(&self, credentials: &Value) -> Result<String> {
        let fields: Vec<_> = self
            .manifest
            .credentials
            .iter()
            .filter(|c| !c.stored)
            .collect();
        if fields.is_empty() {
            return Err(Error::InvalidArguments(
                "plugin does not need credentials".into(),
            ));
        }
        if credentials
            .as_object()
            .is_none_or(|c| c.len() != fields.len())
        {
            return Err(Error::InvalidArguments(
                "expected exactly the declared credential fields".into(),
            ));
        }
        for field in fields {
            if credentials[&field.name]
                .as_str()
                .is_none_or(|v| v.trim().is_empty())
            {
                return Err(Error::InvalidArguments(format!(
                    "missing credential {}",
                    field.name
                )));
            }
        }
        let value = |name: &str| credentials[name].as_str().unwrap_or_default();
        match forskap_plugin::identity_fields(&self.manifest)?.as_slice() {
            [] => Ok(wasm::digest(&serde_json::to_vec(credentials)?)),
            [name] => Ok(value(name).to_owned()),
            names => Ok(names
                .iter()
                .map(|name| {
                    let v = value(name)
                        .replace('%', "%25")
                        .replace(',', "%2C")
                        .replace('=', "%3D");
                    format!("{name}={v}")
                })
                .collect::<Vec<_>>()
                .join(",")),
        }
    }
}

#[derive(Debug, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Outcome {
    Result(Value),
    Queued { id: String },
}

pub struct Registry {
    db: Database,
    records: Keyspace,
    actions: Keyspace,
    artifacts: Keyspace,
    cache: cache::Cache,
    current: RwLock<BTreeMap<String, Arc<Source>>>,
    administration: std::sync::Mutex<BTreeMap<String, std::sync::Weak<Mutex<()>>>>,
    keychain: Keychain,
    config: SharedConfig,
    wake: Arc<Notify>,
}

fn decode(encoded: &str) -> Result<Vec<u8>> {
    if encoded.len() > 64 << 20 {
        return Err(Error::ArtifactTooLarge);
    }
    Ok(STANDARD.decode(encoded)?)
}

impl Registry {
    pub(crate) fn open(
        db: &Database,
        keychain: Keychain,
        config: SharedConfig,
    ) -> Result<Arc<Self>> {
        let records = db.keyspace(
            "plugin_installations_v0",
            fjall::KeyspaceCreateOptions::default,
        )?;
        let artifacts =
            db.keyspace("plugin_artifacts_v0", fjall::KeyspaceCreateOptions::default)?;
        let mut current = BTreeMap::new();
        for row in records.iter() {
            let (key, raw) = row.into_inner()?;
            let saved: Installation = serde_json::from_slice(&raw)?;
            if saved.removed {
                continue;
            }
            let name = std::str::from_utf8(&key)?;
            let restore = || -> Result<Source> {
                let bytes = artifacts
                    .get(name)?
                    .ok_or(Error::InvalidArtifact("missing module"))?
                    .to_vec();
                if saved.digest != wasm::digest(&bytes) {
                    return Err(Error::InvalidArtifact("artifact digest mismatch"));
                }
                let manifest = wasm::extract(&bytes)?;
                if manifest.name != name {
                    return Err(Error::InvalidArtifact("wrong plugin namespace"));
                }
                Ok(Source::new(
                    saved,
                    manifest,
                    Arc::new(wasm::Plugin::from_bytes(bytes)),
                ))
            };
            match restore() {
                Ok(source) => {
                    current.insert(name.to_owned(), Arc::new(source));
                }
                Err(error) => tracing::warn!(name,%error,"plugin unavailable"),
            }
        }
        Ok(Arc::new(Self {
            db: db.clone(),
            records,
            actions: db.keyspace("plugin_actions_v0", fjall::KeyspaceCreateOptions::default)?,
            artifacts,
            cache: cache::Cache::open(db)?,
            current: RwLock::new(current),
            administration: Default::default(),
            keychain,
            config,
            wake: Arc::default(),
        }))
    }

    // A replacement and the previous writer must share a lock, even across uninstall.
    async fn administer(&self, name: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = {
            let mut active = self.administration.lock().unwrap();
            active.retain(|_, v| v.strong_count() > 0);
            let slot = active.entry(name.to_owned()).or_default();
            slot.upgrade().unwrap_or_else(|| {
                let lock = Arc::new(Mutex::new(()));
                *slot = Arc::downgrade(&lock);
                lock
            })
        };
        lock.lock_owned().await
    }

    fn get(&self, name: &str) -> Result<Arc<Source>> {
        self.current
            .read()
            .unwrap()
            .get(name)
            .cloned()
            .ok_or_else(|| Error::UnknownPlugin(name.into()))
    }

    fn overrides(&self, name: &str) -> Overrides {
        self.config
            .read()
            .unwrap()
            .plugins
            .as_ref()
            .and_then(|p| p.get(name))
            .cloned()
            .unwrap_or_default()
    }

    pub(crate) fn public_list(&self) -> Vec<forskap_api::PluginSummary> {
        self.current
            .read()
            .unwrap()
            .values()
            .filter(|s| s.installation.enabled)
            .map(|s| forskap_api::PluginSummary {
                name: s.manifest.name.clone(),
                version: s.manifest.version.clone(),
                about: s.manifest.about.clone(),
            })
            .collect()
    }

    pub(crate) fn enabled_descriptor(&self, name: &str) -> Result<(Manifest, String)> {
        let s = self.get(name)?;
        if !s.installation.enabled {
            return Err(Error::Disabled);
        }
        Ok((s.manifest.clone(), s.installation.digest.clone()))
    }

    pub fn list(&self) -> Vec<Value> {
        self.current
            .read()
            .unwrap()
            .values()
            .map(|s| {
                let m = &s.manifest;
                json!({
                    "name": m.name,
                    "version": m.version,
                    "about": m.about,
                    "enabled": s.installation.enabled,
                })
            })
            .collect()
    }

    pub(crate) fn describe(&self, name: &str) -> Result<(Value, String)> {
        let s = self.get(name)?;
        Ok((
            serde_json::to_value(&s.manifest)?,
            s.installation.digest.clone(),
        ))
    }

    pub(crate) async fn manage(&self, action: &str, name: &str, options: Value) -> Result<Value> {
        if !options.is_object() {
            return Err(Error::InvalidArguments("expected object options".into()));
        }
        match action {
            "status" => return Ok(serde_json::to_value(self.status(name)?)?),
            "queue" => return Ok(serde_json::to_value(self.queue_status(name)?)?),
            "retry" | "dismiss" => return self.manage_action(action, name, &options).await,
            "complete" => return self.complete(name, &options),
            "search" => return self.search(&options),
            "preview" | "install" => return self.install(action, name, options).await,
            "update" | "rollback" => return self.distribution(action, name, options).await,
            _ => {}
        }
        let _admin = self.administer(name).await;
        let s = self.get(name)?;
        let mut saved = s.installation.clone();
        let permissions = self.overrides(name).permissions;
        if action == "link_info" {
            return saved.link_info(&s.manifest, &permissions);
        }
        if matches!(action, "removal_info" | "remove") {
            let actions = self.queue_status(name)?.items;
            let guard = wasm::digest(&serde_json::to_vec(&(
                saved.guard(&permissions)?,
                &actions,
            ))?);
            if action == "removal_info" {
                return Ok(json!({
                    "configured": self.will_reinstall(name)?,
                    "shared": saved.link.is_some() && saved.account.is_some(),
                    "private_login": saved.private_login,
                    "guard": guard, "actions": actions,
                }));
            }
            if options["guard"] != guard {
                return Err(Error::StaleDescriptor);
            }
        }
        if matches!(action, "login" | "logout" | "unlink")
            && options["guard"] != saved.guard(&permissions)?
        {
            return Err(Error::StaleDescriptor);
        }
        if matches!(action, "login" | "logout" | "link" | "unlink") {
            saved.login_revision = distribution::random_id()?;
        }
        match action {
            "enable" => saved.enabled = true,
            "disable" => saved.enabled = false,
            "link" => {
                let session = self.configure(s.clone())?;
                if session.config.permissions != permissions {
                    return Err(Error::StaleDescriptor);
                }
                let (link, account) = self.link(&session, &options).await?;
                saved.link = Some(link);
                saved.account = account;
            }
            "unlink" => saved.detach(),
            "login" => {
                let session = self.configure(s.clone())?;
                if session.config.permissions != permissions {
                    return Err(Error::StaleDescriptor);
                }
                saved.account = Some(self.login(&session, &options["credentials"]).await?);
                saved.private_login |= saved.link.is_none();
            }
            "logout" => {
                self.logout(&s).await?;
                saved.private_login &= saved.link.is_some();
                saved.account = None;
            }
            "remove" => {
                self.check_queue_removal(name, &options)?;
                if options["credentials"] == true {
                    if saved.link.is_some() && saved.account.is_some() {
                        self.logout(&s).await?;
                    }
                    if saved.private_login || (saved.link.is_none() && saved.account.is_some()) {
                        auth::delete(&self.keychain, &saved.id).await?;
                    }
                    saved.private_login = false;
                    saved.account = None;
                }
                saved.detach();
                saved.removed = true;
            }
            _ => {
                return Err(Error::InvalidArguments(format!(
                    "unknown plugin action {action}"
                )));
            }
        }
        let response = if matches!(action, "link" | "unlink") {
            saved.link_info(&s.manifest, &permissions)?
        } else {
            json!({"name":name})
        };
        self.save_installation(&s, saved, &options)?;
        // Retire the selected private copy only after the new mapping is durable.
        if action == "link"
            && options["prefer"] == "daemon"
            && self
                .keychain
                .delete_plugin(&s.installation.id, crate::secrets::Unlock::Never)
                .await
                .is_err()
        {
            tracing::warn!(
                plugin = name,
                "could not remove migrated private credentials"
            );
        }
        Ok(response)
    }

    fn save_installation(&self, s: &Source, saved: Installation, options: &Value) -> Result<()> {
        let name = s.manifest.name.as_str();
        let mut batch = self
            .db
            .batch()
            .durability(Some(fjall::PersistMode::SyncAll));
        if saved.removed {
            batch.remove(&self.artifacts, name);
            batch.remove(&self.artifacts, distribution::previous_key(name));
            if options["purge"] == true {
                self.cache.purge(&mut batch, &format!("{}/", saved.id))?;
            }
            if options["queue"] == "discard" {
                self.discard_actions(name, &mut batch)?;
            }
        }
        batch.insert(&self.records, name, serde_json::to_vec(&saved)?);
        let mut current = self.current.write().unwrap();
        batch.commit()?;
        if saved.removed {
            current.remove(name);
        } else {
            current.insert(
                name.to_owned(),
                Arc::new(Source::new(saved, s.manifest.clone(), s.module.clone())),
            );
        }
        self.wake.notify_one();
        Ok(())
    }
}
