//! `forskap` — client for the [`forskapd`] varlink daemon.
//!
//! See the modules under [`cmd`], which mirror the command tree. The binary is
//! deliberately thin: all GitLab access goes through the daemon over a unix
//! socket, so `forskap` only handles argument parsing, local state (last-prompt
//! timestamp, last-used issue) and the interactive UI.
//!
//! [`forskapd`]: ../../forskapd/README.md

// A closed stdout must not panic: print with `out!` / `outln!`.
#![warn(clippy::print_stdout)]

use std::ffi::OsStr;
use std::io::IsTerminal;
use std::path::Path;
use std::process::ExitCode;

use anyhow::Result;
use clap::FromArgMatches;

// First, so the modules below see `out!` / `outln!`.
#[macro_use]
mod output;

/// Clap-derived command-line surface.
///
/// GitLab terminology note: every issue/MR has both a global `id` and a
/// per-project `iid` (the `#42` / `!7` shown in the UI). The varlink API needs
/// `project_id`, `iid`, and the kind to address one; users almost always know
/// the `iid` but rarely the project, so `forskap issue` / `forskap mr` take the `iid`
/// positionally and resolve the project lazily (see [`cmd::project`]).
mod cli;
#[cfg(test)]
mod cli_tests;
mod client;
mod cmd;
mod complete;
mod config;
mod editor;
mod friendly;
mod item;
mod migrate;
mod pick;
mod provider;
mod refspec;
mod state;
mod style;
mod watch;
mod widgets;

use cli::{Cli, Command, IssueCommand};
use refspec::RefKind;

/// Single-thread tokio flavour: each invocation does at most a few varlink
/// round-trips plus stdin/stdout work, so a multi-thread runtime would just add
/// startup overhead to the hot `forskap tick` path (fires on every shell prompt).
///
/// Built by hand rather than by `#[tokio::main]` because a shell completion
/// request is answered first: its completers are synchronous and bring their
/// own runtime, which can't be started from inside this one.
fn main() -> ExitCode {
    complete::run();
    let outcome = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(anyhow::Error::from)
        .and_then(|runtime| runtime.block_on(run()));
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        // `forskap issue list | head`: the reader has what it wanted.
        Err(e) if e.is::<output::StdoutClosed>() => ExitCode::SUCCESS,
        // The picker already showed the dismissal; exit like a Ctrl-C.
        Err(e) if e.is::<pick::Cancelled>() => ExitCode::from(130),
        // `forskap status` printed what is wrong already.
        Err(e) if e.is::<cmd::status::Unhealthy>() => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("Error: {e:?}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<()> {
    migrate::run();
    let words: Vec<_> = std::env::args_os().collect();
    let discovery = provider::discover(cli::command(), &words);
    let (tree, plugin) = tokio::time::timeout(std::time::Duration::from_secs(2), discovery)
        .await
        .unwrap_or_else(|_| Err(anyhow::anyhow!("daemon timed out")))
        .unwrap_or_else(|e| {
            eprintln!("warning: plugin discovery failed: {e:#}");
            (cli::command(), None)
        });
    let matches = tree.get_matches_from(words);
    if let Some(plugin) = plugin {
        style::init(*matches.get_one::<cli::ColorChoice>("color").unwrap());
        note_old_name();
        return provider::run(plugin, &matches).await;
    }
    let Cli { color, command } = Cli::from_arg_matches(&matches)?;
    style::init(color);
    if !matches!(command, Command::Tick { .. } | Command::Prompt) {
        note_old_name();
    }
    match command {
        Command::Issue { command } => match command {
            IssueCommand::Item(command) => cmd::item::run(RefKind::Issue, command).await,
            IssueCommand::Create(args) => cmd::item::create::run(args).await,
        },
        Command::Mr { command } => cmd::item::run(RefKind::Mr, command).await,
        Command::Epic { command } => cmd::epic::run(command).await,
        Command::Search {
            query,
            kinds,
            limit,
            project,
            groups,
            output,
        } => cmd::search::run(query, kinds, limit, project, groups, output.output).await,
        Command::Activity { window, output } => {
            cmd::activity::run(window.days, output.output).await
        }
        Command::Time { command } => cmd::time::run(command).await,
        Command::Plugin { command } => cmd::plugin::run(command).await,
        Command::Auth { command } => cmd::auth::run(command).await,
        Command::Sync { command } => cmd::sync::run(command).await,
        Command::Queue { command } => cmd::queue::run(command).await,
        Command::Status { output, watch } => cmd::status::run(output.output, watch).await,
        Command::Config { command } => cmd::config::run(command),
        #[cfg(target_os = "linux")]
        Command::Integration { command } => cmd::integration::run(command).await,
        Command::Tick { mode } => cmd::time::tick::run(mode).await,
        Command::Prompt => cmd::time::prompt::run().await,
    }
}

/// Tell interactive users of the packaged `tt` symlink about the new name.
fn note_old_name() {
    let as_tt = std::env::args_os()
        .next()
        .is_some_and(|arg0| Path::new(&arg0).file_name() == Some(OsStr::new("tt")));
    if as_tt && std::io::stderr().is_terminal() {
        eprintln!("note: `tt` is now called `forskap`; the old name will be removed");
    }
}
