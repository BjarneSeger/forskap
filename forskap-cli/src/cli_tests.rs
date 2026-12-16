//! The argument tree itself: what parses, and what must not.

use clap::{CommandFactory, Parser};
use clap_complete::ArgValueCompleter;

use crate::cli::{
    Cli, ColorChoice, Command, EpicCommand, IssueCommand, ItemCommand, OutputFormat, QueueCommand,
    RefreshScope, SyncCommand, TickMode, TimeCommand,
};

fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
    Cli::try_parse_from(std::iter::once("forskap").chain(args.iter().copied()))
}

fn ok(args: &[&str]) -> Command {
    match parse(args) {
        Ok(cli) => cli.command,
        Err(e) => panic!("{args:?} should parse: {e}"),
    }
}

#[test]
fn tree_is_well_formed() {
    Cli::command().debug_assert();
}

/// The completers are attached by name outside `cli.rs`: a verb added to
/// `issue`/`mr`/`epic`, or an argument renamed, must not silently lose its
/// completion.
#[test]
fn every_number_and_project_argument_completes() {
    fn check(cmd: &clap::Command, path: &str, seen: &mut usize) {
        for arg in cmd.get_arguments() {
            if ["iid", "reference", "project", "group", "template"].contains(&arg.get_id().as_str())
            {
                assert!(
                    arg.get::<ArgValueCompleter>().is_some(),
                    "`{path}` has no completer for `{}`",
                    arg.get_id()
                );
                *seen += 1;
            }
        }
        for sub in cmd.get_subcommands() {
            check(sub, &format!("{path} {}", sub.get_name()), seen);
        }
    }
    let mut cmd = crate::complete::command();
    cmd.clone().debug_assert();
    cmd.build();
    let mut seen = 0;
    check(&cmd, "forskap", &mut seen);
    // Number and project of five verbs in two groups and of `time log`,
    // number and group of the two epic verbs, project of `search`, project,
    // epic group and template of `issue create`.
    assert_eq!(seen, 2 * 5 * 2 + 2 + 2 * 2 + 1 + 3);

    // Attaching them must not reorder the positionals.
    let log = cmd.find_subcommand("time").unwrap();
    let log = log.find_subcommand("log").unwrap();
    let positionals: Vec<&str> = log.get_positionals().map(|p| p.get_id().as_str()).collect();
    assert_eq!(positionals, ["reference", "duration"]);
    assert_eq!(log.get_positionals().next().unwrap().get_index(), Some(1));
    let create = cmd.find_subcommand("issue").unwrap();
    let create = create.find_subcommand("create").unwrap();
    assert_eq!(create.get_positionals().count(), 1, "the title alone");
}

#[test]
fn issue_and_mr_share_their_verbs() {
    for group in ["issue", "mr"] {
        for verb in ["view", "open", "close", "assign", "unassign"] {
            ok(&[group, verb, "42"]);
            ok(&[group, verb, "42", "-p", "team/api"]);
        }
        ok(&[group, "list", "--group", "a", "--group", "b", "-o", "json"]);
    }
    let Command::Mr {
        command: ItemCommand::Open { target, no_browser },
    } = ok(&["mr", "open", "7", "--project", "12", "--no-browser"])
    else {
        panic!("not `mr open`");
    };
    assert_eq!(target.iid, 7);
    assert_eq!(target.project.project.as_deref(), Some("12"));
    assert!(no_browser);
}

#[test]
fn issue_create_takes_title_words_and_a_project() {
    let Command::Issue {
        command: IssueCommand::Create(args),
    } = ok(&["issue", "create", "Fix", "the", "login", "-p", "team/api"])
    else {
        panic!("not `issue create`");
    };
    assert_eq!(args.title, ["Fix", "the", "login"]);
    assert_eq!(args.project, "team/api");
    assert_eq!(
        (args.description, args.template, args.epic, args.group),
        (None, None, None, None)
    );
    assert!(args.labels.is_empty());
    assert!(!args.no_assign, "assigned unless asked not to");
    assert!(!args.no_edit, "edited on a terminal unless asked not to");

    let Command::Issue {
        command: IssueCommand::Create(args),
    } = ok(&[
        "issue",
        "create",
        "--project",
        "12",
        "--description",
        "It fails.",
        "--label",
        "bug",
        "--label",
        "auth flow",
        "--no-assign",
        "--epic",
        "5",
        "--group",
        "team/backend",
        "-o",
        "json",
        "Fix the login",
    ])
    else {
        panic!("not `issue create`");
    };
    assert_eq!(args.title, ["Fix the login"]);
    assert_eq!(args.project, "12");
    assert_eq!(args.description.as_deref(), Some("It fails."));
    assert_eq!(args.labels, ["bug", "auth flow"]);
    assert!(args.no_assign);
    assert_eq!(args.epic, Some(5));
    assert_eq!(args.group.as_deref(), Some("team/backend"));
    assert!(matches!(args.output.output, OutputFormat::Json));

    // Never guessed: a create in the wrong project can't be taken back.
    assert!(parse(&["issue", "create", "Fix the login"]).is_err());
    assert!(parse(&["issue", "create", "-p", "team/api"]).is_err());
    // A group alone names no epic.
    assert!(parse(&["issue", "create", "x", "-p", "1", "--group", "team"]).is_err());
    for bad in ["0", "&5", "abc"] {
        let args = ["issue", "create", "x", "-p", "1", "--epic", bad];
        assert!(parse(&args).is_err(), "{bad:?}");
    }
}

#[test]
fn issue_create_starts_from_a_template_or_takes_the_text_as_is() {
    let Command::Issue {
        command: IssueCommand::Create(args),
    } = ok(&[
        "issue",
        "create",
        "x",
        "-p",
        "1",
        "--template",
        "Bug",
        "--no-edit",
    ])
    else {
        panic!("not `issue create`");
    };
    assert_eq!(args.template.as_deref(), Some("Bug"));
    assert!(args.no_edit);
    // Text given is final: there is nothing for a template to start.
    let both = [
        "issue",
        "create",
        "x",
        "-p",
        "1",
        "--template",
        "Bug",
        "--description",
        "y",
    ];
    assert!(parse(&both).is_err());
}

#[test]
fn only_issues_are_created() {
    ok(&["issue", "create", "x", "-p", "1"]);
    assert!(parse(&["mr", "create", "x", "-p", "1"]).is_err());
    assert!(parse(&["epic", "create", "x", "-g", "1"]).is_err());
    // The shared verbs are still the issue's too.
    assert!(matches!(
        ok(&["issue", "close", "42"]),
        Command::Issue {
            command: IssueCommand::Item(ItemCommand::Close { .. })
        }
    ));
}

#[test]
fn epics_are_viewed_and_opened_by_group() {
    ok(&["epic", "view", "5", "-o", "json"]);
    ok(&["epic", "open", "5"]);
    let Command::Epic {
        command: EpicCommand::Open { target, no_browser },
    } = ok(&[
        "epic",
        "open",
        "5",
        "--group",
        "team/backend",
        "--no-browser",
    ])
    else {
        panic!("not `epic open`");
    };
    assert_eq!(target.iid, 5);
    assert_eq!(target.group.as_deref(), Some("team/backend"));
    assert!(no_browser);
    ok(&["epic", "view", "5", "-g", "12"]);

    // Epics live in groups, and are read-only here.
    assert!(parse(&["epic", "open", "5", "-p", "team/api"]).is_err());
    for bad in ["0", "&5", "abc"] {
        assert!(parse(&["epic", "view", bad]).is_err(), "{bad:?}");
    }
    for verb in ["list", "close", "assign", "unassign"] {
        assert!(parse(&["epic", verb, "5"]).is_err(), "{verb}");
    }
    ok(&["search", "--kind", "epics", "roadmap"]);
}

#[test]
fn iid_is_a_positive_number() {
    for bad in ["0", "-3", "#42", "!42", "abc"] {
        assert!(parse(&["issue", "close", bad]).is_err(), "{bad:?}");
    }
}

#[test]
fn output_only_where_data_is_printed() {
    for args in [
        &["issue", "list"][..],
        &["issue", "create", "x", "-p", "1"],
        &["mr", "view", "1"],
        &["epic", "view", "1"],
        &["search"],
        &["activity"],
        &["time", "history"],
        &["auth", "status"],
        &["queue", "list"],
        &["sync", "jobs"],
        &["status"],
    ] {
        for format in ["text", "json", "yaml"] {
            ok(&[args, &["-o", format]].concat());
        }
    }
    for args in [
        &["issue", "close", "1"][..],
        &["issue", "open", "1"],
        &["epic", "open", "1"],
        &["time", "log", "1", "30m"],
        &["sync", "refresh"],
        &["queue", "clear"],
        &["auth", "logout"],
    ] {
        let json = [args, &["-o", "json"]].concat();
        assert!(parse(&json).is_err(), "{json:?}");
    }
    // Not global: it belongs behind the command.
    assert!(parse(&["-o", "json", "issue", "list"]).is_err());
}

/// A top-level command of the CLI: it checks the whole setup, so it names
/// no item, project or group.
#[test]
fn status_takes_no_target() {
    assert!(matches!(
        ok(&["status", "-o", "json"]),
        Command::Status { output, .. } if matches!(output.output, OutputFormat::Json)
    ));
    for args in [
        &["status", "42"][..],
        &["status", "-p", "team/api"],
        &["status", "--group", "team"],
        &["status", "daemon"],
    ] {
        assert!(parse(args).is_err(), "{args:?}");
    }
}

#[test]
fn search_joins_words_and_bounds_the_limit() {
    let Command::Search {
        query,
        kinds,
        limit,
        project,
        groups,
        output,
    } = ok(&[
        "search", "--output", "json", "--limit", "15", "--kind", "mrs", "-p", "team/api",
        "--group", "team", "--group", "other", "foo", "bar",
    ])
    else {
        panic!("not `search`");
    };
    assert_eq!(query, ["foo", "bar"]);
    assert_eq!(kinds.len(), 1);
    assert_eq!(limit, Some(15));
    assert_eq!(project.as_deref(), Some("team/api"));
    assert_eq!(groups, ["team", "other"]);
    assert!(matches!(output.output, OutputFormat::Json));

    assert!(parse(&["search", "--limit", "0"]).is_err());
    assert!(parse(&["search", "--limit", "-1"]).is_err());
}

#[test]
fn time_log_takes_a_ref() {
    let Command::Time {
        command:
            TimeCommand::Log {
                reference,
                duration,
                mr,
                summary,
                ..
            },
    } = ok(&["time", "log", "!42", "1h30m", "-s", "review"])
    else {
        panic!("not `time log`");
    };
    assert_eq!((reference.as_str(), duration.as_str()), ("!42", "1h30m"));
    assert!(!mr);
    assert_eq!(summary.as_deref(), Some("review"));
    ok(&["time", "log", "42", "1h", "--mr", "-p", "team/api"]);
}

#[test]
fn refresh_scopes_combine() {
    let Command::Sync {
        command: SyncCommand::Refresh { scopes },
    } = ok(&[
        "sync", "refresh", "--scope", "assigned", "--scope", "history",
    ])
    else {
        panic!("not `sync refresh`");
    };
    assert!(scopes == [RefreshScope::Assigned, RefreshScope::History]);
    assert!(parse(&["sync", "refresh", "--scope", "quick"]).is_err());
    assert!(matches!(
        ok(&["sync", "jobs"]),
        Command::Sync {
            command: SyncCommand::Jobs { .. }
        }
    ));
}

#[test]
fn watch_takes_an_optional_interval() {
    let secs = |args: &[&str]| match ok(args) {
        Command::Sync {
            command: SyncCommand::Jobs { watch, .. },
        }
        | Command::Queue {
            command: QueueCommand::List { watch, .. },
        }
        | Command::Status { watch, .. } => watch.watch,
        _ => panic!("{args:?} has no --watch"),
    };
    assert_eq!(secs(&["sync", "jobs"]), None);
    assert_eq!(secs(&["sync", "jobs", "-w"]), Some(2));
    assert_eq!(secs(&["sync", "jobs", "--watch", "10"]), Some(10));
    assert_eq!(secs(&["queue", "list", "-w5"]), Some(5));
    assert_eq!(secs(&["queue", "list", "--watch", "-o", "text"]), Some(2));
    assert_eq!(secs(&["status"]), None);
    assert_eq!(secs(&["status", "--watch", "30"]), Some(30));

    assert!(parse(&["sync", "jobs", "--watch", "0"]).is_err());
    assert!(parse(&["sync", "jobs", "--watch", "soon"]).is_err());
    assert!(parse(&["issue", "list", "--watch"]).is_err());
}

#[test]
fn color_is_accepted_anywhere() {
    let color = |args: &[&str]| parse(args).map(|cli| cli.color).ok();
    assert_eq!(color(&["issue", "list"]), Some(ColorChoice::Auto));
    assert_eq!(
        color(&["--color", "never", "issue", "list"]),
        Some(ColorChoice::Never)
    );
    assert_eq!(
        color(&["sync", "jobs", "-w", "--color=always"]),
        Some(ColorChoice::Always)
    );
    assert_eq!(color(&["issue", "list", "--color", "blue"]), None);
}

#[test]
fn queue_ids_are_not_negative() {
    assert!(matches!(
        ok(&["queue", "retry", "3"]),
        Command::Queue {
            command: QueueCommand::Retry { target, confirm: false }
        } if target.id == "3" && target.plugin.is_none()
    ));
    assert!(parse(&["queue", "dismiss", "-1"]).is_err());
}

#[test]
fn groups_need_a_subcommand() {
    for group in [
        "issue", "mr", "epic", "time", "auth", "sync", "queue", "config",
    ] {
        assert!(parse(&[group]).is_err(), "{group}");
    }
    #[cfg(target_os = "linux")]
    {
        assert!(parse(&["integration", "search-provider"]).is_err());
        ok(&["integration", "search-provider", "serve"]);
        ok(&["integration", "search-provider", "launch"]);
        ok(&["integration", "search-provider", "cosmic"]);
        ok(&["integration", "search-provider", "rofi"]);
        ok(&["integration", "search-provider", "rofi", "i oauth"]);
        ok(&["integration", "search-provider", "rofi", "-x"]);
    }
}

/// rofi appends what the user typed as is; behind the mode's `--` none of it
/// is an option.
#[cfg(target_os = "linux")]
#[test]
fn rofi_takes_any_text_behind_the_double_dash() {
    use crate::cli::{IntegrationCommand, SearchProviderCommand};

    let entry = |text: &[&str]| {
        let mode = ["integration", "search-provider", "rofi", "--"];
        match ok(&[&mode[..], text].concat()) {
            Command::Integration {
                command:
                    IntegrationCommand::SearchProvider {
                        command: SearchProviderCommand::Rofi { entry },
                    },
            } => entry,
            _ => panic!("not the rofi command"),
        }
    };
    assert_eq!(entry(&[]), None);
    for text in ["-h", "--help", "--color", "--", "-x", "i oauth"] {
        assert_eq!(entry(&[text]).as_deref(), Some(text));
    }
}

/// Shell hooks already installed in rc files call these.
#[test]
fn installed_hook_spellings_still_parse() {
    assert!(matches!(
        ok(&["tick"]),
        Command::Tick {
            mode: TickMode::Inline
        }
    ));
    assert!(matches!(
        ok(&["tick", "--mode", "remind"]),
        Command::Tick {
            mode: TickMode::Remind
        }
    ));
    assert!(matches!(ok(&["prompt"]), Command::Prompt));
}

#[test]
fn old_spellings_are_gone() {
    for args in [
        &["list"][..],
        &["open", "42"],
        &["close", "42"],
        &["log", "42", "1h"],
        &["history"],
        &["refresh"],
        &["login"],
        &["whoami"],
        &["hook", "bash"],
        &["search-provider"],
    ] {
        assert!(parse(args).is_err(), "{args:?}");
    }
}

#[test]
fn plugins_are_installed_at_runtime() {
    assert!(parse(&["demo", "daily_metrics"]).is_err());
    ok(&["plugin", "build", "-o", "demo.wasm"]);
    ok(&["plugin", "build", "./cmd/demo", "-o", "demo.wasm"]);
    ok(&["plugin", "build"]);
    ok(&[
        "plugin",
        "package",
        "raw.wasm",
        "--manifest",
        "manifest.json",
    ]);
    assert!(parse(&["plugin", "package", "raw.wasm"]).is_err());
    ok(&["plugin", "install", "demo.wasm", "--yes"]);
    ok(&["plugin", "list", "-o", "json"]);
    ok(&["plugin", "inspect", "demo", "-o", "yaml"]);
    ok(&["plugin", "enable", "demo"]);
    ok(&["plugin", "disable", "demo"]);
    ok(&[
        "plugin",
        "remove",
        "demo",
        "--yes",
        "--purge",
        "--credentials",
    ]);
    ok(&["auth", "login", "demo", "--credentials-stdin"]);
    ok(&["auth", "login", "demo", "--from", "legacy-tool"]);
    assert!(parse(&["auth", "login", "--from", "legacy-tool"]).is_err());
    assert!(
        parse(&[
            "auth",
            "login",
            "demo",
            "--from",
            "legacy-tool",
            "--credentials-stdin"
        ])
        .is_err()
    );
    ok(&["auth", "logout", "demo"]);
    ok(&["auth", "login", "--host", "gitlab.test"]);
    assert!(parse(&["auth", "login", "demo", "--host", "gitlab.test"]).is_err());
    assert!(parse(&["auth", "login", "--credentials-stdin"]).is_err());
}
