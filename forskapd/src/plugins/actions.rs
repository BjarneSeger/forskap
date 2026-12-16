//! Prepare once, then replay only the logical payload with the current login.
mod queue;
#[cfg(test)]
mod tests;

use std::collections::HashSet;

use forskap_api::plugin::{Action, ActionState, Command, Credential};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::{
    Outcome, Registry, cache,
    error::{Error, Result},
    worker::Session,
};
use crate::config::{QueueConfig, next_backoff};

#[derive(Serialize, Deserialize)]
struct Submission {
    id: String,
    account: String,
    submitted_at: String,
    timezone: String,
}

#[derive(Serialize, Deserialize)]
struct Prepared {
    payload: Map<String, Value>,
    target: String,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    plugin: String,
    scope: String,
    command: Vec<String>,
    schema_version: u32,
    version: u32,
    idempotent: bool,
    submission: Submission,
    prepared: Prepared,
    attempts: u32,
    window_start: i64,
    retry_at: i64,
    delay: u64,
    problem: Option<Problem>,
}

// Only host-defined diagnostics may reach the queue. Guest errors can contain secrets.
#[derive(Clone, Copy, Serialize, Deserialize, Debug, thiserror::Error)]
#[serde(rename_all = "snake_case")]
enum Problem {
    #[error("action was not committed")]
    Retry,
    #[error("action rejected")]
    Rejected,
    #[error("action may have been committed")]
    Ambiguous,
    #[error("action retry window expired")]
    Expired,
    #[error("plugin credentials or permissions unavailable")]
    Unavailable,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Failure {
    Retry,
    Rejected,
    Ambiguous,
}

#[derive(Deserialize)]
struct Success {
    result: Value,
    #[serde(default)]
    resources: Value,
    credentials: Option<Value>,
}

enum Attempt {
    Applied(Value, Vec<String>),
    Deferred,
    Stopped(Error),
}

impl Entry {
    fn state(&self) -> ActionState {
        match self.problem {
            Some(Problem::Rejected | Problem::Expired) => ActionState::Failed,
            Some(Problem::Ambiguous) if !self.idempotent => ActionState::Uncertain,
            Some(Problem::Unavailable) => ActionState::Suspended,
            _ => ActionState::Pending,
        }
    }

    fn compatible<'a>(&self, s: &'a Session) -> Result<(&'a Command, &'a Action)> {
        if self.scope != s.queue_scope
            || self.submission.account
                != s.source.installation.account.as_deref().unwrap_or_default()
        {
            return Err(Error::Superseded(
                "installation, account or settings changed",
            ));
        }
        let cmd = s
            .manifest
            .commands
            .iter()
            .find(|c| c.path == self.command)
            .ok_or(Error::UnknownCommand)?;
        let action = cmd
            .action
            .as_ref()
            .filter(|a| {
                a.queue
                    && a.version == self.version
                    && cmd.schema_version == self.schema_version
                    && (!self.idempotent || a.idempotent)
            })
            .ok_or(Error::Superseded("incompatible plugin action"))?;
        Ok((cmd, action))
    }

    fn expired(&self, now: i64, config: QueueConfig) -> bool {
        now >= self.window_start && now.abs_diff(self.window_start) >= config.max_lifetime_secs
    }

    fn begin(&mut self, now: i64, config: QueueConfig) {
        self.attempts = self.attempts.saturating_add(1);
        self.delay = if self.delay == 0 {
            config.base_delay_secs
        } else {
            next_backoff(
                std::time::Duration::from_secs(self.delay),
                config.max_delay(),
            )
            .as_secs()
        };
        self.retry_at = now.saturating_add_unsigned(self.delay);
        // This is also the recovery state if the daemon stops during execution.
        self.problem = Some(Problem::Ambiguous);
    }
}

fn private_fields(fields: &Map<String, Value>, credentials: &[Credential]) -> bool {
    fn nested(value: &Value, credentials: &[Credential]) -> bool {
        match value {
            Value::Object(fields) => private_fields(fields, credentials),
            Value::Array(values) => values.iter().any(|v| nested(v, credentials)),
            _ => false,
        }
    }

    fields.contains_key("credentials")
        || credentials
            .iter()
            .any(|c| (c.secret || c.stored) && fields.contains_key(&c.name))
        || fields.values().any(|v| nested(v, credentials))
}

fn classify(
    output: Value,
    cmd: &Command,
    credentials: &[Credential],
) -> std::result::Result<Success, Problem> {
    if !output.is_object() {
        return Err(Problem::Ambiguous);
    }
    if let Some(failure) = output.get("failure") {
        return Err(match Failure::deserialize(failure) {
            Ok(Failure::Retry) => Problem::Retry,
            Ok(Failure::Rejected) => Problem::Rejected,
            Ok(Failure::Ambiguous) | Err(_) => Problem::Ambiguous,
        });
    }
    let success: Success = serde_json::from_value(output).map_err(|_| Problem::Ambiguous)?;
    if success
        .result
        .as_object()
        .is_none_or(|o| private_fields(o, credentials))
        || cmd
            .result
            .iter()
            .any(|(field, ty)| !cache::valid(&success.result[field], ty))
    {
        return Err(Problem::Ambiguous);
    }
    Ok(success)
}

impl Registry {
    pub(super) async fn submit(
        &self,
        s: &Session,
        cmd: &Command,
        args: &Value,
        data: Value,
        offline: bool,
        mut warnings: Vec<String>,
    ) -> Result<(Outcome, Vec<String>)> {
        let action = cmd.action.as_ref().ok_or(Error::UnknownCommand)?;
        if offline && !action.queue {
            return Err(Error::InvalidArguments("action cannot be queued".into()));
        }
        self.action_grants(s)?;
        let now = self.now();
        let submission = Submission {
            id: self.action_id()?,
            account: s.source.installation.account.clone().unwrap_or_default(),
            submitted_at: now.to_rfc3339(),
            timezone: s.cache.timezone.name().into(),
        };
        let prepared = if action.prepare.is_empty() {
            Prepared {
                payload: args
                    .as_object()
                    .ok_or_else(|| Error::InvalidArguments("expected arguments object".into()))?
                    .clone(),
                target: String::new(),
            }
        } else {
            let input =
                json!({"args":args,"data":data,"settings":s.settings,"submission":submission});
            let output = s
                .source
                .module
                .call("prepare", &action.prepare, input, None)
                .await?;
            serde_json::from_value::<Prepared>(output)
                .ok()
                .filter(|p| !p.target.trim().is_empty())
                .ok_or_else(|| {
                    Error::InvalidOutput("expected action payload object and target".into())
                })?
        };
        if private_fields(&prepared.payload, &s.manifest.credentials) {
            return Err(Error::InvalidOutput(
                "credentials are private to execution".into(),
            ));
        }
        self.check(s)?;
        let mut entry = Entry {
            plugin: s.manifest.name.clone(),
            scope: s.queue_scope.clone(),
            command: cmd.path.clone(),
            schema_version: cmd.schema_version,
            version: action.version,
            idempotent: action.idempotent,
            submission,
            prepared,
            attempts: 0,
            window_start: now.timestamp(),
            retry_at: now.timestamp(),
            delay: 0,
            problem: None,
        };
        if offline || self.blocked(&entry)? {
            if !action.queue {
                return Err(Error::Action(
                    "an earlier action on this target is outstanding".into(),
                ));
            }
            self.save_action(&entry)?;
        } else {
            match self.attempt(s, cmd, action, &mut entry, false).await? {
                Attempt::Applied(result, effects) => {
                    warnings.extend(effects);
                    return Ok((Outcome::Result(result), warnings));
                }
                Attempt::Stopped(error) => return Err(error),
                Attempt::Deferred => {}
            }
        }
        Ok((
            Outcome::Queued {
                id: entry.submission.id,
            },
            warnings,
        ))
    }

    async fn attempt(
        &self,
        s: &Session,
        cmd: &Command,
        action: &Action,
        entry: &mut Entry,
        replay: bool,
    ) -> Result<Attempt> {
        let input = json!({"payload":entry.prepared.payload,"settings":s.settings,"submission":entry.submission});
        let config = self.config.read().unwrap().queue;
        let (attempts, delay) = (entry.attempts, entry.delay);
        entry.begin(self.now().timestamp(), config);
        if action.queue {
            self.save_action(entry)?;
        }
        let id = &entry.submission.id;
        let outcome = match self.run_action(s, action, input).await {
            Ok((output, generation)) => {
                classify(output, cmd, &s.manifest.credentials).map(|success| (success, generation))
            }
            // These host checks happen before the execution handler starts.
            Err(
                error @ (Error::Keychain(_)
                | Error::InvalidKeyringEntry
                | Error::LoginRequired
                | Error::IdentityChanged
                | Error::CredentialDenied
                | Error::NetworkDenied
                | Error::Superseded(_)
                | Error::InvalidOutput(_)
                | Error::InvalidArguments(_)),
            ) => {
                if replay {
                    entry.problem = Some(Problem::Unavailable);
                    entry.attempts = attempts;
                    entry.delay = delay;
                    entry.retry_at = self.now().timestamp();
                    self.save_action(entry)?;
                } else if action.queue {
                    self.delete_action(id)?;
                }
                return Ok(Attempt::Stopped(error));
            }
            Err(_) => Err(Problem::Ambiguous),
        };
        match outcome {
            Ok((success, generation)) => {
                // Commit success before any fallible or cancellable follow-up work.
                if action.queue {
                    self.delete_action(id)?;
                }
                let warnings = self
                    .apply_effects(
                        s,
                        action,
                        success.resources,
                        success.credentials,
                        generation.as_deref(),
                    )
                    .await;
                Ok(Attempt::Applied(success.result, warnings))
            }
            Err(mut problem) => {
                if !action.queue {
                    return Ok(Attempt::Stopped(Error::Action(problem.to_string())));
                }
                entry.problem = Some(problem);
                if entry.state() == ActionState::Pending {
                    let now = self.now().timestamp();
                    if entry.expired(now, config) {
                        problem = Problem::Expired;
                        entry.problem = Some(problem);
                    } else {
                        entry.retry_at = now.saturating_add_unsigned(entry.delay);
                    }
                }
                self.save_action(entry)?;
                if entry.state() == ActionState::Pending {
                    Ok(Attempt::Deferred)
                } else {
                    Ok(Attempt::Stopped(Error::Action(format!(
                        "{problem} (queue ID {id})"
                    ))))
                }
            }
        }
    }

    pub(super) async fn replay_actions(&self) -> Result<()> {
        let mut blocked = HashSet::new();
        for row in self.entries() {
            let snapshot = row?;
            let target = (snapshot.scope, snapshot.prepared.target);
            if !blocked.insert(target.clone()) {
                continue;
            }
            let Ok(source) = self.get(&snapshot.plugin) else {
                continue;
            };
            let Ok(_writer) = source.writer.try_lock() else {
                continue;
            };
            let _admin = self.administer(&snapshot.plugin).await;
            // A retry, dismissal or replacement may have won while acquiring the locks.
            let Some(mut entry) = self.load_action(&snapshot.submission.id)? else {
                blocked.remove(&target);
                continue;
            };
            if matches!(entry.state(), ActionState::Uncertain | ActionState::Failed) {
                continue;
            }
            let Ok(s) = self.session(source.clone()) else {
                continue;
            };
            let Ok((cmd, action)) = entry.compatible(&s) else {
                continue;
            };
            if self.check(&s).is_err() || self.action_grants(&s).is_err() {
                continue;
            }
            let now = self.now().timestamp();
            if entry.expired(now, self.config.read().unwrap().queue) {
                entry.problem = Some(Problem::Expired);
                self.save_action(&entry)?;
                continue;
            }
            if now < entry.retry_at {
                continue;
            }
            if let Attempt::Applied(_, warnings) =
                self.attempt(&s, cmd, action, &mut entry, true).await?
            {
                blocked.remove(&target);
                for warning in warnings {
                    tracing::warn!(plugin=entry.plugin, %warning, "plugin action succeeded with warning");
                }
            }
        }
        Ok(())
    }
}
