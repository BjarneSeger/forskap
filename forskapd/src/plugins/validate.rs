use forskap_api::plugin::{ArgumentKind, Command};
use serde_json::Value;

use super::error::{Error, Result};

pub fn arguments(
    cmd: &Command,
    value: &mut Value,
    options: &forskap_api::plugin::InvokeOptions,
) -> Result<()> {
    if options.offline && options.refresh {
        return Err(Error::InvalidArguments(
            "offline and refresh conflict".into(),
        ));
    }
    if options.offline && cmd.action.as_ref().is_some_and(|a| !a.queue) {
        return Err(Error::InvalidArguments("action cannot be queued".into()));
    }
    if cmd.inputs.is_empty() && ((cmd.action.is_none() && options.offline) || options.refresh) {
        return Err(Error::InvalidArguments(
            "command has no cached inputs".into(),
        ));
    }
    let args = value
        .as_object_mut()
        .ok_or_else(|| Error::InvalidArguments("expected argument object".into()))?;
    for key in args.keys() {
        if !cmd.arguments.iter().any(|a| a.name == *key) {
            return Err(Error::InvalidArguments(format!("unknown argument {key}")));
        }
    }
    for a in &cmd.arguments {
        if let Some(v) = args.get(&a.name) {
            let valid = match a.kind() {
                ArgumentKind::Flag => v.is_boolean(),
                ArgumentKind::Option | ArgumentKind::Positional => v.is_string(),
            };
            if !valid {
                return Err(Error::InvalidArguments(format!(
                    "invalid argument {}",
                    a.name
                )));
            }
        } else if a.kind() == ArgumentKind::Flag && (!a.required || a.default.is_some()) {
            args.insert(
                a.name.clone(),
                Value::Bool(a.default.as_deref() == Some("true")),
            );
        } else if let Some(d) = &a.default {
            args.insert(a.name.clone(), Value::String(d.clone()));
        } else if a.required {
            return Err(Error::InvalidArguments(format!(
                "missing argument {}",
                a.name
            )));
        }
    }
    let set = |name: &str| args.get(name).is_some_and(|v| v != false);
    for a in &cmd.arguments {
        if set(&a.name) && set(&a.conflicts) {
            return Err(Error::InvalidArguments(format!(
                "{} conflicts with {}",
                a.name, a.conflicts
            )));
        }
    }
    Ok(())
}
