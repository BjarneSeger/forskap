//! Discover enabled plugins and build just the requested command tree.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::IsTerminal;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use clap::{Arg, ArgAction, ArgMatches, Args, Command, FromArgMatches};
use forskap_api::admin::{self, VarlinkClient, VarlinkClientInterface};
use forskap_api::plugin::{self, ArgumentKind, Manifest};
use forskap_api::{PluginInvokeOptions, VarlinkClientInterface as _};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::cli::{OutputArgs, OutputFormat};
use crate::friendly::{self, friendly};
use crate::{client, complete, output, pick, widgets};

#[derive(Deserialize, Serialize)]
pub struct Summary {
    pub name: String,
    pub version: String,
    pub about: String,
    pub enabled: bool,
}

#[derive(Deserialize, Serialize)]
pub struct Descriptor {
    pub descriptor: Manifest,
    pub revision: String,
}

pub async fn list(admin: &VarlinkClient) -> Result<Vec<Summary>> {
    let reply = admin
        .list_plugins()
        .call()
        .await
        .map_err(|e| friendly("ListPlugins", e))?;
    reply
        .plugins
        .into_iter()
        .map(|row| Ok(serde_json::from_value(row)?))
        .collect()
}

pub async fn describe(admin: &VarlinkClient, name: &str) -> Result<Descriptor> {
    let reply = admin
        .describe_plugin(name.into())
        .call()
        .await
        .map_err(|e| friendly("DescribePlugin", e))?;
    let descriptor: Manifest = serde_json::from_value(reply.descriptor)?;
    ensure!(
        descriptor.name == name && descriptor.protocol == "v0",
        "unexpected descriptor for {name}"
    );
    Ok(Descriptor {
        descriptor,
        revision: reply.revision,
    })
}

pub async fn status(admin: &VarlinkClient, name: &str) -> Result<plugin::Status> {
    let reply = manage(admin, "status", name, json!({})).await?;
    serde_json::from_value(reply).context("invalid plugin status")
}

pub async fn queue(admin: &VarlinkClient, name: &str) -> Result<plugin::QueueStatus> {
    let reply = admin
        .manage_plugin("queue".into(), name.into(), json!({}))
        .call()
        .await;
    // Older daemons lack ManagePlugin or treat the empty name as an unknown plugin.
    if name.is_empty()
        && let Err(e) = &reply
        && (friendly::is_method_not_found(e)
            || matches!(e.kind(),
            admin::ErrorKind::PluginError(Some(args)) if args.code == admin::PluginErrorCode::unknown_plugin))
    {
        return Ok(plugin::QueueStatus::default());
    }
    let reply = reply.map_err(|e| friendly("ManagePlugin (queue)", e))?;
    serde_json::from_value(reply.result).context("invalid plugin queue")
}

pub async fn manage(
    admin: &VarlinkClient,
    action: &str,
    name: &str,
    options: Value,
) -> Result<Value> {
    let reply = admin
        .manage_plugin(action.into(), name.into(), options)
        .call()
        .await
        .map_err(|e| friendly(&format!("ManagePlugin ({action})"), e))?;
    Ok(reply.result)
}

pub async fn discover(
    mut root: Command,
    words: &[OsString],
) -> Result<(Command, Option<Descriptor>)> {
    // Parse only root options. Let clap keep the tail opaque until the
    // daemon supplies the selected plugin's argument definitions.
    let probe = Command::new(root.get_name().to_owned())
        .args(root.get_arguments().cloned())
        .disable_help_subcommand(true)
        .subcommand(Command::new("help").allow_external_subcommands(true))
        .allow_external_subcommands(true)
        .try_get_matches_from(words);
    let target = match &probe {
        Ok(m) => m.subcommand_matches("help").unwrap_or(m).subcommand_name(),
        Err(e) if e.kind() == clap::error::ErrorKind::DisplayHelp => None,
        Err(_) => return Ok((root, None)),
    };
    if target.is_some_and(|name| root.find_subcommand(name).is_some()) {
        return Ok((root, None));
    }
    let api = client::connect_default().await?;
    let enabled = api
        .list_plugins()
        .call()
        .await
        .map_err(|e| friendly("ListPlugins", e))?;
    let mut selected = None;
    for plugin in enabled.plugins {
        if plugin.name == "help" || root.find_subcommand(&plugin.name).is_some() {
            continue;
        }
        let mut group = Command::new(plugin.name.clone()).about(plugin.about);
        if target == Some(&plugin.name) {
            let reply = api
                .describe_plugin(plugin.name.clone())
                .call()
                .await
                .map_err(|e| friendly("DescribePlugin", e))?;
            ensure!(
                reply.descriptor.name == plugin.name,
                "unexpected descriptor for {}",
                plugin.name
            );
            // The public fields are a subset of the manifest used by the shared argument validator.
            let descriptor: Manifest =
                serde_json::from_value(serde_json::to_value(reply.descriptor)?)?;
            group = tree(&descriptor)?;
            selected = Some(Descriptor {
                descriptor,
                revision: reply.revision,
            });
        }
        root = root.subcommand(group);
    }
    Ok((root, selected))
}

fn tree(plugin: &Manifest) -> Result<Command> {
    let group = Command::new(plugin.name.clone()).about(plugin.about.clone());
    let group = OutputArgs::augment_args(group).mut_arg("output", |arg| arg.global(true));
    branch(group, &plugin.name, plugin.commands.iter().collect(), 0)
}

fn branch(
    mut group: Command,
    plugin: &str,
    commands: Vec<&plugin::Command>,
    depth: usize,
) -> Result<Command> {
    let mut children = BTreeMap::<_, Vec<_>>::new();
    for cmd in commands {
        let name = cmd
            .path
            .get(depth)
            .context("duplicate or overlapping plugin commands")?;
        ensure!(
            !name.is_empty() && name != "help",
            "invalid plugin command {name}"
        );
        children.entry(name).or_default().push(cmd);
    }
    for (name, commands) in children {
        let sub = Command::new(name.clone());
        let sub = match commands.as_slice() {
            [cmd] if cmd.path.len() == depth + 1 => leaf(sub, plugin, cmd)?,
            _ => branch(sub, plugin, commands, depth + 1)?,
        };
        group = group.subcommand(sub);
    }
    Ok(group.subcommand_required(true).arg_required_else_help(true))
}

fn offline_help(cmd: &plugin::Command) -> Option<&'static str> {
    match &cmd.action {
        Some(action) if action.queue => {
            Some("Queue this action for later execution without contacting the service.")
        }
        None if !cmd.inputs.is_empty() => Some("Require complete coverage in the daemon cache."),
        _ => None,
    }
}

fn leaf(mut cmd: Command, plugin: &str, spec: &plugin::Command) -> Result<Command> {
    spec.validate_argument_schema()?;
    for a in &spec.arguments {
        let arg = Arg::new(a.name.clone())
            .help(a.help.clone())
            .required(a.required);
        let mut arg = match a.kind() {
            ArgumentKind::Flag => arg.long(a.long.clone()).action(ArgAction::SetTrue),
            ArgumentKind::Option => arg.long(a.long.clone()).value_name(a.value.clone()),
            ArgumentKind::Positional => arg.value_name(a.value.clone()),
        };
        if let Some(value) = &a.default {
            arg = arg.default_value(value.clone());
        }
        if !a.conflicts.is_empty() {
            arg = arg.conflicts_with(a.conflicts.clone());
        }
        cmd = cmd.arg(complete::plugin_argument(arg, plugin, a));
    }
    if let Some(help) = offline_help(spec) {
        let offline = Arg::new("offline")
            .long("offline")
            .action(ArgAction::SetTrue)
            .help(help);
        cmd = cmd.arg(if spec.inputs.is_empty() {
            offline
        } else {
            offline.conflicts_with("refresh")
        });
    }
    if !spec.inputs.is_empty() {
        cmd = cmd.arg(
            Arg::new("refresh")
                .long("refresh")
                .action(ArgAction::SetTrue)
                .help("Refresh the requested data and report any failure."),
        );
    }
    Ok(cmd.about(spec.about.clone()))
}

// The plugin defines the argument names and types at runtime.
fn arguments(cmd: &plugin::Command, matches: &ArgMatches) -> Value {
    Value::Object(
        cmd.arguments
            .iter()
            .filter_map(|arg| {
                let value = match arg.kind() {
                    ArgumentKind::Flag => Value::Bool(matches.get_flag(&arg.name)),
                    ArgumentKind::Option | ArgumentKind::Positional => {
                        Value::String(matches.get_one::<String>(&arg.name)?.clone())
                    }
                };
                Some((arg.name.clone(), value))
            })
            .collect(),
    )
}

pub async fn run(plugin: Descriptor, root: &ArgMatches) -> Result<()> {
    let name = plugin.descriptor.name;
    let mut args = root.subcommand_matches(&name).context("missing plugin")?;
    let mut path = Vec::new();
    while let Some((part, next)) = args.subcommand() {
        path.push(part.to_owned());
        args = next;
    }
    let cmd = plugin
        .descriptor
        .commands
        .iter()
        .find(|c| c.path == path)
        .context("unknown plugin command")?;
    let format = OutputArgs::from_arg_matches(args)?.output;
    let offline = offline_help(cmd).is_some() && args.get_flag("offline");
    let refresh = !cmd.inputs.is_empty() && args.get_flag("refresh");
    let arguments = arguments(cmd, args);
    let api = client::connect_default().await?;
    let invoke = |refresh| {
        let options = PluginInvokeOptions {
            revision: Some(plugin.revision.clone()),
            offline: Some(offline),
            refresh: Some(refresh),
        };
        api.invoke_plugin(name.clone(), path.clone(), arguments.clone(), Some(options))
    };
    let mut reply = invoke(refresh).call().await;
    if cmd.action.is_none()
        && !offline
        && !refresh
        && !cmd.inputs.is_empty()
        && matches!(format, OutputFormat::Text)
        && pick::interactive()
        && std::io::stdout().is_terminal()
        && missing(&reply)
    {
        let choices = vec![
            pick::Labeled {
                label: "Wait for background sync (up to 30 seconds)".into(),
                value: false,
            },
            pick::Labeled {
                label: "Refresh this request once".into(),
                value: true,
            },
        ];
        let fetch =
            pick::select("Cache coverage is incomplete.", choices)?.ok_or(pick::Cancelled)?;
        if fetch {
            reply = invoke(true).call().await;
        } else {
            tokio::time::timeout(Duration::from_secs(30), async {
                while missing(&reply) {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    reply = invoke(false).call().await;
                }
            })
            .await
            .context("still waiting for coverage, check `forskap sync jobs` or use --refresh")?;
        }
    }
    let reply = reply.map_err(|e| friendly("InvokePlugin", e))?;
    let valid = match (&reply.result, &reply.queued) {
        (Some(result), None) => result.is_object(),
        (None, Some(receipt)) => {
            !receipt.id.is_empty() && cmd.action.as_ref().is_some_and(|a| a.queue)
        }
        _ => false,
    };
    anyhow::ensure!(
        valid,
        "invalid plugin reply, expected a result or queue receipt"
    );
    for warning in &reply.warnings {
        eprintln!("warning: {}", warning.escape_debug());
    }
    output::emit(format, &reply, |reply| {
        if let Some(receipt) = &reply.queued {
            return outln!(
                "Queued action {} (see `forskap queue list`)",
                receipt.id.escape_debug()
            );
        }
        widgets::render(
            &cmd.widgets,
            reply.result.as_ref().context("missing plugin result")?,
        )
    })
}

fn missing<T>(reply: &Result<T, forskap_api::Error>) -> bool {
    matches!(
        reply.as_ref().err().map(|e| e.kind()),
        Some(forskap_api::ErrorKind::PluginError(Some(args)))
            if args.code == forskap_api::PluginErrorCode::missing_coverage
    )
}
