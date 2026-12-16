//! Stage configured modules outside administration, then check trust and switch in one batch.
mod oci;
#[cfg(test)]
mod tests;
mod upgrade;

use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use forskap_api::plugin::{Manifest, Upgrade};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Error, Installation, Overrides, Registry, Result, Source};
use crate::wasm;
use upgrade::Contract;

// Same raw size as a 64 MiB base64 upload.
const MAX_BYTES: u64 = forskap_plugin::MAX_ARTIFACT as u64;

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Default)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Config {
    path: Option<PathBuf>,
    oci: Option<String>,
    docker_auth: bool,
    token_hosts: Vec<String>,
    sha256: Option<String>,
    automatic: bool,
}

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct State {
    contract: Option<Contract>,
    cache_suffix: String,
    queue_suffix: String,
    generation: String,
    approved_source: Option<String>,
    previous: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Options {
    approve: bool,
    revision: Option<String>,
    approval: Option<String>,
    purge: bool,
    discard: bool,
}

struct Stage<'a> {
    action: &'a str,
    saved: Option<Installation>,
    config: Overrides,
    source: String,
    approved_source: Option<String>,
    warnings: Vec<&'static str>,
}

struct Candidate {
    bytes: Vec<u8>,
    manifest: Manifest,
    revision: String,
}

pub(super) fn previous_key(name: &str) -> String {
    format!("previous/{name}")
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

pub(super) fn random_id() -> Result<String> {
    let mut id = [0; 16];
    getrandom::fill(&mut id)?;
    Ok(hex::encode(id))
}

fn fingerprint(value: impl Serialize) -> Result<String> {
    Ok(wasm::digest(&serde_json::to_vec(&value)?))
}

impl Config {
    fn identity(&self) -> Result<String> {
        let source = (&self.path, &self.oci, &self.sha256);
        if !self.docker_auth && self.token_hosts.is_empty() {
            return fingerprint(source);
        }
        fingerprint((source, self.docker_auth, &self.token_hosts))
    }

    fn label(&self) -> Result<String> {
        if self.sha256.as_deref().is_some_and(|s| !valid_digest(s)) {
            return Err(Error::InvalidConfiguration(
                "expected 64 lowercase SHA-256 hex digits".into(),
            ));
        }
        match (&self.path, &self.oci) {
            (Some(_), None) if self.docker_auth || !self.token_hosts.is_empty() => {
                Err(Error::InvalidConfiguration(
                    "docker_auth and token_hosts require source.oci".into(),
                ))
            }
            (Some(path), None) if path.is_absolute() => Ok(path.display().to_string()),
            (None, Some(reference)) => {
                let mut label = format!("oci://{reference}");
                if self.docker_auth {
                    label.push_str(" (Docker login)");
                }
                if !self.token_hosts.is_empty() {
                    label.push_str(&format!(
                        " (trusted token hosts: {})",
                        self.token_hosts.join(", ")
                    ));
                }
                Ok(label)
            }
            _ => Err(Error::InvalidConfiguration(
                "set one absolute source.path or source.oci".into(),
            )),
        }
    }

    fn unpinned(&self) -> bool {
        self.sha256.is_none() && !self.oci.as_ref().is_some_and(|s| s.contains('@'))
    }

    async fn read(&self) -> Result<Vec<u8>> {
        if let Some(reference) = &self.oci {
            return Ok(oci::pull(reference, self.docker_auth, &self.token_hosts).await?);
        }
        let path = self
            .path
            .clone()
            .ok_or_else(|| Error::InvalidConfiguration("missing source path".into()))?;
        tokio::task::spawn_blocking(move || {
            let read = || -> std::io::Result<Vec<u8>> {
                if !path.metadata()?.is_file() {
                    return Err(std::io::Error::other("expected a regular file"));
                }
                let mut bytes = Vec::new();
                std::fs::File::open(&path)?
                    .take(MAX_BYTES + 1)
                    .read_to_end(&mut bytes)?;
                Ok(bytes)
            };
            read().map_err(|e| {
                Error::InvalidConfiguration(format!("reading {}: {e}", path.display()))
            })
        })
        .await
        .map_err(wasm::Error::Join)?
    }
}

impl Candidate {
    fn validate(
        bytes: Vec<u8>,
        name: &str,
        pin: Option<&str>,
        unchanged: Option<&str>,
    ) -> Result<Option<Self>> {
        if bytes.len() as u64 > MAX_BYTES {
            return Err(Error::ArtifactTooLarge);
        }
        let revision = wasm::digest(&bytes);
        if pin.is_some_and(|pin| pin != revision) {
            return Err(Error::InvalidArtifact("artifact digest mismatch"));
        }
        if unchanged == Some(&revision) {
            return Ok(None);
        }
        let manifest = wasm::extract(&bytes)?;
        if manifest.name != name {
            return Err(Error::InvalidArtifact("wrong plugin namespace"));
        }
        Ok(Some(Self {
            bytes,
            manifest,
            revision,
        }))
    }

    fn check_grants(&self, current: Option<&Manifest>) -> Result<()> {
        let expanded = self
            .manifest
            .origins
            .iter()
            .any(|url| current.is_none_or(|m| !m.origins.contains(url)))
            || self.manifest.credentials.iter().any(|field| {
                current.is_none_or(|m| {
                    !m.credentials.iter().any(|old| {
                        old.name == field.name
                            && old.secret == field.secret
                            && old.stored == field.stored
                    })
                })
            });
        if expanded {
            return Err(Error::ApprovalRequired);
        }
        Ok(())
    }
}

impl Registry {
    fn saved_installation(&self, name: &str) -> Result<Option<Installation>> {
        Ok(self
            .records
            .get(name)?
            .map(|v| serde_json::from_slice(&v))
            .transpose()?)
    }

    pub(super) fn will_reinstall(&self, name: &str) -> Result<bool> {
        let Some(config) = self.overrides(name).source.filter(|c| c.automatic) else {
            return Ok(false);
        };
        let approved = self
            .get(name)?
            .installation
            .distribution
            .approved_source
            .clone();
        Ok(approved == Some(config.identity()?))
    }

    pub(super) async fn install(
        &self,
        action: &str,
        name: &str,
        mut options: Value,
    ) -> Result<Value> {
        let artifact = options
            .as_object_mut()
            .and_then(|o| o.remove("artifact"))
            .ok_or(Error::InvalidArtifact("missing artifact"))?;
        let bytes = super::decode(
            artifact
                .as_str()
                .ok_or(Error::InvalidArtifact("missing artifact"))?,
        )?;
        let options: Options = serde_json::from_value(options).map_err(Error::InvalidOptions)?;
        let manifest = wasm::extract(&bytes)?;
        if action == "install" && (name != manifest.name || !options.approve)
            || action == "preview" && options.approve
        {
            return Err(Error::ApprovalRequired);
        }
        let stage = Stage {
            action: "install",
            saved: self.saved_installation(&manifest.name)?,
            config: self.overrides(&manifest.name),
            source: "local file".into(),
            approved_source: None,
            warnings: vec![],
        };
        let candidate = Candidate {
            revision: wasm::digest(&bytes),
            manifest,
            bytes,
        };
        self.review(stage, candidate, Some(options)).await
    }

    async fn review(
        &self,
        stage: Stage<'_>,
        candidate: Candidate,
        request: Option<Options>,
    ) -> Result<Value> {
        let name = candidate.manifest.name.as_str();
        if request.is_none() {
            match &stage.saved {
                Some(old) if old.removed => {
                    if old.digest != candidate.revision {
                        return Err(Error::ApprovalRequired);
                    }
                }
                Some(_) => candidate.check_grants(Some(&self.get(name)?.manifest))?,
                None => candidate.check_grants(None)?,
            }
        }
        let contract = Contract::new(&candidate.manifest)?;
        let upgrade = match &stage.saved {
            Some(old) if old.digest != candidate.revision => {
                self.upgrade(name, old, &contract, request.is_none())?
            }
            _ => None,
        };
        if let Some(options) = &request {
            let approval = fingerprint((
                stage.action,
                name,
                &candidate.revision,
                &stage.saved,
                &stage.config.source,
                &stage.config.permissions,
                &upgrade,
            ))?;
            if !options.approve {
                let current = self.get(name).ok();
                let previous = current.as_ref().map(|s| &s.manifest);
                return Ok(json!({
                    "descriptor": candidate.manifest, "revision": candidate.revision, "previous": previous,
                    "retained_account": stage.saved.as_ref().filter(|s| s.removed).and_then(|s| s.account.as_ref()),
                    "source": stage.source, "warnings": stage.warnings, "approval": approval, "upgrade": upgrade,
                }));
            }
            if options.revision.as_ref() != Some(&candidate.revision)
                || options.approval.as_ref() != Some(&approval)
                || (options.purge && !upgrade.as_ref().is_some_and(|u| u.cache))
                || (options.discard && !upgrade.as_ref().is_some_and(|u| u.queue))
            {
                return Err(Error::ApprovalRequired);
            }
        }
        self.activate(
            stage,
            candidate,
            contract,
            upgrade,
            request.unwrap_or_default(),
        )
        .await
    }

    async fn activate(
        &self,
        stage: Stage<'_>,
        candidate: Candidate,
        contract: Contract,
        upgrade: Option<Upgrade>,
        options: Options,
    ) -> Result<Value> {
        let Stage {
            saved,
            config: expected,
            approved_source,
            ..
        } = stage;
        let name = candidate.manifest.name.clone();
        let name = name.as_str();
        let module = wasm::Plugin::validated(candidate.bytes.clone()).await?;
        let _admin = self.administer(name).await;
        if fingerprint(&saved)? != fingerprint(self.saved_installation(name)?)? {
            return Err(Error::Superseded("installation changed during staging"));
        }
        let mut installation = match saved {
            Some(saved) => saved,
            None => Installation {
                id: random_id()?,
                digest: String::new(),
                enabled: true,
                account: None,
                link: None,
                login_revision: String::new(),
                private_login: false,
                removed: false,
                distribution: State::default(),
            },
        };
        let mut batch = self
            .db
            .batch()
            .durability(Some(fjall::PersistMode::SyncAll));
        if let Some(upgrade) = upgrade {
            if upgrade.login {
                installation.detach();
                installation.account = None;
                installation.login_revision = random_id()?;
            }
            if upgrade.cache {
                installation.distribution.cache_suffix = format!("/{}", random_id()?);
                if options.purge {
                    self.cache
                        .purge(&mut batch, &format!("{}/", installation.id))?;
                }
            }
            if upgrade.queue {
                installation.distribution.queue_suffix = format!("/{}", random_id()?);
                if options.discard {
                    if fingerprint(&upgrade.actions)?
                        != fingerprint(self.queue_status(name)?.items)?
                    {
                        return Err(Error::Superseded("queue changed during staging"));
                    }
                    self.discard_actions(name, &mut batch)?;
                }
            }
        }
        installation.check_link(&candidate.manifest)?;
        let previous = if installation.removed || installation.digest.is_empty() {
            batch.remove(&self.artifacts, previous_key(name));
            None
        } else if stage.action == "rollback" && self.get(name).is_err() {
            // The previous artifact was verified during staging. Never save a corrupt active slot.
            batch.remove(&self.artifacts, previous_key(name));
            None
        } else if installation.digest == candidate.revision {
            installation.distribution.previous.take()
        } else {
            let old = self
                .artifacts
                .get(name)?
                .ok_or(Error::InvalidArtifact("missing installed module"))?;
            if wasm::digest(&old) != installation.digest {
                return Err(Error::InvalidArtifact("installed artifact digest mismatch"));
            }
            batch.insert(&self.artifacts, previous_key(name), old);
            Some(installation.digest)
        };
        installation.distribution = State {
            generation: random_id()?,
            approved_source,
            previous,
            contract: Some(contract),
            ..installation.distribution
        };
        installation.digest = candidate.revision;
        installation.removed = false;
        batch.insert(&self.records, name, serde_json::to_vec(&installation)?);
        batch.insert(&self.artifacts, name, candidate.bytes);
        let source = Arc::new(Source::new(installation, candidate.manifest, module));
        let staged = self.configure(source.clone())?;
        let config = self.config.read().unwrap();
        if expected != staged.config
            || config
                .plugins
                .as_ref()
                .and_then(|p| p.get(name))
                .cloned()
                .unwrap_or_default()
                != staged.config
        {
            return Err(Error::Superseded("plugin configuration changed"));
        }
        let mut current = self.current.write().unwrap();
        batch.commit()?;
        current.insert(name.to_owned(), source);
        self.wake.notify_one();
        Ok(json!({"name": name}))
    }

    pub(super) async fn distribution(
        &self,
        action: &str,
        name: &str,
        options: Value,
    ) -> Result<Value> {
        let options: Options = serde_json::from_value(options).map_err(Error::InvalidOptions)?;
        self.stage(action, name, Some(options)).await
    }

    async fn stage(&self, action: &str, name: &str, request: Option<Options>) -> Result<Value> {
        let config = self.overrides(name);
        let saved = self.saved_installation(name)?;
        let mut warnings = Vec::new();
        let (bytes, pin, source, approved_source) = match action {
            "update" => {
                let origin = config.source.as_ref().ok_or_else(|| {
                    Error::InvalidConfiguration(format!(
                        "configure plugins.{name}.source before updating"
                    ))
                })?;
                let source = origin.label()?;
                let identity = origin.identity()?;
                if request.is_none() {
                    if !origin.automatic {
                        return Err(Error::ApprovalRequired);
                    }
                    if let Some(old) = &saved
                        && old.distribution.approved_source.as_ref() != Some(&identity)
                    {
                        return Err(Error::ApprovalRequired);
                    }
                }
                if origin.unpinned() {
                    warnings.push("Unpinned plugin source. Content may change.");
                }
                (
                    origin.read().await?,
                    origin.sha256.clone(),
                    source,
                    Some(identity),
                )
            }
            "rollback" if request.is_some() => {
                let digest = saved
                    .as_ref()
                    .filter(|s| !s.removed)
                    .and_then(|s| s.distribution.previous.clone())
                    .ok_or(Error::InvalidArtifact("no previous plugin artifact"))?;
                let bytes = self
                    .artifacts
                    .get(previous_key(name))?
                    .ok_or(Error::InvalidArtifact("missing rollback artifact"))?
                    .to_vec();
                warnings.push("Automatic updates will pause until an explicit update.");
                (bytes, Some(digest), "previous installation".into(), None)
            }
            _ => {
                return Err(Error::InvalidArguments(
                    "unknown distribution action".into(),
                ));
            }
        };
        let unchanged = saved
            .as_ref()
            .filter(|s| request.is_none() && !s.removed)
            .map(|s| s.digest.clone());
        let namespace = name.to_owned();
        let Some(candidate) = tokio::task::spawn_blocking(move || {
            Candidate::validate(bytes, &namespace, pin.as_deref(), unchanged.as_deref())
        })
        .await
        .map_err(wasm::Error::Join)??
        else {
            return Ok(json!({"name": name}));
        };

        let stage = Stage {
            action,
            saved,
            config,
            source,
            approved_source,
            warnings,
        };
        self.review(stage, candidate, request).await
    }

    pub(super) fn start_distribution(self: &Arc<Self>) {
        let registry = Arc::downgrade(self);
        tokio::spawn(async move {
            while let Some(r) = registry.upgrade() {
                let sources: Vec<_> = r
                    .config
                    .read()
                    .unwrap()
                    .plugins
                    .iter()
                    .flatten()
                    .filter_map(|(name, overrides)| Some((name.clone(), overrides.source.clone()?)))
                    .collect();
                for (name, origin) in sources {
                    if origin.unpinned() {
                        tracing::warn!(plugin = name, "unpinned plugin source");
                    }
                    if origin.automatic
                        && let Err(error) = r.stage("update", &name, None).await
                    {
                        tracing::warn!(plugin = name, %error, "automatic plugin update paused or failed");
                    }
                }
                drop(r);
                tokio::time::sleep(Duration::from_secs(3600)).await;
            }
        });
    }
}
