//! Validate the descriptor before any declarations reach clap or the scheduler.
use std::collections::{BTreeMap, BTreeSet};

use forskap_api::plugin::{
    ArgumentKind, Command, Manifest, Resource, Widget, identifier, valid_import_account,
};
use serde_json::Value;

use super::{Error, Result};

const BUILTINS: &[&str] = &[
    "help",
    "issue",
    "mr",
    "epic",
    "search",
    "activity",
    "time",
    "plugin",
    "auth",
    "sync",
    "queue",
    "status",
    "tick",
    "prompt",
    "config",
    "integration",
];

fn names<'a>(items: impl Iterator<Item = &'a String>) -> Result<BTreeSet<&'a str>> {
    let mut seen = BTreeSet::new();
    for s in items {
        if !identifier(s) || !seen.insert(s.as_str()) {
            return Err(Error::InvalidManifest(format!(
                "invalid or duplicate name {s:?}"
            )));
        }
    }
    Ok(seen)
}

fn fields(schema: &BTreeMap<String, String>) -> Result<()> {
    names(schema.keys())?;
    for (field, ty) in schema {
        if !matches!(
            ty.trim_end_matches('?'),
            "string"
                | "int64"
                | "uint64"
                | "float64"
                | "bool"
                | "date"
                | "timestamp"
                | "duration"
                | "record"
                | "list"
                | "json"
        ) {
            return Err(Error::InvalidManifest(format!(
                "invalid type {ty} for {field}"
            )));
        }
    }
    Ok(())
}

fn import_service(s: &str) -> bool {
    let name = s.to_ascii_lowercase();
    valid_import_account(s)
        && !s.contains(['@', '+'])
        && !name.contains("forskap")
        && !name.contains("gitlab-trackrd")
}

fn imports(m: &Manifest) -> Result<()> {
    names(m.imports.iter().map(|r| &r.name))?;
    let inputs: BTreeMap<_, _> = m
        .credentials
        .iter()
        .filter(|c| !c.stored)
        .map(|c| (&c.name, c.secret))
        .collect();
    for r in &m.imports {
        if r.name.len() > 256
            || !import_service(&r.service)
            || (!r.account.is_empty() && (!valid_import_account(&r.account) || r.lookup.is_some()))
            || r.lookup
                .as_ref()
                .is_some_and(|l| !import_service(&l.service) || !valid_import_account(&l.account))
        {
            return Err(Error::InvalidManifest(
                "invalid keyring import source".into(),
            ));
        }
        // A non-secret value could become the public account ID.
        let mut mapping = BTreeMap::from([(&r.value_field, true)]);
        if !r.account_field.is_empty() {
            mapping.insert(&r.account_field, false);
        }
        if r.value_field.len() > 256
            || r.account_field.len() > 256
            || r.account_field == r.value_field
            || mapping != inputs
        {
            return Err(Error::InvalidManifest(
                "invalid keyring login field mapping".into(),
            ));
        }
    }
    Ok(())
}

pub fn identity_fields(m: &Manifest) -> Result<Vec<&str>> {
    let visible = |name: &str| {
        m.credentials
            .iter()
            .any(|c| c.name == name && !c.stored && !c.secret)
    };
    let mut fields: Vec<_> = m.identity.iter().map(String::as_str).collect();
    if fields.is_empty() && m.authenticate.is_empty() {
        fields.extend(
            m.credentials
                .iter()
                .filter(|c| !c.secret && !c.stored)
                .map(|c| c.name.as_str()),
        );
        if fields.len() > 1 {
            return Err(Error::InvalidManifest(
                "declare identity for multiple nonsecret login fields".into(),
            ));
        }
    }
    fields.sort_unstable();
    if (!m.authenticate.is_empty() && !fields.is_empty())
        || fields.windows(2).any(|w| w[0] == w[1])
        || fields.iter().any(|name| !visible(name))
    {
        return Err(Error::InvalidManifest(
            "identity requires distinct nonsecret direct login fields".into(),
        ));
    }
    Ok(fields)
}

pub fn manifest(m: &Manifest) -> Result<()> {
    if m.protocol != super::PROTOCOL {
        return Err(Error::InvalidManifest("unsupported plugin protocol".into()));
    }
    if !identifier(&m.name) || BUILTINS.contains(&m.name.as_str()) {
        return Err(Error::InvalidManifest(format!(
            "invalid or reserved namespace {}",
            m.name
        )));
    }
    semver::Version::parse(&m.version)
        .map_err(|e| Error::InvalidManifest(format!("expected a SemVer plugin version: {e}")))?;
    if m.commands.is_empty() {
        return Err(Error::InvalidManifest("plugin needs commands".into()));
    }
    names(m.credentials.iter().map(|c| &c.name))?;
    identity_fields(m)?;
    imports(m)?;
    if m.authenticate.is_empty() {
        if m.credentials.iter().any(|c| c.stored) {
            return Err(Error::InvalidManifest(
                "stored credentials require an authentication handler".into(),
            ));
        }
    } else if !identifier(&m.authenticate)
        || !m.credentials.iter().any(|c| c.stored)
        || !m.credentials.iter().any(|c| !c.stored)
    {
        return Err(Error::InvalidManifest(
            "authentication needs login and stored fields".into(),
        ));
    }
    names(m.settings.keys())?;
    for setting in m.settings.values() {
        if setting.help.is_empty()
            || !matches!(
                setting.default,
                Value::Bool(_) | Value::String(_) | Value::Number(_)
            )
        {
            return Err(Error::InvalidManifest(
                "settings require a description and scalar default".into(),
            ));
        }
    }
    for origin in &m.origins {
        let url = url::Url::parse(origin).map_err(|err| Error::InvalidManifest(err.to_string()))?;
        if url.scheme() != "https" || url.origin().ascii_serialization() != *origin {
            return Err(Error::InvalidManifest(format!(
                "expected an HTTPS origin, got {origin}"
            )));
        }
    }
    names(m.resources.iter().map(|r| &r.name))?;
    let resources: BTreeMap<_, _> = m.resources.iter().map(|r| (r.name.as_str(), r)).collect();
    for r in &m.resources {
        fields(&r.fields)?;
        names(r.keys.iter())?;
        for key in &r.keys {
            if r.fields.get(key).is_none_or(|ty| {
                ty.ends_with('?') || matches!(ty.as_str(), "record" | "list" | "json")
            }) {
                return Err(Error::InvalidManifest(format!(
                    "resource {} needs a required scalar key field named {key}",
                    r.name
                )));
            }
        }
        for f in &r.search {
            if !r.fields.contains_key(f) {
                return Err(Error::InvalidManifest(format!("unknown search field {f}")));
            }
        }
    }
    names(m.jobs.iter().map(|j| &j.name))?;
    let mut producers = BTreeMap::new();
    for j in &m.jobs {
        if j.interval_secs == 0 || j.outputs.is_empty() || !identifier(&j.handler) {
            return Err(Error::InvalidManifest(format!(
                "invalid sync job {}",
                j.name
            )));
        }
        if j.max_days.max(j.window_days).max(j.recent_days) > super::MAX_DAYS {
            return Err(Error::InvalidManifest(format!(
                "sync windows cannot exceed {} days",
                super::MAX_DAYS
            )));
        }
        if j.max_days != 0 && j.window_days > j.max_days {
            return Err(Error::InvalidManifest("sync window exceeds maximum".into()));
        }
        for o in &j.outputs {
            let resource = resources.get(o.resource.as_str()).ok_or_else(|| {
                Error::InvalidManifest(format!(
                    "job {} references unknown output resource {}",
                    j.name, o.resource
                ))
            })?;
            if producers.insert(o.resource.as_str(), j).is_some() {
                return Err(Error::InvalidManifest(format!(
                    "multiple writers for {}",
                    o.resource
                )));
            }
            if !matches!(o.mode.as_str(), "replace" | "upsert" | "changes") {
                return Err(Error::InvalidManifest(format!(
                    "invalid strategy {}",
                    o.mode
                )));
            }
            if !o.date_field.is_empty()
                && (j.window_days == 0 || !resource.fields.contains_key(&o.date_field))
            {
                return Err(Error::InvalidManifest(format!(
                    "invalid date field {}",
                    o.date_field
                )));
            }
        }
    }
    for j in &m.jobs {
        if !j.foreach.is_empty() {
            let parent = producers
                .get(j.foreach.as_str())
                .ok_or_else(|| Error::InvalidManifest("missing parent job".into()))?;
            if !parent.foreach.is_empty() {
                return Err(Error::InvalidManifest(
                    "only one level of dependent jobs is supported".into(),
                ));
            }
        }
    }
    if let Some(name) = resources
        .keys()
        .find(|name| !producers.contains_key(**name))
    {
        return Err(Error::InvalidManifest(format!(
            "resource {name} has no sync job"
        )));
    }
    let mut paths = BTreeSet::new();
    for cmd in &m.commands {
        if cmd.path.is_empty()
            || cmd.path.iter().any(|s| !identifier(s) || s == "help")
            || !paths.insert(&cmd.path)
        {
            return Err(Error::InvalidManifest(
                "invalid or duplicate command path".into(),
            ));
        }
        if let Some(name) = cmd.account_arg.as_deref().filter(|n| !n.is_empty())
            && (m.credentials.is_empty()
                || !cmd
                    .arguments
                    .iter()
                    .any(|a| a.name == name && a.kind() != ArgumentKind::Flag))
        {
            return Err(Error::InvalidManifest(
                "expected an account argument with a value".into(),
            ));
        }
        if cmd.schema_version == 0 {
            return Err(Error::InvalidManifest(
                "command schema version must be positive".into(),
            ));
        }
        if let Some(action) = &cmd.action {
            if action.version == 0
                || !identifier(&action.execute)
                || (!action.prepare.is_empty() && !identifier(&action.prepare))
                || !cmd.handler.is_empty()
            {
                return Err(Error::InvalidManifest(
                    "invalid action version or handlers".into(),
                ));
            }
            for job in names(action.refresh.iter())? {
                if !m.jobs.iter().any(|j| j.name == job) {
                    return Err(Error::InvalidManifest(format!("unknown refresh job {job}")));
                }
            }
            for name in names(action.upsert.iter())? {
                if producers
                    .get(name)
                    .is_none_or(|j| !j.foreach.is_empty() || j.window_days != 0)
                    || resources[name].keys.is_empty()
                {
                    return Err(Error::InvalidManifest(format!(
                        "upsert requires a keyed, unpartitioned resource: {name}"
                    )));
                }
            }
        }
        command(cmd, &resources).map_err(|error| {
            Error::InvalidManifest(format!("command {}: {error}", cmd.path.join(" ")))
        })?;
    }
    for path in &paths {
        for len in 1..path.len() {
            if paths.contains(&path[..len].to_vec()) {
                return Err(Error::InvalidManifest(
                    "a command cannot also be a group".into(),
                ));
            }
        }
    }
    Ok(())
}

fn command(cmd: &Command, resources: &BTreeMap<&str, &Resource>) -> Result<()> {
    let args = cmd.validate_argument_schema()?;
    for a in &cmd.arguments {
        if a.kind() == ArgumentKind::Flag
            && a.default
                .as_deref()
                .is_some_and(|d| !matches!(d, "true" | "false"))
        {
            return Err(Error::InvalidManifest(
                "flag defaults must be true or false".into(),
            ));
        }
        if !a.completion.is_empty() {
            let (r, f) = a
                .completion
                .split_once('.')
                .ok_or_else(|| Error::InvalidManifest("expected resource.field".into()))?;
            if resources.get(r).is_none_or(|r| !r.fields.contains_key(f)) {
                return Err(Error::InvalidManifest("unknown completion field".into()));
            }
        }
    }
    if !cmd.range_arg.is_empty() && !args.contains(cmd.range_arg.as_str()) {
        return Err(Error::InvalidManifest("unknown range argument".into()));
    }
    let inputs = names(cmd.inputs.iter().map(|i| &i.name))?;
    for input in &cmd.inputs {
        let r = resources.get(input.resource.as_str()).ok_or_else(|| {
            Error::InvalidManifest(format!(
                "input {} references unknown resource {}",
                input.name, input.resource
            ))
        })?;
        for name in [&input.field, &input.order_by] {
            if !name.is_empty() && !r.fields.contains_key(name) {
                return Err(Error::InvalidManifest(format!(
                    "unknown input field {name}"
                )));
            }
        }
        for f in &input.filters {
            if !r.fields.contains_key(&f.field)
                || !matches!(f.op.as_str(), "eq" | "in" | "ge" | "le" | "gt" | "lt")
            {
                return Err(Error::InvalidManifest(format!(
                    "invalid filter on {}",
                    f.field
                )));
            }
            if let Some(name) = f.value.as_str().and_then(|s| s.strip_prefix("$args."))
                && !args.contains(name)
            {
                return Err(Error::InvalidManifest(format!(
                    "unknown filter argument {name}"
                )));
            }
        }
    }
    fields(&cmd.result)?;
    let result = if cmd.result.is_empty() {
        inputs
    } else {
        cmd.result.keys().map(String::as_str).collect()
    };
    widgets(&cmd.widgets, &result, cmd, resources)
}

fn widgets(
    items: &[Widget],
    result: &BTreeSet<&str>,
    cmd: &Command,
    resources: &BTreeMap<&str, &Resource>,
) -> Result<()> {
    for w in items {
        if !matches!(
            w.kind.as_str(),
            "table" | "section" | "summary" | "message" | "details"
        ) {
            return Err(Error::InvalidManifest(format!("unknown widget {}", w.kind)));
        }
        if !w.field.is_empty() && !result.contains(w.field.as_str()) {
            return Err(Error::InvalidManifest(format!(
                "unknown widget field {}",
                w.field
            )));
        }
        for label in std::iter::once(&w.label).chain(w.columns.iter().map(|c| &c.label)) {
            forskap_api::plugin::validate_label(label, |field| result.contains(field))?;
        }
        if cmd.handler.is_empty()
            && cmd.action.is_none()
            && let Some(input) = cmd.inputs.iter().find(|i| i.name == w.field)
        {
            let row = resources[input.resource.as_str()];
            for col in &w.columns {
                if !row.fields.contains_key(&col.field) {
                    return Err(Error::InvalidManifest(format!(
                        "unknown widget column {}",
                        col.field
                    )));
                }
            }
        }
        widgets(&w.children, result, cmd, resources)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn plugin_versions_require_full_semver() {
        let mut m: Manifest = serde_json::from_value(json!({
            "name":"demo", "protocol":"v0", "commands":[{"path":["get"]}]
        }))
        .unwrap();
        for version in ["", "1", "1.0", "v1.0.0", "0.01.0", "1.0.0-rc.01", "1.0.bad"] {
            m.version = version.into();
            assert!(manifest(&m).is_err(), "{version}");
        }
        m.version = "0.10.0-rc.1+build.2".into();
        manifest(&m).unwrap();
    }

    #[test]
    fn import_sources_are_exact_and_only_map_login_inputs() {
        let mut m: Manifest = serde_json::from_value(json!({
            "name":"demo", "protocol":"v0", "version":"1.0.1", "commands":[{"path":["get"]}],
            "authenticate":"login",
            "credentials":[{"name":"userid"},{"name":"password","secret":true},{"name":"token","stored":true}],
            "imports":[{
                "name":"legacy", "service":"legacy.cli",
                "account_field":"userid", "value_field":"password",
                "lookup":{"service":"legacy-user","account":"default"}
            }]
        })).unwrap();
        manifest(&m).unwrap();
        let recipe = m.imports[0].clone();
        for service in [
            "",
            "*",
            "legacy?",
            "/tmp/key",
            "$(cmd)",
            "ForSkapd.plugin.id",
            "gitlab-trackrd",
        ] {
            m.imports[0].service = service.into();
            assert!(manifest(&m).is_err());
            m.imports[0] = recipe.clone();
            m.imports[0].lookup.as_mut().unwrap().service = service.into();
            assert!(manifest(&m).is_err());
            m.imports[0] = recipe.clone();
        }
        m.imports[0].account = "user@example.test".into();
        assert!(manifest(&m).is_err());
        m.imports[0].lookup = None;
        manifest(&m).unwrap();
        m.imports[0].account.clear();
        manifest(&m).unwrap();
        for (account, value) in [
            ("", "password"),
            ("userid", "token"),
            ("password", "userid"),
            ("userid", "userid"),
        ] {
            m.imports[0].account_field = account.into();
            m.imports[0].value_field = value.into();
            assert!(manifest(&m).is_err());
        }
        m.imports = vec![recipe.clone(), recipe];
        assert!(manifest(&m).is_err());
    }
}
