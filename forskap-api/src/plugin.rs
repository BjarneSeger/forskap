//! Experimental v0 source descriptors shared by the daemon and CLI.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Host-defined fields shared by the daemon and CLI, independent of plugin schemas.
#[derive(Debug, Deserialize, Serialize)]
pub struct Status {
    pub plugins: Vec<PluginStatus>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct PluginStatus {
    pub name: String,
    pub enabled: bool,
    pub account: Option<String>,
    pub jobs: Vec<JobStatus>,
    pub error: Option<String>,
    pub error_code: Option<crate::admin::PluginErrorCode>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct JobStatus {
    pub job: String,
    pub parent: Option<BTreeMap<String, Value>>,
    pub status: JobPhase,
    pub interval_secs: u64,
    pub last_success: u64,
    pub last_full: u64,
    pub due_at: u64,
    pub failures: u32,
    pub retry_at: u64,
    pub error: Option<String>,
    pub error_code: Option<crate::admin::PluginErrorCode>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum JobPhase {
    BackingOff,
    Due,
    Waiting,
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct InvokeOptions {
    pub revision: Option<String>,
    pub offline: bool,
    pub refresh: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Manifest {
    pub protocol: String,
    pub name: String,
    pub version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compatibility: Option<Compatibility>,
    pub about: String,
    pub origins: Vec<String>,
    pub credentials: Vec<Credential>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub identity: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub imports: Vec<CredentialImport>,
    pub authenticate: String,
    pub resources: Vec<Resource>,
    pub jobs: Vec<Job>,
    pub commands: Vec<Command>,
    pub settings: BTreeMap<String, Setting>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Compatibility {
    pub cache: u32,
    pub queue: u32,
    pub login: u32,
}

/// State that cannot be reused after a plugin replacement.
#[derive(Debug, Deserialize, Serialize)]
pub struct Upgrade {
    pub from: Option<String>,
    pub account: Option<String>,
    pub linked: bool,
    pub login: bool,
    pub cache: bool,
    pub queue: bool,
    pub actions: Vec<QueuedAction>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Credential {
    pub name: String,
    pub help: String,
    pub secret: bool,
    pub stored: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CredentialImport {
    pub name: String,
    pub service: String,
    /// Empty prompts for an account, optionally via a separate lookup.
    #[serde(default)]
    pub account: String,
    pub lookup: Option<KeyringEntry>,
    #[serde(default)]
    pub account_field: String,
    pub value_field: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct KeyringEntry {
    pub service: String,
    pub account: String,
}

pub fn valid_import_account(s: &str) -> bool {
    s.len() <= 256
        && s.starts_with(|c: char| c.is_ascii_alphanumeric())
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.@+".contains(&c))
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Setting {
    pub help: String,
    pub default: Value,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Resource {
    pub name: String,
    pub keys: Vec<String>,
    pub fields: BTreeMap<String, String>,
    pub version: u32,
    pub search: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Job {
    pub name: String,
    pub handler: String,
    pub interval_secs: u64,
    pub stale_after_secs: u64,
    pub retention_secs: u64,
    pub full_interval_secs: u64,
    pub window_days: u32,
    pub recent_days: u32,
    pub history_interval_secs: u64,
    pub max_days: u32,
    pub foreach: String,
    pub outputs: Vec<Output>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Output {
    pub resource: String,
    pub mode: String,
    pub date_field: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Action {
    pub prepare: String,
    pub execute: String,
    pub version: u32,
    pub queue: bool,
    pub idempotent: bool,
    pub refresh: Vec<String>,
    pub upsert: Vec<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum ActionState {
    Pending,
    Failed,
    Suspended,
    Uncertain,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct QueuedAction {
    pub id: String,
    pub plugin: String,
    pub command: Vec<String>,
    pub submitted_at: String,
    pub state: ActionState,
    pub attempts: u32,
    pub error: Option<String>,
}

#[derive(Debug, Default, Deserialize, Serialize)]
pub struct QueueStatus {
    pub items: Vec<QueuedAction>,
}

fn initial_version() -> u32 {
    1
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Command {
    #[serde(default = "initial_version")]
    pub schema_version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<Action>,
    pub path: Vec<String>,
    pub about: String,
    pub arguments: Vec<Argument>,
    pub handler: String,
    pub inputs: Vec<Input>,
    pub range_arg: String,
    pub account_arg: Option<String>,
    pub widgets: Vec<Widget>,
    pub result: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Argument {
    pub name: String,
    pub long: String,
    pub help: String,
    pub value: String,
    pub default: Option<String>,
    pub required: bool,
    pub conflicts: String,
    pub suggestions: Vec<String>,
    pub completion: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ArgumentKind {
    Positional,
    Option,
    Flag,
}

impl Argument {
    pub fn kind(&self) -> ArgumentKind {
        if self.long.is_empty() {
            ArgumentKind::Positional
        } else if self.value.is_empty() {
            ArgumentKind::Flag
        } else {
            ArgumentKind::Option
        }
    }
}

pub fn identifier(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_alphanumeric())
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum ValidationError {
    #[error("invalid, reserved or duplicate argument {0}")]
    InvalidArgumentName(String),
    #[error("invalid positional argument {0}")]
    InvalidPositionalArgument(String),
    #[error("invalid, reserved or duplicate option --{0}")]
    InvalidOptionName(String),
    #[error("invalid conflict for {0}")]
    InvalidConflict(String),
    #[error("widget label too long")]
    LabelTooLong,
    #[error("invalid widget label escape")]
    InvalidLabelEscape,
    #[error("unclosed widget placeholder")]
    UnclosedPlaceholder,
    #[error("unknown widget filter")]
    UnknownFilter,
    #[error("invalid widget placeholder")]
    InvalidPlaceholder,
    #[error("unknown widget placeholder")]
    UnknownPlaceholder,
}

impl Command {
    /// Check the descriptor before either the daemon or clap consumes it.
    pub fn validate_argument_schema(&self) -> Result<BTreeSet<&str>, ValidationError> {
        const RESERVED: &[&str] = &["color", "help", "output", "offline", "refresh"];
        let mut names = BTreeSet::new();
        let mut longs = BTreeSet::new();
        let mut optional = false;
        for arg in &self.arguments {
            if !identifier(&arg.name)
                || RESERVED.contains(&arg.name.as_str())
                || !names.insert(arg.name.as_str())
            {
                return Err(ValidationError::InvalidArgumentName(arg.name.clone()));
            }
            if arg.kind() == ArgumentKind::Positional {
                if arg.value.is_empty() || (optional && arg.required) {
                    return Err(ValidationError::InvalidPositionalArgument(arg.name.clone()));
                }
                optional = !arg.required;
            } else if !identifier(&arg.long)
                || RESERVED.contains(&arg.long.as_str())
                || !longs.insert(&arg.long)
            {
                return Err(ValidationError::InvalidOptionName(arg.long.clone()));
            }
        }
        for arg in &self.arguments {
            if !arg.conflicts.is_empty()
                && (arg.conflicts == arg.name || !names.contains(arg.conflicts.as_str()))
            {
                return Err(ValidationError::InvalidConflict(arg.name.clone()));
            }
        }
        Ok(names)
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Input {
    pub name: String,
    pub resource: String,
    pub single: bool,
    pub field: String,
    pub filters: Vec<Filter>,
    pub order_by: String,
    pub descending: bool,
    pub limit: u32,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Filter {
    pub field: String,
    pub op: String,
    pub value: Value,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Widget {
    pub kind: String,
    pub label: String,
    pub field: String,
    pub format: String,
    pub columns: Vec<Column>,
    pub children: Vec<Widget>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Column {
    pub label: String,
    pub field: String,
    pub format: String,
}

pub const MAX_LABEL_BYTES: usize = 4096;

/// Restrict both manifest validation and rendering to v0 field substitutions.
/// Full template expressions, calls and control flow are outside the contract.
pub fn validate_label(
    label: &str,
    has_field: impl Fn(&str) -> bool,
) -> Result<(), ValidationError> {
    if label.len() > MAX_LABEL_BYTES {
        return Err(ValidationError::LabelTooLong);
    }
    if label.contains('{') && label.ends_with('\\') {
        return Err(ValidationError::InvalidLabelEscape);
    }
    for part in label.split('{').skip(1) {
        let (expr, _) = part
            .split_once('}')
            .ok_or(ValidationError::UnclosedPlaceholder)?;
        let path = match expr.split_once('|') {
            Some((path, filter)) if matches!(filter.trim(), "count" | "unescaped") => path,
            Some(_) => return Err(ValidationError::UnknownFilter),
            None => expr,
        };
        let mut fields = path.trim().split('.');
        let root = fields.next().unwrap_or_default();
        for name in std::iter::once(root).chain(fields) {
            if !name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
            {
                return Err(ValidationError::InvalidPlaceholder);
            }
        }
        if !has_field(root) {
            return Err(ValidationError::UnknownPlaceholder);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ValidationError::*;

    fn flag(name: &str, long: &str) -> Argument {
        Argument {
            name: name.into(),
            long: long.into(),
            ..Default::default()
        }
    }

    #[test]
    fn argument_names_and_options_are_validated_separately() {
        for (arg, expected) in [
            (
                flag("bad name", "other"),
                InvalidArgumentName("bad name".into()),
            ),
            (flag("help", "other"), InvalidArgumentName("help".into())),
            (flag("all", "other"), InvalidArgumentName("all".into())),
            (flag("other", "-bad"), InvalidOptionName("-bad".into())),
            (
                flag("other", "offline"),
                InvalidOptionName("offline".into()),
            ),
            (
                flag("other", "show-all"),
                InvalidOptionName("show-all".into()),
            ),
        ] {
            let cmd = Command {
                arguments: vec![flag("all", "show-all"), arg],
                ..Default::default()
            };
            assert_eq!(cmd.validate_argument_schema(), Err(expected));
        }
    }

    #[test]
    fn positionals_need_values_and_required_ones_must_come_first() {
        let mut cmd = Command {
            arguments: vec![Argument {
                name: "query".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert_eq!(
            cmd.validate_argument_schema(),
            Err(InvalidPositionalArgument("query".into()))
        );
        cmd.arguments[0].value = "QUERY".into();
        cmd.arguments.push(Argument {
            name: "project".into(),
            value: "PROJECT".into(),
            required: true,
            ..Default::default()
        });
        assert_eq!(
            cmd.validate_argument_schema(),
            Err(InvalidPositionalArgument("project".into()))
        );
        cmd.arguments.reverse();
        assert_eq!(
            cmd.validate_argument_schema(),
            Ok(BTreeSet::from(["project", "query"]))
        );
    }

    #[test]
    fn conflicts_must_reference_another_argument_by_name() {
        let mut cmd = Command {
            arguments: vec![flag("all", "show-all"), flag("mine", "only-mine")],
            ..Default::default()
        };
        for target in ["all", "only-mine"] {
            cmd.arguments[0].conflicts = target.into();
            assert_eq!(
                cmd.validate_argument_schema(),
                Err(InvalidConflict("all".into()))
            );
        }
        cmd.arguments[0].conflicts = "mine".into();
        assert_eq!(
            cmd.validate_argument_schema(),
            Ok(BTreeSet::from(["all", "mine"]))
        );
    }

    #[test]
    fn labels_check_root_fields_and_filters() {
        let validate = |label: &str| validate_label(label, |name| name == "rows");
        assert_eq!(validate("{rows | count} {rows.title | unescaped}"), Ok(()));
        for (label, expected) in [
            ("{rows}\\", InvalidLabelEscape),
            ("{rows", UnclosedPlaceholder),
            ("{rows | sort}", UnknownFilter),
            ("{rows.0}", InvalidPlaceholder),
            ("{missing.title}", UnknownPlaceholder),
        ] {
            assert_eq!(validate(label), Err(expected), "{label}");
        }
    }

    #[test]
    fn label_limit_counts_bytes() {
        let mut label = "é".repeat(MAX_LABEL_BYTES / 2);
        assert_eq!(validate_label(&label, |_| false), Ok(()));
        label.push('!');
        assert_eq!(validate_label(&label, |_| false), Err(LabelTooLong));
    }
}
