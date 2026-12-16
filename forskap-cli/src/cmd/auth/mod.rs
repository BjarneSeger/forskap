//! `forskap auth` — GitLab and plugin credentials.

mod login;
mod logout;
pub mod status;

use anyhow::Result;

use crate::cli::AuthCommand;

pub async fn run(command: AuthCommand) -> Result<()> {
    match command {
        AuthCommand::Login {
            plugin: Some(name),
            credentials_stdin,
            from,
            ..
        } => super::plugin::login(name, credentials_stdin, from).await,
        AuthCommand::Login { host, .. } => login::run(host).await,
        AuthCommand::Logout { plugin: Some(name) } => super::plugin::logout(name).await,
        AuthCommand::Logout { plugin: None } => logout::run().await,
        AuthCommand::Status { output } => status::run(output.output).await,
    }
}
