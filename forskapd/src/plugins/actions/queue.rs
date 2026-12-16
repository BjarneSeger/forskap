use fjall::{OwnedWriteBatch, PersistMode};
use forskap_api::plugin::{ActionState, QueueStatus, QueuedAction};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Entry, Error, Registry, Result};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    id: String,
    #[serde(default)]
    confirm: bool,
}

impl Registry {
    // The administration lock serializes allocation and insertion. The random
    // suffix keeps IDs unique even after the queue empties or the clock moves.
    pub(super) fn action_id(&self) -> Result<String> {
        let sequence = match self.actions.last_key_value() {
            None => 0,
            Some(row) => {
                let key = row.key()?;
                std::str::from_utf8(&key)?
                    .get(..16)
                    .and_then(|prefix| u64::from_str_radix(prefix, 16).ok())
                    .and_then(|n| n.checked_add(1))
                    .ok_or_else(|| Error::Action("invalid action sequence".into()))?
            }
        };
        let mut random = [0; 16];
        getrandom::fill(&mut random)?;
        Ok(format!("{sequence:016x}{}", hex::encode(random)))
    }

    pub(super) fn entries(&self) -> impl Iterator<Item = Result<Entry>> {
        self.actions.iter().map(|row| {
            let (key, bytes) = row.into_inner()?;
            let entry: Entry = serde_json::from_slice(&bytes)?;
            if entry.submission.id.as_bytes() != &key[..] {
                return Err(Error::Action("mismatched action ID".into()));
            }
            Ok(entry)
        })
    }

    pub(super) fn blocked(&self, new: &Entry) -> Result<bool> {
        for row in self.entries() {
            let entry = row?;
            if entry.scope == new.scope && entry.prepared.target == new.prepared.target {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(super) fn load_action(&self, id: &str) -> Result<Option<Entry>> {
        let Some(bytes) = self.actions.get(id)? else {
            return Ok(None);
        };
        Ok(Some(serde_json::from_slice(&bytes)?))
    }

    pub(super) fn save_action(&self, entry: &Entry) -> Result<()> {
        let mut batch = self.db.batch().durability(Some(PersistMode::SyncAll));
        batch.insert(
            &self.actions,
            entry.submission.id.as_str(),
            serde_json::to_vec(entry)?,
        );
        Ok(batch.commit()?)
    }

    pub(super) fn delete_action(&self, id: &str) -> Result<()> {
        let mut batch = self.db.batch().durability(Some(PersistMode::SyncAll));
        batch.remove(&self.actions, id);
        Ok(batch.commit()?)
    }

    pub(in crate::plugins) fn discard_actions(
        &self,
        name: &str,
        batch: &mut OwnedWriteBatch,
    ) -> Result<()> {
        for row in self.entries() {
            let entry = row?;
            if entry.plugin == name {
                batch.remove(&self.actions, entry.submission.id);
            }
        }
        Ok(())
    }

    fn available(&self, entry: &Entry) -> Result<()> {
        let s = self.session(self.get(&entry.plugin)?)?;
        entry.compatible(&s)?;
        self.action_grants(&s)
    }

    fn describe_action(&self, entry: Entry) -> QueuedAction {
        let mut state = entry.state();
        let mut error = entry.problem.map(|e| e.to_string());
        // Derive suspension even before the next worker tick. Preserve terminal
        // states so a logout cannot bypass confirmation for an uncertain write.
        if state == ActionState::Pending
            && let Err(reason) = self.available(&entry)
        {
            state = ActionState::Suspended;
            error = Some(reason.to_string());
        }
        QueuedAction {
            id: entry.submission.id,
            plugin: entry.plugin,
            command: entry.command,
            submitted_at: entry.submission.submitted_at,
            state,
            attempts: entry.attempts,
            error,
        }
    }

    pub(in crate::plugins) fn queue_status(&self, name: &str) -> Result<QueueStatus> {
        let mut status = QueueStatus::default();
        for row in self.entries() {
            let entry = row?;
            if name.is_empty() || name == entry.plugin {
                status.items.push(self.describe_action(entry));
            }
        }
        Ok(status)
    }

    pub(in crate::plugins) fn manage_queue(
        &self,
        action: &str,
        name: &str,
        options: &Value,
    ) -> Result<Value> {
        match action {
            "queue" => Ok(serde_json::to_value(self.queue_status(name)?)?),
            "remove" => {
                if let Some(policy) = options.get("queue") {
                    if policy != "keep" && policy != "discard" {
                        return Err(Error::InvalidArguments(
                            "expected queue keep or discard".into(),
                        ));
                    }
                } else {
                    for row in self.entries() {
                        if row?.plugin == name {
                            return Err(Error::InvalidArguments(
                                "outstanding actions require queue keep or discard".into(),
                            ));
                        }
                    }
                }
                Ok(json!({}))
            }
            "retry" | "dismiss" => {
                let Selection { id, confirm } =
                    Selection::deserialize(options).map_err(Error::InvalidOptions)?;
                if id.len() != 48 || !id.bytes().all(|c| c.is_ascii_hexdigit()) {
                    return Err(Error::InvalidArguments("invalid action ID".into()));
                }
                let mut entry = self
                    .load_action(&id)?
                    .filter(|e| e.submission.id == id && (name.is_empty() || name == e.plugin))
                    .ok_or_else(|| Error::InvalidArguments("unknown queued action".into()))?;
                if action == "dismiss" {
                    self.delete_action(&id)?;
                } else {
                    if entry.state() == ActionState::Uncertain && !confirm {
                        return Err(Error::InvalidArguments(
                            "action may have committed; confirm retry".into(),
                        ));
                    }
                    self.available(&entry)?;
                    entry.window_start = self.now().timestamp();
                    entry.retry_at = entry.window_start;
                    entry.delay = 0;
                    entry.problem = None;
                    self.save_action(&entry)?;
                }
                Ok(json!({"id":id}))
            }
            _ => Err(Error::InvalidArguments("unknown queue operation".into())),
        }
    }
}
