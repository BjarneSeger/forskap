//! Local artifacts, installation and plugin-scoped credentials.

mod artifact;
mod import;

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use forskap_api::admin::VarlinkClient;
use forskap_api::plugin::{Manifest, Upgrade};
use inquire::{Confirm, Password, Text};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::cli::{PluginChange, PluginCommand, QueuePolicy, RemovalOptions};
use crate::provider::{self, manage};
use crate::{client, output, pick};

pub async fn run(command: PluginCommand) -> Result<()> {
    use PluginCommand::*;
    match command {
        Build { package, output } => artifact::build(&package, output).await,
        Package {
            module,
            manifest,
            output,
        } => artifact::package(&module, &manifest, output),
        Install { file, yes } => install(&client::connect_admin().await?, &file, yes).await,
        List { output } => {
            let plugins = provider::list(&client::connect_admin().await?).await?;
            output::emit(output.output, &plugins, |plugins| {
                for p in plugins {
                    let state = if p.enabled { "enabled" } else { "disabled" };
                    outln!("{}  {}  {state}  {}", p.name, p.version, p.about)?;
                }
                Ok(())
            })
        }
        Inspect { plugin, output } => {
            let path = Path::new(&plugin);
            let d = if path.is_file() || plugin.ends_with(".wasm") || path.components().count() > 1
            {
                artifact::inspect(path)?
            } else {
                provider::describe(&client::connect_admin().await?, &plugin).await?
            };
            output::emit(output.output, &d, |d| {
                outln!("{}", serde_json::to_string_pretty(d)?)
            })
        }
        Enable { plugin } => toggle("enable", &plugin).await,
        Disable { plugin } => toggle("disable", &plugin).await,
        Update(args) => distribution("update", args).await,
        Rollback(args) => distribution("rollback", args).await,
        Remove {
            plugin,
            yes,
            options,
        } => remove(&plugin, yes, options).await,
    }
}

#[derive(Debug, thiserror::Error)]
enum PluginError {
    #[error("outstanding actions require --queue keep or --queue discard with --yes")]
    QueuePolicyRequired,
    #[error("expected a JSON object containing exactly the declared login fields as strings")]
    InvalidCredentials,
}

#[derive(Deserialize)]
struct Preview {
    descriptor: Manifest,
    previous: Option<Manifest>,
    revision: String,
    source: String,
    warnings: Vec<String>,
    approval: String,
    upgrade: Option<Upgrade>,
    retained_account: Option<String>,
}

async fn distribution(action: &str, args: PluginChange) -> Result<()> {
    let admin = client::connect_admin().await?;
    let name = &args.plugin;
    let candidate: Preview = serde_json::from_value(manage(&admin, action, name, json!({})).await?)
        .context("invalid plugin preview")?;
    ensure!(
        candidate.descriptor.name == *name,
        "unexpected candidate for {name}"
    );
    let options = candidate.approve(action, args.yes)?;
    change(&admin, action, name, options).await
}

impl Preview {
    fn approve(&self, action: &str, yes: bool) -> Result<Value> {
        let name = &self.descriptor.name;
        eprintln!("Source: {}", self.source.escape_debug());
        for warning in &self.warnings {
            eprintln!("warning: {}", warning.escape_debug());
        }
        if let Some(previous) = &self.previous {
            eprintln!("Current grants");
            grants(previous);
        }
        eprintln!("Requested grants ({})", self.revision.escape_debug());
        grants(&self.descriptor);
        let mut options =
            json!({"approve":true, "revision":self.revision, "approval":self.approval});
        if let Some(account) = &self.retained_account
            && !self.upgrade.as_ref().is_some_and(|u| u.login)
        {
            eprintln!("Reusing retained login for {}", account.escape_debug());
        }
        if let Some(u) = &self.upgrade {
            eprintln!(
                "Compatibility change from {}",
                u.from.as_deref().unwrap_or("an unknown version")
            );
            if let Some(account) = &u.account {
                eprintln!("Current account: {}", account.escape_debug());
            }
            if u.login {
                eprintln!("The current login will be disconnected. Log in again if required.");
                if u.linked {
                    eprintln!("The standalone link will be removed. Its saved login will remain.");
                }
            }
            if u.cache {
                eprintln!(
                    "The plugin will start with an empty cache. Old data is kept separately by default."
                );
            }
            if !u.actions.is_empty() {
                eprintln!("Outstanding actions will stay suspended by default.");
                for item in &u.actions {
                    eprintln!("{}", super::queue::action_line(item));
                }
            }
            if !yes {
                if u.cache && ask("Delete all cached data for this plugin?")? {
                    options["purge"] = true.into();
                }
                if !u.actions.is_empty()
                    && ask("Discard all listed actions, including uncertain writes?")?
                {
                    options["discard"] = true.into();
                }
            }
        }
        if !yes {
            let prompt = match action {
                "install" if self.previous.is_none() && self.upgrade.is_none() => {
                    format!("Install {name} with these grants?")
                }
                "install" => format!("Replace {name} with these changes?"),
                _ => format!("Approve {action} of {name} with these changes?"),
            };
            confirm(&prompt)?;
        }
        Ok(options)
    }
}

#[derive(Deserialize)]
struct RemovalInfo {
    configured: bool,
    #[serde(default)]
    shared: bool,
    guard: String,
    actions: Vec<forskap_api::plugin::QueuedAction>,
    #[serde(default)]
    private_login: bool,
}

async fn remove(name: &str, yes: bool, mut options: RemovalOptions) -> Result<()> {
    let admin = client::connect_admin().await?;
    let status = provider::status(&admin, name).await?;
    let info: RemovalInfo =
        serde_json::from_value(manage(&admin, "removal_info", name, json!({})).await?)
            .context("invalid plugin removal information")?;
    let actions = info.actions;
    let (lines, _) = super::sync::jobs::plugin_lines(&status, chrono::Utc::now().timestamp());
    for line in lines {
        eprintln!("{line}");
    }
    if info.configured {
        eprintln!(
            "warning: remove {name} from the daemon configuration to prevent automatic reinstallation"
        );
    }
    if info.private_login {
        eprintln!("Deleting credentials also removes the saved private login.");
    }
    if info.shared {
        eprintln!("Deleting this login also logs out the standalone CLI.");
    }
    if !actions.is_empty() {
        eprintln!("Outstanding actions for {name}");
        for action in &actions {
            eprintln!("{}", super::queue::action_line(action));
        }
        if options.queue.is_none() && (yes || !pick::interactive()) {
            return Err(PluginError::QueuePolicyRequired.into());
        }
    }
    if !yes {
        confirm(&format!("Remove {name}?"))?;
        options.purge = options.purge || ask("Delete cached data?")?;
        options.credentials = options.credentials
            || ask(if info.shared {
                "Delete the shared login for both clients?"
            } else {
                "Delete saved credentials?"
            })?;
        if !actions.is_empty() && options.queue.is_none() {
            options.queue = Some(
                if ask("Discard outstanding actions? Choose No to keep them suspended.")? {
                    QueuePolicy::Discard
                } else {
                    QueuePolicy::Keep
                },
            );
        }
    }
    let mut request = serde_json::to_value(options)?;
    request["guard"] = info.guard.into();
    change(&admin, "remove", name, request).await
}

async fn toggle(action: &str, name: &str) -> Result<()> {
    let admin = client::connect_admin().await?;
    change(&admin, action, name, json!({})).await
}

async fn change(admin: &VarlinkClient, action: &str, name: &str, options: Value) -> Result<()> {
    manage(admin, action, name, options).await?;
    outln!("{name}: {action} succeeded")
}

fn encoded(path: &Path) -> Result<String> {
    Ok(STANDARD.encode(artifact::read_module(path)?))
}

fn grants(manifest: &Manifest) {
    eprintln!(
        "{} {} — {}",
        manifest.name,
        manifest.version.escape_debug(),
        manifest.about.escape_debug()
    );
    for origin in &manifest.origins {
        eprintln!("  HTTP access to {}", origin.escape_debug());
    }
    for field in &manifest.credentials {
        let kind = if field.secret { "secret" } else { "credential" };
        let source = if field.stored { "stored " } else { "" };
        eprintln!(
            "  {source}{kind} {} — {}",
            field.name,
            field.help.escape_debug()
        );
    }
}

async fn install(admin: &VarlinkClient, file: &Path, yes: bool) -> Result<()> {
    let artifact = encoded(file)?;
    let reply = manage(admin, "preview", "", json!({"artifact": artifact})).await?;
    let candidate: Preview = serde_json::from_value(reply).context("invalid plugin preview")?;
    let mut options = candidate.approve("install", yes)?;
    options["artifact"] = artifact.into();
    change(admin, "install", &candidate.descriptor.name, options).await
}

fn ask(question: &str) -> Result<bool> {
    ensure!(
        pick::interactive(),
        "approval required, pass --yes to proceed without prompting"
    );
    pick::answered(
        Confirm::new(question).with_default(false).prompt(),
        "confirmation",
    )?
    .ok_or_else(|| pick::Cancelled.into())
}

fn confirm(question: &str) -> Result<()> {
    ensure!(ask(question)?, pick::Cancelled);
    Ok(())
}

pub async fn login(name: String, stdin: bool, from: Option<String>) -> Result<()> {
    if let Some(recipe) = from {
        return import::login(&name, &recipe).await;
    }
    let admin = client::connect_admin().await?;
    let d = provider::describe(&admin, &name).await?;
    let target = import::destination(&admin, &name).await?;
    ensure!(
        !target.guard.is_empty() && target.revision == d.revision,
        "login destination changed"
    );
    if !target.binding.is_empty() {
        eprintln!("This changes the shared login for the standalone CLI and forskapd.");
    }
    let inputs: Vec<_> = d
        .descriptor
        .credentials
        .iter()
        .filter(|field| !field.stored)
        .collect();
    let credentials = if stdin {
        let fields: BTreeMap<String, String> = serde_json::from_reader(std::io::stdin().lock())
            .map_err(|_| PluginError::InvalidCredentials)?;
        if fields.len() != inputs.len()
            || inputs.iter().any(|field| !fields.contains_key(&field.name))
        {
            return Err(PluginError::InvalidCredentials.into());
        }
        fields
    } else {
        ensure!(
            pick::interactive(),
            "use --credentials-stdin for noninteractive login"
        );
        let mut fields = BTreeMap::new();
        for field in inputs {
            let prompt = format!("{} ({})", field.name, field.help.escape_debug());
            let answer = if field.secret {
                Password::new(&prompt).without_confirmation().prompt()
            } else {
                Text::new(&prompt).prompt()
            };
            let value =
                pick::answered(answer, "reading plugin credentials")?.ok_or(pick::Cancelled)?;
            fields.insert(field.name.clone(), value);
        }
        fields
    };
    change(
        &admin,
        "login",
        &name,
        json!({"credentials": credentials,"guard":target.guard}),
    )
    .await
}

pub async fn logout(name: String) -> Result<()> {
    let admin = client::connect_admin().await?;
    let target = import::destination(&admin, &name).await?;
    if !target.binding.is_empty() {
        confirm("Log out both the standalone CLI and forskapd?")?;
    }
    change(&admin, "logout", &name, json!({"guard":target.guard})).await
}
