//! Synchronous plugin cache. The caller serializes fetches and commits per scope.

use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
};

use chrono::{DateTime, Datelike, Days, Local, NaiveDate};
use fjall::{Database, Keyspace, OwnedWriteBatch, Readable, Snapshot};
use forskap_api::plugin::{
    Action, Command, Input, Job, JobPhase, JobStatus, Manifest, Output, Resource,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::error::{Error, Result};
use crate::sync::schedule::{self, Cadence, JobState};

const JITTER: f64 = 0.1;
const MAX_CHECKPOINT: usize = 64 * 1024;

#[derive(Clone)]
pub struct Cache {
    db: Database,
    store: Keyspace,
    pub(super) timezone: chrono_tz::Tz,
}

#[derive(Default, Deserialize, Serialize)]
struct State {
    schedule: JobState,
    checkpoint: Value,
    error: Option<String>,
    error_code: Option<forskap_api::admin::PluginErrorCode>,
    revision: u64,
    observed: u64,
    #[serde(default)]
    refresh: Option<Refresh>,
    #[serde(default)]
    invalidated: bool,
    // All dated outputs cover the same requested days, even when empty.
    days: BTreeMap<i32, u64>,
}

// Coverage of the last successful full fetch, separate from accumulated coverage.
#[derive(Deserialize, Serialize)]
enum Refresh {
    All,
    Dates(i32, i32),
}

#[derive(Serialize, Deserialize)]
struct Row<T = Value> {
    observed: u64,
    value: T,
}

#[derive(Clone, Copy, PartialEq)]
pub enum RefreshStage {
    Roots,
    Children,
}

pub struct Plan {
    pub job: String,
    key: String,
    fingerprint: u64,
    parent: Option<(String, Value)>,
    state: State,
    due_at: u64,
    window: Option<Window>,
    full: bool,
    temporary: bool,
}

impl Plan {
    /// Compare a request before taking the writer lock with its replan under the lock.
    pub fn superseded_by(&self, newer: &Plan) -> bool {
        if self.key != newer.key
            || self.parent != newer.parent
            || self.fingerprint != newer.fingerprint
            || self.state.revision >= newer.state.revision
        {
            return false;
        }
        match (&newer.state.refresh, self.window) {
            (Some(Refresh::All), None) => true,
            (Some(Refresh::Dates(first, last)), Some(w)) => {
                *first <= w.first.num_days_from_ce()
                    && *last >= w.last.num_days_from_ce()
                    && newer.window.is_some_and(|next| next.last == w.last)
            }
            _ => false,
        }
    }

    pub fn input(&self) -> Value {
        json!({
            "first": self.window.map(|w| w.first.to_string()).unwrap_or_default(),
            "last": self.window.map(|w| w.last.to_string()).unwrap_or_default(),
            "full": self.full,
            "last_success": if self.temporary { 0 } else { self.state.schedule.last_ok },
            "checkpoint": if self.full { &Value::Null } else { &self.state.checkpoint },
            "parent": self.parent.as_ref().map(|(_, row)| row),
        })
    }

    fn incomplete(&self, resource: &str) -> Error {
        match &self.state.error {
            Some(detail) => Error::SyncFailed {
                resource: resource.into(),
                detail: detail.clone(),
                retry_at: self.state.schedule.retry_at,
            },
            None => Error::MissingCoverage(resource.into()),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Window {
    first: NaiveDate,
    last: NaiveDate,
}

impl Window {
    fn ending(last: NaiveDate, count: u32) -> Result<Self> {
        let days = count
            .checked_sub(1)
            .ok_or_else(|| Error::InvalidManifest("empty date window".into()))?;
        let first = last
            .checked_sub_days(Days::new(days.into()))
            .ok_or_else(|| Error::InvalidManifest("date window too large".into()))?;
        Ok(Self { first, last })
    }

    fn requested(job: &Job, cmd: &Command, args: &Value, today: NaiveDate) -> Result<Self> {
        let max = job.max_days.max(job.window_days);
        let name = &cmd.range_arg;
        if name.is_empty() {
            return Self::ending(today, job.window_days);
        }
        let invalid_range = || {
            Error::InvalidArguments(format!(
                "use a day count, Nd, Nw or YYYY-MM-DD (up to {max} days)"
            ))
        };
        let arg = match args.get(name) {
            Some(Value::String(s)) => Some(s.as_str()),
            Some(_) => return Err(invalid_range()),
            None => cmd
                .arguments
                .iter()
                .find(|a| a.name == *name)
                .and_then(|a| a.default.as_deref()),
        };
        let Some(arg) = arg else {
            return Self::ending(today, job.window_days);
        };
        let count = if let Ok(date) = arg.parse::<NaiveDate>() {
            u32::try_from((today - date).num_days() + 1).ok()
        } else {
            let (n, factor) = match arg.strip_suffix('w') {
                Some(weeks) => (weeks, 7),
                None => (arg.strip_suffix('d').unwrap_or(arg), 1),
            };
            n.parse::<u32>().ok().and_then(|n| n.checked_mul(factor))
        };
        let count = count
            .filter(|n| (1..=max).contains(n))
            .ok_or_else(invalid_range)?;
        Self::ending(today, count)
    }

    fn dates(self) -> impl Iterator<Item = NaiveDate> {
        self.first.iter_days().take_while(move |d| *d <= self.last)
    }

    fn contains(self, date: NaiveDate) -> bool {
        (self.first..=self.last).contains(&date)
    }
}

fn row_date(output: &Output, row: &Value) -> Result<NaiveDate> {
    row[&output.date_field]
        .as_str()
        .and_then(|s| s.get(..10))
        .ok_or_else(|| Error::InvalidOutput("missing date".into()))?
        .parse()
        .map_err(|_| Error::InvalidOutput("invalid date".into()))
}

fn resource<'a>(manifest: &'a Manifest, name: &str) -> Result<&'a Resource> {
    manifest
        .resources
        .iter()
        .find(|r| r.name == name)
        .ok_or_else(|| Error::InvalidManifest(format!("unknown resource {name}")))
}

fn producer<'a>(manifest: &'a Manifest, name: &str) -> Result<(&'a Job, &'a Output)> {
    manifest
        .jobs
        .iter()
        .find_map(|job| {
            job.outputs
                .iter()
                .find(|o| o.resource == name)
                .map(|o| (job, o))
        })
        .ok_or_else(|| Error::InvalidManifest(format!("no job produces {name}")))
}

// JSON framing keeps arbitrary scope strings and composite scalar keys distinct.
fn partition(scope: &str, m: &Manifest, job: &Job, parent: &str) -> Result<String> {
    let schemas = job
        .outputs
        .iter()
        .map(|o| resource(m, &o.resource))
        .collect::<Result<Vec<_>>>()?;
    let schema = schedule::text_hash(&serde_json::to_string(&(
        &job.foreach,
        &job.outputs,
        schemas,
    ))?);
    checked_key(format!(
        "{}{}\0",
        json!(scope),
        json!([m.name, job.name, schema, parent])
    ))
}

fn checked_key(key: String) -> Result<String> {
    if key.len() > usize::from(u16::MAX) {
        return Err(Error::Cache("plugin cache key exceeds 65535 bytes".into()));
    }
    Ok(key)
}

fn row_prefix(key: &str, name: &str) -> String {
    format!("{key}{}\0", json!(name))
}

fn expired(job: &Job, observed: u64, now: u64) -> bool {
    job.retention_secs > 0 && now.saturating_sub(observed) >= job.retention_secs
}

fn fingerprint(m: &Manifest, job: &Job) -> u64 {
    schedule::fingerprint(&[
        schedule::text_hash(&m.version),
        schedule::text_hash(&job.handler),
        job.window_days.into(),
        job.recent_days.into(),
        job.max_days.into(),
    ])
}

impl Cache {
    fn today(&self, now: i64) -> Result<NaiveDate> {
        Ok(DateTime::from_timestamp(now, 0)
            .ok_or_else(|| Error::Cache("invalid clock".into()))?
            .with_timezone(&self.timezone)
            .date_naive())
    }

    pub fn open(db: &Database) -> Result<Self> {
        Ok(Self {
            db: db.clone(),
            timezone: std::env::var("TZ")
                .or_else(|_| iana_time_zone::get_timezone())
                .ok()
                .and_then(|tz| tz.parse().ok())
                .unwrap_or(chrono_tz::UTC),
            store: db.keyspace("plugin_cache_v0", Default::default)?,
        })
    }

    fn remove_prefix(&self, batch: &mut OwnedWriteBatch, prefix: &str) -> Result<()> {
        for entry in self.store.prefix(prefix) {
            batch.remove(&self.store, entry.key()?);
        }
        Ok(())
    }

    pub fn purge(&self, batch: &mut OwnedWriteBatch, prefix: &str) -> Result<()> {
        let mut start = serde_json::to_string(prefix)?;
        start.pop(); // Closing quote
        self.remove_prefix(batch, &start)
    }

    fn state(&self, view: &Snapshot, key: &str) -> Result<State> {
        let Some(raw) = view.get(&self.store, key)? else {
            return Ok(State::default());
        };
        Ok(serde_json::from_slice(&raw)?)
    }

    fn rows(
        &self,
        view: &Snapshot,
        key: &str,
        name: &str,
    ) -> impl Iterator<Item = Result<(String, Row)>> {
        view.prefix(&self.store, row_prefix(key, name))
            .map(|entry| {
                let (k, v) = entry.into_inner()?;
                let key = std::str::from_utf8(&k)?.to_owned();
                Ok((key, serde_json::from_slice(&v)?))
            })
    }

    fn plans(
        &self,
        view: &Snapshot,
        scope: &str,
        m: &Manifest,
        job: &Job,
        now: i64,
    ) -> Result<Vec<Plan>> {
        let today = self.today(now)?;
        let now = u64::try_from(now)?;
        let parents = if job.foreach.is_empty() {
            vec![None]
        } else {
            let (root, output) = producer(m, &job.foreach)?;
            if !root.foreach.is_empty() {
                return Err(Error::InvalidManifest(
                    "nested foreach is unsupported".into(),
                ));
            }
            let key = partition(scope, m, root, "")?;
            let mut rows = Vec::new();
            for entry in self.rows(view, &key, &job.foreach) {
                let (k, row) = entry?;
                if !expired(root, row.observed, now)
                    && (output.date_field.is_empty()
                        || Window::ending(today, root.window_days)?
                            .contains(row_date(output, &row.value)?))
                {
                    if rows.len() >= 1024 || (rows.len() + 1) * (job.window_days as usize) > 100_000
                    {
                        return Err(crate::wasm::Error::LimitExceeded(
                            "too many dependent partitions",
                        )
                        .into());
                    }
                    rows.push(Some((k, row.value)));
                }
            }
            rows
        };
        let cadence = Cadence {
            every: job.interval_secs,
            full_every: (job.full_interval_secs > 0).then_some(job.full_interval_secs),
        };
        let fp = fingerprint(m, job);
        let mut plans = Vec::new();
        for parent in parents {
            let key = partition(scope, m, job, parent.as_ref().map_or("", |(k, _)| k))?;
            let state = self.state(view, &key)?;
            let s = &state.schedule;
            let mut due_at = schedule::due_at(&key, s, cadence, fp, JITTER);
            let full =
                state.invalidated || schedule::run_is_full(&key, s, cadence, fp, JITTER, now);
            if job.retention_secs != 0 {
                due_at = due_at
                    .min(state.observed.saturating_add(job.retention_secs))
                    .max(s.retry_at);
            }
            if state.invalidated {
                due_at = s.retry_at;
            }
            let window = if job.window_days == 0 {
                None
            } else {
                let all = Window::ending(today, job.window_days)?;
                let recent = match job.recent_days {
                    0 => all,
                    _ if job.history_interval_secs == 0 => all,
                    n => Window::ending(today, n.min(job.window_days))?,
                };
                let mut first = if state.invalidated
                    || (full && (cadence.full_every.is_some() || s.fingerprint != fp))
                {
                    all.first
                } else {
                    recent.first
                };
                for day in all.dates() {
                    let observed = state
                        .days
                        .get(&day.num_days_from_ce())
                        .copied()
                        .unwrap_or_default();
                    if observed == 0 || expired(job, observed, now) {
                        due_at = s.retry_at;
                        first = first.min(day);
                    } else if day < recent.first {
                        let next = observed
                            .saturating_add(job.history_interval_secs)
                            .max(s.retry_at);
                        due_at = due_at.min(next);
                        if next <= now {
                            first = first.min(day);
                        }
                    }
                }
                Some(Window { first, last: today })
            };
            plans.push(Plan {
                job: job.name.clone(),
                key,
                fingerprint: fp,
                parent,
                state,
                due_at,
                window,
                full,
                temporary: false,
            });
        }
        Ok(plans)
    }

    pub fn due(&self, scope: &str, manifest: &Manifest, now: i64) -> Result<Vec<Plan>> {
        let view = self.db.snapshot();
        let mut due = Vec::new();
        for job in &manifest.jobs {
            due.extend(
                self.plans(&view, scope, manifest, job, now)?
                    .into_iter()
                    .filter(|p| p.due_at <= now as u64),
            );
        }
        Ok(due)
    }

    pub fn refresh(
        &self,
        stage: RefreshStage,
        scope: &str,
        manifest: &Manifest,
        cmd: &Command,
        args: &Value,
        now: i64,
    ) -> Result<Vec<Plan>> {
        let mut plans = Vec::new();
        let view = self.db.snapshot();
        let mut seen = BTreeSet::new();
        for input in &cmd.inputs {
            let (job, _) = producer(manifest, &input.resource)?;
            let job = match (stage, job.foreach.is_empty()) {
                (RefreshStage::Roots, false) => producer(manifest, &job.foreach)?.0,
                (RefreshStage::Children, true) => continue,
                _ => job,
            };
            if !seen.insert(&job.name) {
                continue;
            }
            let window = if job.window_days > 0 {
                Some(Window::requested(job, cmd, args, self.today(now)?)?)
            } else {
                None
            };
            for mut plan in self.plans(&view, scope, manifest, job, now)? {
                plan.full = true;
                plan.temporary = window.is_some_and(|w| {
                    (w.last - w.first).num_days() + 1 != i64::from(job.window_days)
                });
                plan.window = window;
                plans.push(plan);
            }
        }
        Ok(plans)
    }

    pub fn status(&self, scope: &str, manifest: &Manifest, now: i64) -> Result<Vec<JobStatus>> {
        let view = self.db.snapshot();
        let mut jobs = Vec::new();
        for job in &manifest.jobs {
            for plan in self.plans(&view, scope, manifest, job, now)? {
                let s = plan.state.schedule;
                let parent = if let Some((_, row)) = &plan.parent {
                    let keys = &resource(manifest, &job.foreach)?.keys;
                    Some(
                        keys.iter()
                            .map(|k| (k.clone(), row[k].clone()))
                            .collect::<BTreeMap<_, _>>(),
                    )
                } else {
                    None
                };
                let status = if s.retry_at > now as u64 {
                    JobPhase::BackingOff
                } else if plan.due_at <= now as u64 {
                    JobPhase::Due
                } else {
                    JobPhase::Waiting
                };
                jobs.push(JobStatus {
                    job: job.name.clone(),
                    parent,
                    status,
                    interval_secs: job.interval_secs,
                    last_success: s.last_ok,
                    last_full: s.last_full,
                    due_at: plan.due_at,
                    failures: s.failures,
                    retry_at: s.retry_at,
                    error: plan.state.error,
                    error_code: plan.state.error_code,
                });
            }
        }
        Ok(jobs)
    }

    fn current(&self, scope: &str, plan: &Plan) -> Result<State> {
        if !plan.key.starts_with(&serde_json::to_string(scope)?) {
            return Err(Error::Superseded("plugin scope changed"));
        }
        if let Some((key, expected)) = &plan.parent {
            let raw = self
                .store
                .get(key)?
                .ok_or(Error::Superseded("parent removed"))?;
            if serde_json::from_slice::<Row>(&raw)?.value != *expected {
                return Err(Error::Superseded("parent changed"));
            }
        }
        let state = self.state(&self.db.snapshot(), &plan.key)?;
        if state.revision != plan.state.revision {
            return Err(Error::Superseded("superseded fetch"));
        }
        Ok(state)
    }

    pub fn failed(&self, scope: &str, plan: &Plan, error: &Error, now: i64) -> Result<()> {
        let mut state = self.current(scope, plan)?;
        if plan.temporary {
            return Ok(());
        }
        let s = &mut state.schedule;
        s.failures = s.failures.saturating_add(1);
        s.retry_at = u64::try_from(now)?
            .saturating_add(schedule::backoff(s.failures, schedule::SERVER_BACKOFF_CAP));
        state.error = Some(error.to_string());
        state.error_code = Some(error.code());
        state.refresh = None;
        state.revision += 1;
        Ok(self.store.insert(&plan.key, serde_json::to_vec(&state)?)?)
    }

    /// Bump each affected revision without claiming a complete fetch.
    pub fn apply_action(
        &self,
        scope: &str,
        manifest: &Manifest,
        action: &Action,
        resources: Value,
        now: i64,
    ) -> Result<()> {
        let resources: BTreeMap<String, Vec<Value>> = if resources.is_null() {
            BTreeMap::new()
        } else {
            serde_json::from_value(resources)
                .map_err(|_| Error::InvalidOutput("invalid action resources".into()))?
        };
        let view = self.db.snapshot();
        let mut batch = self.db.batch();
        let mut affected = BTreeMap::new();
        for (name, rows) in resources {
            let (job, _) = producer(manifest, &name)?;
            if !action.upsert.contains(&name) || !job.foreach.is_empty() || job.window_days != 0 {
                return Err(Error::InvalidOutput(format!(
                    "undeclared upsert for {name}"
                )));
            }
            let schema = resource(manifest, &name)?;
            let key = partition(scope, manifest, job, "")?;
            let prefix = row_prefix(&key, &name);
            let mut keys = BTreeSet::new();
            for value in rows {
                let row = row_key(&prefix, schema, &value, false)?;
                if !keys.insert(row.clone()) {
                    return Err(Error::InvalidOutput(format!("duplicate {name} key")));
                }
                batch.insert(
                    &self.store,
                    row,
                    serde_json::to_vec(&Row {
                        observed: u64::try_from(now)?,
                        value,
                    })?,
                );
            }
            affected.insert(key, false);
        }
        for job in manifest
            .jobs
            .iter()
            .filter(|j| action.refresh.contains(&j.name))
        {
            for plan in self.plans(&view, scope, manifest, job, now)? {
                affected.insert(plan.key, true);
            }
        }
        if affected.is_empty() {
            return Ok(());
        }
        for (key, invalidate) in affected {
            let mut state = self.state(&view, &key)?;
            state.revision += 1;
            state.refresh = None;
            if invalidate {
                state.invalidated = true;
                state.schedule.retry_at = 0;
            }
            batch.insert(&self.store, key, serde_json::to_vec(&state)?);
        }
        Ok(batch.commit()?)
    }

    pub fn commit(
        &self,
        scope: &str,
        manifest: &Manifest,
        plan: &Plan,
        output: &Value,
        now: i64,
    ) -> Result<()> {
        let job = manifest
            .jobs
            .iter()
            .find(|job| job.name == plan.job)
            .ok_or(Error::Superseded("job removed"))?;
        let parent = plan.parent.as_ref().map_or("", |(k, _)| k.as_str());
        if plan.key != partition(scope, manifest, job, parent)?
            || plan.fingerprint != fingerprint(manifest, job)
        {
            return Err(Error::Superseded("job changed"));
        }
        let mut state = self.current(scope, plan)?;
        let now = u64::try_from(now)?;
        let resources = output["resources"]
            .as_object()
            .ok_or_else(|| Error::InvalidOutput("missing resources".into()))?;
        let deletes = match output.get("deletes") {
            Some(Value::Object(deletes)) => Some(deletes),
            Some(_) => return Err(Error::InvalidOutput("invalid deletes".into())),
            None => None,
        };
        for name in resources.keys() {
            if !job.outputs.iter().any(|o| o.resource == *name) {
                return Err(Error::InvalidOutput("undeclared resource".into()));
            }
        }
        if let Some(deletes) = deletes {
            for name in deletes.keys() {
                if !job
                    .outputs
                    .iter()
                    .any(|o| o.resource == *name && o.mode == "changes")
                {
                    return Err(Error::InvalidOutput("undeclared deletes".into()));
                }
            }
        }
        let checkpoint = &output["checkpoint"];
        if serde_json::to_vec(checkpoint)?.len() > MAX_CHECKPOINT {
            return Err(Error::InvalidOutput("checkpoint exceeds 64 KiB".into()));
        }

        let view = self.db.snapshot();
        let mut batch = self.db.batch();
        for out in &job.outputs {
            let name = &out.resource;
            let schema = resource(manifest, name)?;
            let rows = resources
                .get(name)
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    Error::InvalidOutput(format!("missing or invalid rows for {name}"))
                })?;
            let removed = match deletes.and_then(|d| d.get(name)) {
                Some(Value::Array(rows)) => rows.as_slice(),
                Some(_) => return Err(Error::InvalidOutput("invalid delete list".into())),
                None => &[],
            };
            let prefix = row_prefix(&plan.key, name);
            let mut keys = BTreeSet::new();
            for row in rows {
                let key = row_key(&prefix, schema, row, false)?;
                if !keys.insert(key.clone()) {
                    return Err(Error::InvalidOutput(format!("duplicate {name} key")));
                }
                if !out.date_field.is_empty() {
                    let date = row_date(out, row)?;
                    if plan.window.is_none_or(|w| !w.contains(date)) {
                        return Err(Error::InvalidOutput(format!(
                            "{name} outside requested range"
                        )));
                    }
                }
                batch.insert(
                    &self.store,
                    key,
                    serde_json::to_vec(&Row {
                        observed: now,
                        value: row,
                    })?,
                );
            }
            let mut deleted = BTreeSet::new();
            for row in removed {
                let key = row_key(&prefix, schema, row, true)?;
                if keys.contains(&key) || !deleted.insert(key) {
                    return Err(Error::InvalidOutput(format!("conflicting {name} key")));
                }
            }
            let dated = !out.date_field.is_empty();
            if out.mode != "replace" && !dated && job.retention_secs == 0 && deleted.is_empty() {
                continue;
            }
            for entry in self.rows(&view, &plan.key, name) {
                let (key, old) = entry?;
                let date = dated.then(|| row_date(out, &old.value)).transpose()?;
                let in_range = date.is_none_or(|d| plan.window.is_some_and(|w| w.contains(d)));
                if keys.contains(&key) || deleted.contains(&key) {
                    if !in_range {
                        return Err(Error::InvalidOutput(format!(
                            "cannot change {name} outside requested range"
                        )));
                    }
                    if keys.contains(&key) {
                        continue;
                    }
                }
                let too_old = date.is_some_and(|day| {
                    plan.window.is_some_and(|w| {
                        (w.last - day).num_days() >= i64::from(job.max_days.max(job.window_days))
                    })
                });
                if (out.mode == "replace" && in_range)
                    || deleted.contains(&key)
                    || too_old
                    || expired(job, old.observed, now)
                {
                    batch.remove(&self.store, &key);
                    for child in manifest.jobs.iter().filter(|j| j.foreach == *name) {
                        self.remove_prefix(&mut batch, &partition(scope, manifest, child, &key)?)?;
                    }
                }
            }
        }
        if let Some(w) = plan.window {
            let max = i64::from(job.max_days.max(job.window_days));
            state.days.retain(|d, at| {
                i64::from(w.last.num_days_from_ce() - *d) < max && !expired(job, *at, now)
            });
            state
                .days
                .extend(w.dates().map(|d| (d.num_days_from_ce(), now)));
        }
        state.observed = now;
        state.revision += 1;
        state.refresh = plan.full.then(|| match plan.window {
            Some(w) => Refresh::Dates(w.first.num_days_from_ce(), w.last.num_days_from_ce()),
            None => Refresh::All,
        });
        if !plan.temporary {
            state.invalidated = false;
            state.schedule = JobState {
                last_ok: now,
                last_full: if plan.full {
                    now
                } else {
                    state.schedule.last_full
                },
                fingerprint: plan.fingerprint,
                ..Default::default()
            };
            state.error = None;
            state.error_code = None;
            state.checkpoint = checkpoint.clone();
        }
        batch.insert(&self.store, &plan.key, serde_json::to_vec(&state)?);
        Ok(batch.commit()?)
    }

    pub fn values(
        &self,
        scope: &str,
        manifest: &Manifest,
        resource_name: &str,
        field: &str,
    ) -> Result<Vec<String>> {
        if !resource(manifest, resource_name)?
            .fields
            .contains_key(field)
        {
            return Err(Error::InvalidManifest(format!("unknown field {field}")));
        }
        let (job, _) = producer(manifest, resource_name)?;
        let now = Local::now().timestamp();
        let view = self.db.snapshot();
        let mut values = BTreeSet::new();
        for plan in self.plans(&view, scope, manifest, job, now)? {
            for entry in self.rows(&view, &plan.key, resource_name) {
                let row = entry?.1;
                if expired(job, row.observed, now as u64) {
                    continue;
                }
                match &row.value[field] {
                    Value::String(s) => {
                        values.insert(s.clone());
                    }
                    v @ (Value::Bool(_) | Value::Number(_)) => {
                        values.insert(v.to_string());
                    }
                    _ => {}
                }
            }
        }
        Ok(values.into_iter().collect())
    }

    pub fn read(
        &self,
        scope: &str,
        manifest: &Manifest,
        cmd: &Command,
        args: &Value,
        now: i64,
    ) -> Result<(Value, Vec<String>)> {
        let view = self.db.snapshot();
        let mut data = json!({});
        let mut remaining = forskap_plugin::MAX_MESSAGE;
        let mut warnings = BTreeSet::new();
        for input in &cmd.inputs {
            let name = &input.resource;
            let schema = resource(manifest, name)?;
            let (job, out) = producer(manifest, name)?;
            let window = if out.date_field.is_empty() {
                None
            } else {
                Some(Window::requested(job, cmd, args, self.today(now)?)?)
            };
            let mut rows = Vec::new();
            if !job.foreach.is_empty() {
                let (root, parent) = producer(manifest, &job.foreach)?;
                let range = if parent.date_field.is_empty() {
                    None
                } else {
                    Some(Window::ending(self.today(now)?, root.window_days)?)
                };
                for plan in self.plans(&view, scope, manifest, root, now)? {
                    coverage(&plan, root, parent, range, now as u64, &mut warnings)?;
                }
            }
            for plan in self.plans(&view, scope, manifest, job, now)? {
                coverage(&plan, job, out, window, now as u64, &mut warnings)?;
                for entry in self.rows(&view, &plan.key, name) {
                    let row = entry?.1;
                    if expired(job, row.observed, now as u64) {
                        continue;
                    }
                    if let Some(range) = window
                        && !range.contains(row_date(out, &row.value)?)
                    {
                        continue;
                    }
                    remaining = remaining
                        .checked_sub(serde_json::to_vec(&row.value)?.len() + 1)
                        .ok_or(crate::wasm::Error::LimitExceeded(
                            "plugin input rows exceed 8 MiB",
                        ))?;
                    rows.push(row.value);
                }
            }
            data[&input.name] = select(rows, schema, input, args)?;
        }
        crate::wasm::encode(&data, "plugin query result")?;
        Ok((data, warnings.into_iter().collect()))
    }
}

fn coverage(
    plan: &Plan,
    job: &Job,
    out: &Output,
    window: Option<Window>,
    now: u64,
    warnings: &mut BTreeSet<String>,
) -> Result<()> {
    let name = &out.resource;
    let mut stale = None;
    let mut check = |observed: u64, threshold: u64| -> Result<()> {
        if observed == 0 || expired(job, observed, now) {
            return Err(plan.incomplete(name));
        }
        if job.stale_after_secs > 0 && now.saturating_sub(observed) > threshold {
            stale = Some(observed.min(stale.unwrap_or(observed)));
        }
        Ok(())
    };
    if let Some(window) = window {
        for day in window.dates() {
            let at = plan
                .state
                .days
                .get(&day.num_days_from_ce())
                .ok_or_else(|| plan.incomplete(name))?;
            let history =
                job.recent_days > 0 && (window.last - day).num_days() >= i64::from(job.recent_days);
            let mut threshold = job.stale_after_secs;
            if history && job.history_interval_secs > 0 {
                // Allow one regular polling interval for the history run to finish.
                threshold =
                    threshold.max(job.history_interval_secs.saturating_add(job.interval_secs));
            }
            check(*at, threshold)?;
        }
    } else {
        check(plan.state.observed, job.stale_after_secs)?;
    }
    if let Some(observed) = stale {
        warnings.insert(format!("{name} is stale (observed at {observed})"));
    }
    Ok(())
}

pub(super) fn valid(value: &Value, ty: &str) -> bool {
    if value.is_null() && ty.ends_with('?') {
        return true;
    }
    match ty.trim_end_matches('?') {
        "string" => value.is_string(),
        "bool" => value.is_boolean(),
        "int64" | "duration" => value.is_i64(),
        "uint64" => value.is_u64(),
        "float64" => value.is_number(),
        "date" => value
            .as_str()
            .is_some_and(|s| s.len() == 10 && s.parse::<NaiveDate>().is_ok()),
        "timestamp" => value
            .as_str()
            .is_some_and(|s| DateTime::parse_from_rfc3339(s).is_ok()),
        "record" => value.is_object(),
        "list" => value.is_array(),
        "json" => true,
        _ => false,
    }
}

fn row_key(prefix: &str, schema: &Resource, row: &Value, deletion: bool) -> Result<String> {
    let fields = row
        .as_object()
        .ok_or_else(|| Error::InvalidOutput("expected row object".into()))?;
    if fields
        .keys()
        .any(|f| !schema.fields.contains_key(f) || (deletion && !schema.keys.contains(f)))
    {
        return Err(Error::InvalidOutput(format!(
            "undeclared field in {}",
            schema.name
        )));
    }
    for (field, ty) in &schema.fields {
        if deletion && !schema.keys.contains(field) {
            continue;
        }
        if !fields
            .get(field)
            .map_or(ty.ends_with('?'), |v| valid(v, ty))
        {
            return Err(Error::InvalidOutput(format!(
                "expected {ty} for {}.{field}",
                schema.name
            )));
        }
    }
    let mut key = Vec::new();
    for field in &schema.keys {
        let value = &row[field];
        if !value.is_string() && !value.is_number() && !value.is_boolean() {
            return Err(Error::InvalidOutput(format!("invalid key field {field}")));
        }
        key.push(value);
    }
    checked_key(format!("{prefix}{}", serde_json::to_string(&key)?))
}

fn compare(a: &Value, b: &Value, ty: &str) -> Ordering {
    let integer = |v: &Value| {
        v.as_i64()
            .map(i128::from)
            .or_else(|| v.as_u64().map(i128::from))
    };
    let timestamp = |v: &Value| {
        v.as_str()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
    };
    match ty.trim_end_matches('?') {
        "timestamp" => timestamp(a).cmp(&timestamp(b)),
        "int64" | "duration" | "uint64" => integer(a).cmp(&integer(b)),
        "float64" => a
            .as_f64()
            .partial_cmp(&b.as_f64())
            .unwrap_or(Ordering::Equal),
        "bool" => a.as_bool().cmp(&b.as_bool()),
        _ => a.as_str().cmp(&b.as_str()),
    }
}

fn equal(a: &Value, b: &Value, ty: &str) -> bool {
    match ty.trim_end_matches('?') {
        "float64" | "timestamp" => compare(a, b, ty).is_eq(),
        _ => a == b,
    }
}

fn operand(value: &Value, args: &Value, ty: &str, list: bool) -> Result<Value> {
    let Some(arg) = value.as_str().and_then(|s| s.strip_prefix("$args.")) else {
        return Ok(value.clone());
    };
    let value = args
        .get(arg)
        .ok_or_else(|| Error::InvalidArguments(format!("missing argument {arg}")))?;
    if let Some(text) = value.as_str()
        && (list
            || matches!(
                ty.trim_end_matches('?'),
                "int64" | "duration" | "uint64" | "float64" | "bool"
            ))
    {
        return serde_json::from_str(text)
            .map_err(|_| Error::InvalidArguments(format!("invalid {arg}")));
    }
    Ok(value.clone())
}

fn select(mut rows: Vec<Value>, schema: &Resource, input: &Input, args: &Value) -> Result<Value> {
    let field_type = |field: &str| {
        schema
            .fields
            .get(field)
            .ok_or_else(|| Error::InvalidManifest(format!("unknown field {field}")))
    };
    let ordered = |ty: &str| !matches!(ty.trim_end_matches('?'), "record" | "list" | "json");
    for f in &input.filters {
        let ty = field_type(&f.field)?;
        let value = operand(&f.value, args, ty, f.op == "in")?;
        if f.op == "in" {
            let set = value
                .as_array()
                .ok_or_else(|| Error::InvalidArguments("in expects a list".into()))?;
            if set.iter().any(|v| !valid(v, ty)) {
                return Err(Error::InvalidArguments(format!(
                    "invalid list for {}",
                    f.field
                )));
            }
            rows.retain(|row| set.iter().any(|v| equal(&row[&f.field], v, ty)));
            continue;
        }
        if !valid(&value, ty) {
            return Err(Error::InvalidArguments(format!(
                "invalid filter for {}",
                f.field
            )));
        }
        if f.op != "eq" && !ordered(ty) {
            return Err(Error::InvalidManifest(format!("cannot order {}", f.field)));
        }
        if !matches!(f.op.as_str(), "eq" | "ge" | "gt" | "le" | "lt") {
            return Err(Error::InvalidManifest(format!("unknown filter {}", f.op)));
        }
        rows.retain(|row| {
            let v = &row[&f.field];
            if f.op == "eq" {
                return equal(v, &value, ty);
            }
            if v.is_null() || value.is_null() {
                return false;
            }
            let order = compare(v, &value, ty);
            match f.op.as_str() {
                "ge" => order.is_ge(),
                "gt" => order.is_gt(),
                "le" => order.is_le(),
                "lt" => order.is_lt(),
                _ => false,
            }
        });
    }
    let order = &input.order_by;
    if !order.is_empty() {
        let ty = field_type(order)?;
        if !ordered(ty) {
            return Err(Error::InvalidManifest(format!("cannot order {order}")));
        }
        rows.sort_by(|a, b| {
            let cmp = compare(&a[order], &b[order], ty);
            if input.descending { cmp.reverse() } else { cmp }
        });
    }
    if input.limit > 0 {
        rows.truncate(input.limit as usize);
    }
    if !input.field.is_empty() {
        field_type(&input.field)?;
        for row in &mut rows {
            *row = row[&input.field].take();
        }
    }
    Ok(if input.single {
        rows.into_iter().next().unwrap_or(Value::Null)
    } else {
        Value::Array(rows)
    })
}

#[cfg(test)]
mod tests {
    use anyhow::Result;

    use super::*;

    const NOW: i64 = 1_779_969_600;
    const SCOPE: &str = "install/alex";

    fn cache() -> Cache {
        let dir = tempfile::tempdir().unwrap();
        Cache::open(
            &Database::builder(dir.keep())
                .temporary(true)
                .open()
                .unwrap(),
        )
        .unwrap()
    }

    fn fixture() -> Manifest {
        serde_json::from_value(json!({
            "name":"work",
            "resources":[
                {"name":"days","keys":["date"],"fields":{"date":"timestamp","hours":"int64"}},
                {"name":"balance","fields":{"amount":"string"}}
            ],
            "jobs":[{"name":"sheet","interval_secs":300,"window_days":7,"recent_days":2,
                "history_interval_secs":86400,"stale_after_secs":900,"max_days":366,
                "outputs":[{"resource":"days","mode":"replace","date_field":"date"},{"resource":"balance","mode":"replace"}]}],
            "commands":[{"range_arg":"range","arguments":[{"name":"range","default":"1w"}],"inputs":[
                {"name":"days","resource":"days","order_by":"date"},
                {"name":"total","resource":"balance","single":true,"field":"amount"}
            ]}]
        })).unwrap()
    }

    fn sheet(rows: Value, balance: &str) -> Value {
        json!({"resources":{"days":rows,"balance":[{"amount":balance}]},"checkpoint":"cursor"})
    }

    fn day(date: &Value) -> Value {
        json!({"date":format!("{}T00:00:00+12:00", date.as_str().unwrap()),"hours":8})
    }

    #[test]
    fn partition_distinguishes_invalid_manifests_from_cache_limits() {
        let mut m = fixture();
        let scope = "x".repeat(usize::from(u16::MAX));
        assert!(matches!(
            partition(&scope, &m, &m.jobs[0], ""),
            Err(Error::Cache(_))
        ));
        m.resources.clear();
        assert!(matches!(
            partition(SCOPE, &m, &m.jobs[0], ""),
            Err(Error::InvalidManifest(message)) if message == "unknown resource days"
        ));
    }

    #[test]
    fn booking_zone_controls_planning_and_reads_across_midnight() -> Result<()> {
        let mut cache = cache();
        cache.timezone = chrono_tz::Europe::Berlin;
        let m = fixture();
        let now = DateTime::parse_from_rfc3339("2026-03-29T22:30:00Z")?.timestamp();
        let plan = cache.due(SCOPE, &m, now)?.remove(0);
        assert_eq!(plan.input()["last"], "2026-03-30");
        let row = day(&plan.input()["last"]);
        cache.commit(SCOPE, &m, &plan, &sheet(json!([row]), "0"), now)?;
        let cmd = &m.commands[0];
        let args = json!({"range":"2026-03-30"});
        let refresh = cache
            .refresh(RefreshStage::Roots, SCOPE, &m, cmd, &args, now)?
            .remove(0);
        assert_eq!(refresh.input()["first"], "2026-03-30");
        assert_eq!(
            cache.read(SCOPE, &m, cmd, &args, now)?.0["days"],
            json!([row])
        );
        Ok(())
    }

    #[test]
    fn coverage_survives_restart_and_narrow_replacement() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let m = fixture();
        let cmd = &m.commands[0];
        let args = json!({});
        let rows = {
            let cache = Cache::open(&Database::builder(dir.path()).open()?)?;
            assert!(matches!(
                cache.read(SCOPE, &m, cmd, &args, NOW),
                Err(Error::MissingCoverage(resource)) if resource == "days"
            ));
            let plan = cache.due(SCOPE, &m, NOW)?.remove(0);
            let input = plan.input();
            assert_eq!(input["full"], true);
            let rows = json!([day(&input["first"]), day(&input["last"])]);
            cache.commit(SCOPE, &m, &plan, &sheet(rows.clone(), "old"), NOW)?;
            rows
        };
        let cache = Cache::open(&Database::builder(dir.path()).open()?)?;
        assert!(cache.due(SCOPE, &m, NOW + 100)?.is_empty());
        assert_eq!(cache.read(SCOPE, &m, cmd, &args, NOW)?.0["days"], rows);
        let plan = cache.due(SCOPE, &m, NOW + 1000)?.remove(0);
        assert_eq!(plan.window.unwrap().dates().count(), 2);
        cache.commit(SCOPE, &m, &plan, &sheet(json!([]), "new"), NOW + 1000)?;
        let (data, warnings) = cache.read(SCOPE, &m, cmd, &args, NOW + 1000)?;
        assert_eq!(data, json!({"days":[rows[0]],"total":"new"}));
        assert!(warnings.is_empty());
        let narrow = cache.read(SCOPE, &m, cmd, &json!({"range":"2d"}), NOW + 1000)?;
        assert_eq!(narrow, (json!({"days":[],"total":"new"}), vec![]));
        let history = cache.due(SCOPE, &m, NOW + 86400)?.remove(0);
        assert_eq!(history.window.unwrap().dates().count(), 7);
        Ok(())
    }

    #[test]
    fn history_has_its_own_warning_age_but_recent_days_and_balance_do_not() -> Result<()> {
        let cache = cache();
        let m = fixture();
        let cmd = &m.commands[0];
        let warnings = |at| cache.read(SCOPE, &m, cmd, &json!({}), at).map(|(_, w)| w);
        let first = cache.due(SCOPE, &m, NOW)?.remove(0);
        let output = sheet(json!([]), "0");
        cache.commit(SCOPE, &m, &first, &output, NOW)?;
        assert_eq!(warnings(NOW + 901)?.len(), 2);

        let at = NOW + 86400;
        let recent = cache
            .refresh(
                RefreshStage::Roots,
                SCOPE,
                &m,
                cmd,
                &json!({"range":"2d"}),
                at,
            )?
            .remove(0);
        cache.commit(SCOPE, &m, &recent, &output, at)?;
        assert!(warnings(at + 300)?.is_empty());
        let overdue = warnings(at + 301)?;
        assert_eq!(overdue.len(), 1);
        assert!(overdue[0].contains("days") && overdue[0].contains(&NOW.to_string()));
        Ok(())
    }

    #[test]
    fn only_a_successful_covering_refresh_supersedes_a_waiter() -> Result<()> {
        let cache = cache();
        let m = fixture();
        let plan = |range| -> Result<Plan> {
            Ok(cache
                .refresh(
                    RefreshStage::Roots,
                    SCOPE,
                    &m,
                    &m.commands[0],
                    &json!({"range":range}),
                    NOW,
                )?
                .remove(0))
        };
        let output = sheet(json!([]), "0");
        cache.commit(SCOPE, &m, &plan("1w")?, &output, NOW)?;
        let week = plan("1w")?;
        let day = plan("1d")?;
        assert!(!week.superseded_by(&plan("1w")?));
        cache.commit(SCOPE, &m, &day, &output, NOW)?;
        assert!(day.superseded_by(&plan("1d")?));
        assert!(!week.superseded_by(&plan("1w")?));
        cache.failed(
            SCOPE,
            &plan("1w")?,
            &Error::InvalidOutput("failed".into()),
            NOW,
        )?;
        assert!(!day.superseded_by(&plan("1d")?));
        cache.commit(SCOPE, &m, &plan("2w")?, &output, NOW)?;
        assert!(week.superseded_by(&plan("1w")?));
        assert!(day.superseded_by(&plan("1d")?));
        Ok(())
    }

    #[test]
    fn extensions_are_explicit_and_leave_the_regular_cursor_and_schedule_alone() -> Result<()> {
        let cache = cache();
        let mut m = fixture();
        m.jobs[0].full_interval_secs = 86400;
        let cmd = &m.commands[0];
        let args = json!({"range":"2w"});
        let first = cache.due(SCOPE, &m, NOW)?.remove(0);
        cache.commit(SCOPE, &m, &first, &sheet(json!([]), "0"), NOW)?;
        assert!(cache.read(SCOPE, &m, cmd, &args, NOW).is_err());
        let plans = cache.refresh(RefreshStage::Roots, SCOPE, &m, cmd, &args, NOW + 50)?;
        assert_eq!(plans.len(), 1);
        let input = plans[0].input();
        assert_eq!(input["last_success"], 0);
        assert!(input["checkpoint"].is_null());
        let old = day(&input["first"]);
        let mut extra = sheet(json!([old]), "1");
        extra["checkpoint"] = json!("one-off");
        cache.commit(SCOPE, &m, &plans[0], &extra, NOW + 50)?;
        let iso = json!({"range":input["first"]});
        assert_eq!(
            cache.read(SCOPE, &m, cmd, &iso, NOW + 50)?.0["days"],
            json!([old])
        );
        assert_eq!(
            cache.read(SCOPE, &m, cmd, &json!({}), NOW + 50)?.0["days"],
            json!([])
        );
        let next = cache.due(SCOPE, &m, NOW + 400)?.remove(0);
        assert_eq!(next.input()["checkpoint"], "cursor");
        assert_eq!(next.input()["last_success"], NOW);
        assert_eq!(next.window.unwrap().dates().count(), 2);
        for bad in ["367", "0d", "53w", "4294967295w", "bad", "2099-12-31"] {
            assert!(matches!(
                cache.refresh(
                    RefreshStage::Roots,
                    SCOPE,
                    &m,
                    cmd,
                    &json!({"range":bad}),
                    NOW
                ),
                Err(Error::InvalidArguments(_))
            ));
        }
        assert!(matches!(
            cache.read(SCOPE, &m, cmd, &json!({"range":7}), NOW),
            Err(Error::InvalidArguments(_))
        ));
        Ok(())
    }

    #[test]
    fn invalid_second_output_and_failures_preserve_snapshot_until_retry() -> Result<()> {
        let cache = cache();
        let mut m = fixture();
        m.jobs[0].full_interval_secs = 86400;
        let plan = cache.due(SCOPE, &m, NOW)?.remove(0);
        let day = day(&plan.input()["last"]);
        let original = sheet(json!([day]), "0");
        cache.commit(SCOPE, &m, &plan, &original, NOW)?;
        let at = NOW + 400;
        let plan = cache.due(SCOPE, &m, at)?.remove(0);
        let mut huge = original.clone();
        huge["checkpoint"] = json!("x".repeat(MAX_CHECKPOINT));
        for bad in [
            json!({}),
            json!({"resources":{},"deletes":false}),
            json!({"resources":{"days":[]},"checkpoint":"lost"}),
            json!({"resources":{"days":[],"balance":[{"amount":7}]}}),
            sheet(json!([day, day]), "1"),
            sheet(json!([{"date":"2001-01-01T12:00:00Z","hours":5}]), "1"),
            huge,
        ] {
            assert!(matches!(
                cache.commit(SCOPE, &m, &plan, &bad, at),
                Err(Error::InvalidOutput(_))
            ));
        }
        cache.failed(
            SCOPE,
            &plan,
            &Error::InvalidOutput("page two failed".into()),
            at,
        )?;
        let status = cache.status(SCOPE, &m, at)?;
        assert_eq!(status[0].retry_at, (at + 60) as u64);
        assert_eq!(
            status[0].error_code,
            Some(forskap_api::admin::PluginErrorCode::invalid_output)
        );
        assert!(cache.due(SCOPE, &m, at + 59)?.is_empty());
        assert_eq!(
            cache.read(SCOPE, &m, &m.commands[0], &json!({}), at)?.0,
            json!({"days":[day],"total":"0"})
        );
        let err = cache
            .read(SCOPE, &m, &m.commands[0], &json!({"range":"8"}), at)
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            format!(
                "incomplete coverage for days: page two failed (retry at {})",
                status[0].retry_at
            )
        );
        assert!(matches!(
            err,
            Error::SyncFailed { resource, detail, retry_at }
                if resource == "days" && detail == "page two failed" && retry_at == status[0].retry_at
        ));
        let retry = cache.due(SCOPE, &m, at + 60)?.remove(0);
        assert_eq!(retry.input()["checkpoint"], "cursor");
        cache.commit(SCOPE, &m, &retry, &sheet(json!([]), "1"), at + 60)?;
        let status = cache.status(SCOPE, &m, at + 60)?;
        assert!(status[0].error.is_none());
        assert!(status[0].error_code.is_none());
        assert!(matches!(
            cache.commit(SCOPE, &m, &plan, &original, at + 61),
            Err(Error::Superseded("superseded fetch"))
        ));
        Ok(())
    }

    fn projects() -> Manifest {
        serde_json::from_value(json!({
            "name":"work",
            "resources":[
                {"name":"projects","keys":["id"],"fields":{"id":"uint64","name":"string"}},
                {"name":"tasks","keys":["id"],"fields":{"id":"int64","title":"string?"}}
            ],
            "jobs":[
                {"name":"projects","interval_secs":60,"outputs":[{"resource":"projects","mode":"changes"}]},
                {"name":"tasks","foreach":"projects","interval_secs":300,"outputs":[{"resource":"tasks","mode":"replace"}]}
            ],
            "commands":[{"inputs":[{"name":"tasks","resource":"tasks","field":"title","order_by":"title"}]}]
        })).unwrap()
    }

    #[test]
    fn confirmed_action_supersedes_stale_fetch_and_schedules_refresh() -> Result<()> {
        let cache = cache();
        let mut m = projects();
        m.jobs.truncate(1);
        let plan = cache.due(SCOPE, &m, NOW)?.remove(0);
        let old = json!({"resources":{"projects":[{"id":1,"name":"old"}]}});
        cache.commit(SCOPE, &m, &plan, &old, NOW)?;
        let late = cache.due(SCOPE, &m, NOW + 100)?.remove(0);
        let mut effect = Action {
            upsert: vec!["projects".into()],
            ..Default::default()
        };
        let rows = json!({"projects":[{"id":1,"name":"new"}]});
        cache.apply_action(SCOPE, &m, &effect, rows.clone(), NOW + 1)?;
        assert!(cache.due(SCOPE, &m, NOW + 1)?.is_empty());
        assert!(matches!(
            cache.commit(SCOPE, &m, &late, &old, NOW + 101),
            Err(Error::Superseded(_))
        ));
        assert_eq!(cache.values(SCOPE, &m, "projects", "name")?, vec!["new"]);
        effect.upsert.clear();
        effect.refresh.push("projects".into());
        assert!(
            cache
                .apply_action(SCOPE, &m, &effect, rows, NOW + 1)
                .is_err()
        );
        assert!(cache.due(SCOPE, &m, NOW + 1)?.is_empty());
        cache.apply_action(SCOPE, &m, &effect, Value::Null, NOW + 1)?;
        let refresh = cache.due(SCOPE, &m, NOW + 1)?.remove(0);
        assert!(refresh.full);
        cache.failed(SCOPE, &refresh, &Error::Unavailable, NOW + 1)?;
        assert!(cache.due(SCOPE, &m, NOW + 2)?.is_empty());
        let retry = cache.due(SCOPE, &m, NOW + 100)?.remove(0);
        cache.commit(SCOPE, &m, &retry, &old, NOW + 100)?;
        assert!(cache.due(SCOPE, &m, NOW + 101)?.is_empty());
        Ok(())
    }

    #[test]
    fn refresh_plans_children_after_parent_commit_and_bounds_combined_results() -> Result<()> {
        let c = cache();
        let m = projects();
        let cmd = &m.commands[0];
        let plans = |stage| c.refresh(stage, SCOPE, &m, cmd, &json!({}), NOW);
        assert!(plans(RefreshStage::Children)?.is_empty());
        for id in 1..=2 {
            let root = plans(RefreshStage::Roots)?.remove(0);
            assert_eq!(root.job, "projects");
            c.commit(
                SCOPE,
                &m,
                &root,
                &json!({"resources":{"projects":[{"id":id,"name":"work"}]}}),
                NOW,
            )?;
            let children = plans(RefreshStage::Children)?;
            assert_eq!(children.len(), id);
            let plan = children
                .iter()
                .find(|p| p.input()["parent"]["id"] == id)
                .unwrap();
            let title = "x".repeat(forskap_plugin::MAX_MESSAGE / 2);
            c.commit(
                SCOPE,
                &m,
                plan,
                &json!({"resources":{"tasks":[{"id":id,"title":title}]}}),
                NOW,
            )?;
        }
        let err = c.read(SCOPE, &m, cmd, &json!({}), NOW).unwrap_err();
        assert_eq!(
            err.code(),
            forskap_api::admin::PluginErrorCode::limit_exceeded
        );
        Ok(())
    }

    #[test]
    fn parent_partitions_have_independent_coverage_and_disappear_on_delete() -> Result<()> {
        let cache = cache();
        let m = projects();
        let cmd = &m.commands[0];
        let read = || cache.read(SCOPE, &m, cmd, &json!({}), NOW);
        assert!(read().is_err());
        let root = cache.due(SCOPE, &m, NOW)?.remove(0);
        let projects = json!({"resources":{"projects":[{"id":1,"name":"a"},{"id":2,"name":"b"}]}});
        cache.commit(SCOPE, &m, &root, &projects, NOW)?;
        let plans = cache.due(SCOPE, &m, NOW)?;
        assert_eq!(plans.len(), 2);
        for plan in &plans {
            assert!(read().is_err());
            let title = &plan.input()["parent"]["name"];
            let out = json!({"resources":{"tasks":[{"id":42,"title":title}]}});
            cache.commit(SCOPE, &m, plan, &out, NOW)?;
        }
        assert_eq!(read()?.0["tasks"], json!(["a", "b"]));
        let late = cache
            .refresh(RefreshStage::Children, SCOPE, &m, cmd, &json!({}), NOW)?
            .remove(0);
        let remove = json!({"resources":{"projects":[]},"deletes":{"projects":[{"id":1}]}});
        let root = cache.due(SCOPE, &m, NOW + 100)?.remove(0);
        cache.commit(SCOPE, &m, &root, &remove, NOW + 100)?;
        assert_eq!(read()?.0["tasks"], json!(["b"]));
        assert!(
            cache
                .commit(
                    SCOPE,
                    &m,
                    &late,
                    &json!({"resources":{"tasks":[]}}),
                    NOW + 100
                )
                .is_err()
        );
        let root = cache.due(SCOPE, &m, NOW + 200)?.remove(0);
        cache.commit(SCOPE, &m, &root, &projects, NOW + 200)?;
        assert!(read().is_err());
        assert_eq!(
            cache.due(SCOPE, &m, NOW + 200)?[0].input()["parent"]["id"],
            1
        );
        Ok(())
    }

    #[test]
    fn upsert_filter_order_limit_and_project_without_rounding_integers() -> Result<()> {
        let cache = cache();
        let mut m = projects();
        m.jobs.truncate(1);
        m.jobs[0].outputs[0].mode = "upsert".into();
        let lo = u64::MAX - 2;
        let hi = u64::MAX - 1;
        let rows = json!({"resources":{"projects":[{"id":lo,"name":"ok"},{"id":1,"name":"ok"},{"id":hi,"name":"old"}]}});
        let plan = cache.due(SCOPE, &m, NOW)?.remove(0);
        cache.commit(SCOPE, &m, &plan, &rows, NOW)?;
        let next = cache.due(SCOPE, &m, NOW + 100)?.remove(0);
        let delta = json!({"resources":{"projects":[{"id":hi,"name":"ok"},{"id":u64::MAX,"name":"outside"}]}});
        cache.commit(SCOPE, &m, &next, &delta, NOW + 100)?;
        let cmd = serde_json::from_value(json!({"inputs":[
            {"name":"ids","resource":"projects","field":"id","order_by":"id","descending":true,
             "filters":[{"field":"name","op":"eq","value":"$args.name"},{"field":"id","op":"ge","value":"$args.min"},
                        {"field":"id","op":"le","value":hi}]},
            {"name":"first","resource":"projects","order_by":"id","limit":1,
             "filters":[{"field":"id","op":"in","value":[hi,lo,1]},{"field":"id","op":"gt","value":1},
                        {"field":"id","op":"lt","value":u64::MAX}]}
        ]}))?;
        for args in [
            json!({"name":"ok"}),
            json!({"name":"ok","min":"bad"}),
            json!({"name":"ok","min":"-1"}),
        ] {
            assert!(matches!(
                cache.read(SCOPE, &m, &cmd, &args, NOW + 100),
                Err(Error::InvalidArguments(_))
            ));
        }
        let args = json!({"name":"ok","min":lo.to_string()});
        let data = cache.read(SCOPE, &m, &cmd, &args, NOW + 100)?.0;
        assert_eq!(data, json!({"ids":[hi,lo],"first":[{"id":lo,"name":"ok"}]}));
        assert_eq!(
            cache.values(SCOPE, &m, "projects", "name")?,
            ["ok", "outside"]
        );
        Ok(())
    }

    #[test]
    fn overlapping_fetches_cannot_overwrite_a_newer_result() -> Result<()> {
        let cache = cache();
        let mut m = fixture();
        m.jobs[0].full_interval_secs = 3600;
        let regular = cache.due(SCOPE, &m, NOW)?.remove(0);
        let forced = cache
            .refresh(
                RefreshStage::Roots,
                SCOPE,
                &m,
                &m.commands[0],
                &json!({}),
                NOW,
            )?
            .remove(0);
        let data = sheet(json!([]), "current");
        cache.commit(SCOPE, &m, &forced, &data, NOW)?;
        assert!(
            cache
                .commit(SCOPE, &m, &regular, &sheet(json!([]), "late"), NOW)
                .is_err()
        );
        assert!(
            cache
                .failed(
                    SCOPE,
                    &regular,
                    &Error::InvalidOutput("late failure".into()),
                    NOW
                )
                .is_err()
        );
        let next = cache.due(SCOPE, &m, NOW + 400)?.remove(0);
        assert!(!next.full);
        assert_eq!(next.input()["checkpoint"], "cursor");
        let full = cache.due(SCOPE, &m, NOW + 4000)?.remove(0);
        assert!(full.full);
        assert!(full.input()["checkpoint"].is_null());
        assert_eq!(full.window.unwrap().dates().count(), 7);
        m.jobs[0].window_days = 4;
        assert!(cache.commit(SCOPE, &m, &full, &data, NOW + 4000).is_err());
        assert_eq!(
            cache.due(SCOPE, &m, NOW)?[0]
                .window
                .unwrap()
                .dates()
                .count(),
            4
        );
        Ok(())
    }

    #[test]
    fn scopes_schema_changes_retention_and_purge() -> Result<()> {
        let cache = cache();
        let mut m = fixture();
        m.jobs[0].retention_secs = 100;
        let cmd = &m.commands[0];
        let data = sheet(json!([]), "balance");
        for scope in [SCOPE, "install/alex-2", "other/alex"] {
            let plan = cache.due(scope, &m, NOW)?.remove(0);
            assert!(cache.commit("wrong", &m, &plan, &data, NOW).is_err());
            cache.commit(scope, &m, &plan, &data, NOW)?;
        }
        assert!(cache.read(SCOPE, &m, cmd, &json!({}), NOW + 100).is_err());
        assert_eq!(cache.due(SCOPE, &m, NOW + 100)?.len(), 1);
        let mut changed = m.clone();
        changed.resources[0].version += 1;
        assert!(cache.read(SCOPE, &changed, cmd, &json!({}), NOW).is_err());
        assert_eq!(cache.due(SCOPE, &changed, NOW)?[0].input()["full"], true);
        let mut batch = cache.db.batch();
        cache.purge(&mut batch, "install/")?;
        batch.commit()?;
        for scope in [SCOPE, "install/alex-2"] {
            assert!(cache.read(scope, &m, cmd, &json!({}), NOW).is_err());
        }
        assert!(cache.read("other/alex", &m, cmd, &json!({}), NOW).is_ok());
        Ok(())
    }
}
