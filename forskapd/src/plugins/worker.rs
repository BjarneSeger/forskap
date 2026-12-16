//! Plan pulls against an immutable installation snapshot, then recheck it at commit.
use std::sync::Arc;
use std::time::Duration;

use super::error::{Error, Result};
use chrono::Local;
use forskap_api::plugin::{Action, InvokeOptions, Manifest, PluginStatus, Status};
use serde_json::{Value, json};

use super::{Overrides, Registry, Source, cache, validate};
use crate::wasm::Http;

pub(super) struct Session {
    pub(super) source: Arc<Source>,
    pub(super) manifest: Manifest,
    pub(super) settings: Value,
    pub(super) config: Overrides,
    pub(super) cache: cache::Cache,
    pub(super) scope: String,
    pub(super) queue_scope: String,
}

impl Registry {
    pub(super) fn now(&self) -> chrono::DateTime<Local> {
        Local::now()
    }

    pub(super) fn session(&self, source: Arc<Source>) -> Result<Session> {
        if !source.installation.enabled {
            return Err(Error::Disabled);
        }
        if !source.manifest.credentials.is_empty() && source.installation.account.is_none() {
            return Err(Error::LoginRequired);
        }
        self.configure(source)
    }

    pub(super) fn configure(&self, source: Arc<Source>) -> Result<Session> {
        source.installation.check_link(&source.manifest)?;
        let mut manifest = source.manifest.clone();
        let config = self.overrides(&manifest.name);
        let mut settings = json!({});
        for (name, setting) in &manifest.settings {
            settings[name] = setting.default.clone();
        }
        for (name, value) in &config.settings {
            let setting = manifest.settings.get(name).ok_or_else(|| {
                Error::InvalidConfiguration(format!("unknown plugin setting {name}"))
            })?;
            if std::mem::discriminant(&setting.default) != std::mem::discriminant(value) {
                return Err(Error::InvalidConfiguration(format!(
                    "wrong type for {name}"
                )));
            }
            settings[name] = value.clone();
        }
        for (name, schedule) in &config.sync {
            let job = manifest
                .jobs
                .iter_mut()
                .find(|j| j.name == *name)
                .ok_or_else(|| Error::InvalidConfiguration(format!("unknown job {name}")))?;
            if let Some(interval) = schedule.interval_secs {
                if interval == 0 {
                    return Err(Error::InvalidConfiguration(format!(
                        "zero interval for {name}"
                    )));
                }
                job.interval_secs = interval;
            }
            if let Some(age) = schedule.stale_after_secs {
                job.stale_after_secs = age;
            }
            if let Some(retention) = schedule.retention_secs {
                job.retention_secs = retention;
            }
            if let Some(days) = schedule.window_days {
                if job.window_days == 0 || days == 0 || days > job.max_days.max(job.window_days) {
                    return Err(Error::InvalidConfiguration("invalid sync window".into()));
                }
                job.window_days = days;
            }
        }
        forskap_plugin::validate_manifest(&manifest)?;
        let mut cache = self.cache.clone();
        if let Some(zone) = &config.timezone {
            cache.timezone = zone
                .parse()
                .map_err(|_| Error::InvalidConfiguration("invalid plugin timezone".into()))?;
        }
        let scope = format!(
            "{}/{}",
            source.scope(),
            crate::wasm::digest(&serde_json::to_vec(&(&settings, cache.timezone.name()))?)
        );
        let distribution = &source.installation.distribution;
        let queue_scope = distribution.queue_scope(&scope);
        let scope = distribution.cache_scope(&scope);
        Ok(Session {
            cache,
            source,
            config,
            settings,
            manifest,
            scope,
            queue_scope,
        })
    }

    pub fn start(self: &Arc<Self>) {
        self.start_distribution();
        let queue = Arc::downgrade(self);
        tokio::spawn(async move {
            while let Some(registry) = queue.upgrade() {
                if let Err(error) = registry.replay_actions().await {
                    tracing::warn!(%error, "plugin queue replay failed");
                }
                drop(registry);
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        });
        let weak = Arc::downgrade(self);
        let wake = self.wake.clone();
        tokio::spawn(async move {
            loop {
                let Some(registry) = weak.upgrade() else {
                    break;
                };
                registry.tick();
                drop(registry);
                tokio::select! {
                    _=tokio::time::sleep(Duration::from_secs(2))=>{},
                    _=wake.notified()=>{},
                }
            }
        });
    }

    fn tick(self: &Arc<Self>) {
        let sources: Vec<_> = self.current.read().unwrap().values().cloned().collect();
        for source in sources {
            if source.manifest.jobs.is_empty()
                || !source.installation.enabled
                || (!source.manifest.credentials.is_empty()
                    && source.installation.account.is_none())
            {
                continue;
            }
            let registry = self.clone();
            tokio::spawn(async move {
                let Ok(_writer) = source.writer.try_lock() else {
                    return;
                };
                if let Err(error) = registry.scheduled(source.clone()).await {
                    tracing::warn!(plugin=source.manifest.name,%error,"plugin scheduling failed");
                }
            });
        }
    }

    async fn scheduled(&self, source: Arc<Source>) -> Result<()> {
        let session = self.session(source)?;
        let plans = session
            .cache
            .due(&session.scope, &session.manifest, self.now().timestamp())?;
        for plan in plans {
            if let Err(error) = self.fetch(&session, &plan).await {
                tracing::warn!(plugin=session.manifest.name,job=plan.job,%error,"plugin fetch failed");
            }
        }
        Ok(())
    }

    pub(super) fn check(&self, s: &Session) -> Result<()> {
        if !Arc::ptr_eq(&self.get(&s.manifest.name)?, &s.source)
            || self.overrides(&s.manifest.name) != s.config
        {
            return Err(Error::Superseded("plugin or account changed"));
        }
        Ok(())
    }

    async fn execute_fetch(
        &self,
        s: &Session,
        plan: &cache::Plan,
        now: chrono::DateTime<Local>,
    ) -> Result<Value> {
        let job = s
            .manifest
            .jobs
            .iter()
            .find(|j| j.name == plan.job)
            .ok_or(Error::Superseded("unknown job"))?;
        let info = &s.source.installation;
        let (credentials, generation) = self.session_credentials(s).await?;
        let mut input = plan.input();
        input["account"] = json!(info.account.as_deref().unwrap_or_default());
        input["credentials"] = credentials;
        input["settings"] = s.settings.clone();
        input["now"] = json!(now.to_rfc3339());
        input["timezone"] = json!(s.cache.timezone.name());
        self.call_network(s, "fetch", &job.handler, input, generation.as_deref())
            .await
    }

    pub(super) async fn call_network(
        &self,
        s: &Session,
        operation: &str,
        handler: &str,
        input: Value,
        generation: Option<&str>,
    ) -> Result<Value> {
        self.check(s)?;
        let origins = &s.manifest.origins;
        let http = if origins.is_empty() {
            None
        } else {
            self.keychain.require()?;
            let jar = if operation == "authenticate" {
                Arc::default()
            } else {
                s.source.cookies(generation)
            };
            Some(Http::scoped(origins, jar)?)
        };
        Ok(s.source
            .module
            .call(operation, handler, input, http)
            .await?)
    }

    pub(super) async fn run_action(
        &self,
        s: &Session,
        action: &Action,
        mut input: Value,
    ) -> Result<(Value, Option<String>)> {
        let (credentials, generation) = self.session_credentials(s).await?;
        input["credentials"] = credentials;
        let output = self
            .call_network(s, "execute", &action.execute, input, generation.as_deref())
            .await?;
        Ok((output, generation))
    }

    pub(super) async fn apply_effects(
        &self,
        s: &Session,
        action: &Action,
        resources: Value,
        credentials: Option<Value>,
        generation: Option<&str>,
    ) -> Vec<String> {
        let mut warnings = Vec::new();
        if self.check(s).is_err() {
            warnings.push("Plugin configuration changed after submission. Skipped credential and cache updates.".into());
            return warnings;
        }
        if let Some(credentials) = credentials
            && self.renew(s, credentials, generation).await.is_err()
        {
            warnings.push(
                "Write succeeded but saving renewed credentials failed. Log in again.".into(),
            );
        }
        if let Err(error) = s.cache.apply_action(
            &s.scope,
            &s.manifest,
            action,
            resources,
            self.now().timestamp(),
        ) {
            warnings.push(format!("Write succeeded but cache update failed: {error}"));
        }
        self.wake.notify_one();
        warnings
    }

    async fn fetch(&self, s: &Session, plan: &cache::Plan) -> Result<()> {
        self.check(s)?;
        let now = self.now();
        let result = self.execute_fetch(s, plan, now).await;
        // An upgrade, logout or revocation while HTTP was in flight wins.
        let _admin = self.administer(&s.manifest.name).await;
        self.check(s)?;
        let result = result.and_then(|out| {
            s.cache
                .commit(&s.scope, &s.manifest, plan, &out, now.timestamp())
        });
        if let Err(e) = &result {
            s.cache.failed(&s.scope, plan, e, now.timestamp())?;
        }
        result
    }

    pub(crate) async fn invoke(
        &self,
        name: &str,
        path: &[String],
        mut args: Value,
        options: Value,
    ) -> Result<(super::Outcome, Vec<String>)> {
        let s = self.session(self.get(name)?)?;
        let options: InvokeOptions =
            serde_json::from_value(options).map_err(Error::InvalidOptions)?;
        if let Some(revision) = &options.revision
            && revision != &s.source.installation.digest
            && revision != &s.source.installation.guard(&s.config.permissions)?
        {
            return Err(Error::StaleDescriptor);
        }
        let cmd = s
            .manifest
            .commands
            .iter()
            .find(|c| c.path == path)
            .ok_or(Error::UnknownCommand)?;
        validate::arguments(cmd, &mut args, &options)?;
        let fields = forskap_plugin::identity_fields(&s.manifest)?;
        let identity = cmd.account_arg.as_deref().or(match fields.as_slice() {
            [name] => Some(*name),
            _ => None,
        });
        if let Some(identity) = identity
            && let Some(requested) = args.get(identity).and_then(Value::as_str)
            && Some(requested) != s.source.installation.account.as_deref()
        {
            return Err(Error::AccountMismatch);
        }
        if options.refresh {
            use cache::RefreshStage::{Children, Roots};
            let plan = |stage| {
                s.cache.refresh(
                    stage,
                    &s.scope,
                    &s.manifest,
                    cmd,
                    &args,
                    self.now().timestamp(),
                )
            };
            let (_writer, pending) = match s.source.writer.try_lock() {
                Ok(guard) => (guard, vec![]),
                Err(_) => {
                    let mut before = plan(Roots)?;
                    before.extend(plan(Children)?);
                    (s.source.writer.lock().await, before)
                }
            };
            // Committing parents can add, change or remove child partitions.
            for stage in [Roots, Children] {
                for current in plan(stage)? {
                    if !pending.iter().any(|old| old.superseded_by(&current)) {
                        self.fetch(&s, &current).await?;
                    }
                }
            }
        }
        if cmd.action.is_some() {
            let _writer = s.source.writer.lock().await;
            let _admin = self.administer(&s.manifest.name).await;
            self.check(&s)?;
            let (data, warnings) =
                s.cache
                    .read(&s.scope, &s.manifest, cmd, &args, self.now().timestamp())?;
            return self
                .submit(&s, cmd, &args, data, options.offline, warnings)
                .await;
        }
        let (data, warnings) =
            s.cache
                .read(&s.scope, &s.manifest, cmd, &args, self.now().timestamp())?;
        let result = if cmd.handler.is_empty() {
            data
        } else {
            let input = json!({"args":args,"data":data,"settings":s.settings});
            s.source
                .module
                .call("query", &cmd.handler, input, None)
                .await?
        };
        for (field, ty) in &cmd.result {
            if !cache::valid(&result[field], ty) {
                return Err(Error::InvalidOutput(format!(
                    "invalid query result field {field}"
                )));
            }
        }
        self.check(&s)?;
        Ok((super::Outcome::Result(result), warnings))
    }

    pub(super) fn status(&self, name: &str) -> Result<Status> {
        let sources = if name.is_empty() {
            self.current.read().unwrap().values().cloned().collect()
        } else {
            vec![self.get(name)?]
        };
        let mut plugins = Vec::new();
        for source in sources {
            let jobs = self.session(source.clone()).and_then(|s| {
                s.cache
                    .status(&s.scope, &s.manifest, self.now().timestamp())
            });
            let (jobs, error) = match jobs {
                Ok(j) => (j, None),
                Err(e) => (Vec::new(), Some(e)),
            };
            plugins.push(PluginStatus {
                name: source.manifest.name.clone(),
                enabled: source.installation.enabled,
                account: source.installation.account.clone(),
                jobs,
                error_code: error.as_ref().map(Error::code),
                error: error.map(|e| e.to_string()),
            });
        }
        Ok(Status { plugins })
    }

    pub(super) fn complete(&self, name: &str, options: &Value) -> Result<Value> {
        let s = self.session(self.get(name)?)?;
        let field = options["field"]
            .as_str()
            .ok_or_else(|| Error::InvalidArguments("missing completion field".into()))?;
        if !s
            .manifest
            .commands
            .iter()
            .flat_map(|c| &c.arguments)
            .any(|a| a.completion == field)
        {
            return Err(Error::InvalidArguments("undeclared completion".into()));
        }
        let (resource, field) = field
            .split_once('.')
            .ok_or_else(|| Error::InvalidArguments("invalid completion".into()))?;
        let values = s.cache.values(&s.scope, &s.manifest, resource, field)?;
        self.check(&s)?;
        Ok(json!({"values":values}))
    }

    pub(super) fn search(&self, options: &Value) -> Result<Value> {
        let query = options["query"]
            .as_str()
            .ok_or_else(|| Error::InvalidArguments("expected query".into()))?
            .to_lowercase();
        let limit = options["limit"].as_u64().unwrap_or(50).min(500) as usize;
        let mut results = Vec::new();
        let sources: Vec<_> = self.current.read().unwrap().values().cloned().collect();
        for source in sources {
            let Ok(s) = self.session(source) else {
                continue;
            };
            if s.config.search == Some(false) {
                continue;
            }
            for r in &s.manifest.resources {
                for field in &r.search {
                    for title in s.cache.values(&s.scope, &s.manifest, &r.name, field)? {
                        if results.len() >= limit {
                            break;
                        }
                        if title.to_lowercase().contains(&query) {
                            results.push(
                                json!({"plugin":s.manifest.name,"resource":r.name,"title":title}),
                            );
                        }
                    }
                }
            }
            self.check(&s)?;
        }
        Ok(json!({"results":results}))
    }
}
