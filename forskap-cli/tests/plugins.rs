//! Exercise the real parser and generated clients over a temporary Varlink socket.
#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::thread;

use serde_json::{Value, json};

fn cli(dir: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_forskap"));
    cmd.env_remove("COMPLETE")
        .env("HOME", dir)
        .env("XDG_CONFIG_HOME", dir)
        .env("XDG_STATE_HOME", dir)
        .env("FORSKAPD_SOCKET", format!("unix:{}/socket", dir.display()))
        .current_dir(dir);
    cmd
}

fn run(words: &[&str]) -> (Output, Vec<Value>) {
    run_with_input(words, br#"{"user":"demo","password":"fixture"}"#)
}

fn run_with_input(words: &[&str], input: &[u8]) -> (Output, Vec<Value>) {
    let tmp = tempfile::tempdir().unwrap();
    let socket = tmp.path().join("socket");
    let listener = UnixListener::bind(&socket).unwrap();
    let server = thread::spawn(move || {
        let mut requests = Vec::new();
        for stream in listener.incoming() {
            let stream = stream.unwrap();
            for frame in BufReader::new(&stream).split(0) {
                let frame = frame.unwrap();
                if frame.is_empty() {
                    return requests;
                }
                let request = serde_json::from_slice(&frame).unwrap();
                let response = reply(&request);
                requests.push(request);
                write_frame(&stream, &response);
            }
        }
        requests
    });
    let mut cmd = cli(tmp.path());
    if words.first() == Some(&"--") {
        cmd.env("COMPLETE", "nushell");
    }
    std::fs::write(tmp.path().join("demo.wasm"), b"wasm").unwrap();

    let mut child = cmd
        .args(words)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if words.contains(&"--credentials-stdin") {
        child.stdin.take().unwrap().write_all(input).unwrap();
    }
    let output = child.wait_with_output().unwrap();
    UnixStream::connect(socket)
        .unwrap()
        .write_all(&[0])
        .unwrap();
    let requests = server.join().unwrap();

    (output, requests)
}

fn write_frame(mut stream: &UnixStream, response: &Value) {
    serde_json::to_writer(&mut stream, response).unwrap();
    stream.write_all(&[0]).unwrap();
}

fn reply(request: &Value) -> Value {
    let params = &request["parameters"];
    let descriptor = json!({"revision":"abc", "descriptor":{
        "protocol":"v0","name":"demo","version":"1.0.1","about":"Example plugin",
        "origins":["https://example.test"],"authenticate":"login","credentials":[
            {"name":"user"},{"name":"password","secret":true},{"name":"token","secret":true,"stored":true}],
        "commands":[{"path":["get","rows"],"about":"List rows","inputs":[{"name":"rows","resource":"rows"}],
            "arguments":[{"name":"range","value":"RANGE","default":"1w","suggestions":["1w","2w"]},
                {"name":"full","long":"full","conflicts":"limit"},
                {"name":"limit","value":"N","long":"limit"},
                {"name":"key","value":"KEY","long":"key","completion":"rows.key"}]},
            {"path":["get","item"],"arguments":[{"name":"id","value":"ID","required":true}]},
            {"path":["add","booking"],"schema_version":2,"action":{"execute":"book","version":1,"queue":true},
             "arguments":[{"name":"menu","value":"N","required":true}],
             "widgets":[{"kind":"message","label":"Booked {menu}"}]},
            {"path":["schedule"],"inputs":[{"name":"rows","resource":"rows"}],
             "action":{"execute":"schedule","queue":true,"version":1}},
            {"path":["send"],"inputs":[{"name":"rows","resource":"rows"}],
             "action":{"execute":"send","version":1}}]
    }});
    let method = request["method"].as_str().unwrap();
    let parameters = match method.rsplit('.').next().unwrap() {
        "ListPlugins" if method == "org.thehoster.forskapd.ListPlugins" => json!({"plugins":[
            {"name":"demo","version":"1.0.1","about":"Example plugin"},
            {"name":"issue","version":"1.0.1","about":"Collision"}]}),
        "DescribePlugin" if method == "org.thehoster.forskapd.DescribePlugin" => {
            let manifest: forskap_api::plugin::Manifest =
                serde_json::from_value(descriptor["descriptor"].clone()).unwrap();
            let public: forskap_api::PluginDescriptor =
                serde_json::from_value(json!(manifest)).unwrap();
            json!({"revision":"abc","descriptor":public})
        }
        "ListPlugins" => json!({"plugins":[
            {"name":"demo","version":"1.0.1","about":"Example plugin","enabled":true},
            {"name":"hidden","version":"1.0.1","about":"Disabled plugin","enabled":false},
            {"name":"issue","version":"1.0.1","about":"Collision","enabled":true}]}),
        "DescribePlugin" => descriptor,
        "InvokePlugin" if params["options"]["refresh"] == true => {
            return json!({
            "error":"org.thehoster.forskapd.PluginError",
            "parameters":{"code":"stale_descriptor","message":"stale plugin descriptor"}});
        }
        "InvokePlugin" if params["command"] == json!(["add", "booking"]) => {
            if params["options"]["offline"] == true {
                json!({"queued":{"id":"action-1"},"warnings":[]})
            } else {
                json!({"result":{"menu":"soup","queued":true,"id":"service-id"},"warnings":["fixture token save failed"]})
            }
        }
        "InvokePlugin" => json!({"result":{"rows":[1]},"warnings":["stale data"]}),
        "ManagePlugin" => {
            let result = match params["action"].as_str().unwrap() {
                "complete" => json!({"values":["alpha","beta"]}),
                "preview" => json!({
                    "descriptor":descriptor["descriptor"],"revision":"abc","source":"local file",
                    "warnings":[],"approval":"local-approval"
                }),
                "update" | "rollback" if params["options"] == json!({}) => json!({
                    "descriptor":descriptor["descriptor"],"revision":"def","source":"fixture.wasm",
                    "previous":{"name":"demo","version":"1.0.0","origins":["https://previous.invalid"]},
                    "warnings":["fixture warning"],"approval":"opaque-approval",
                    "upgrade":{"from":"0.9.0","login":true,"linked":true,"cache":true,"queue":true,
                        "actions":fixture_queue()["items"]}
                }),
                "queue" if params["plugin"] == "demo" => json!({"items":[]}),
                "queue" => fixture_queue(),
                "link_info" => {
                    json!({"account":"","revision":"abc","binding":"","guard":"login-pin","network":[]})
                }
                "removal_info" => {
                    json!({"configured":params["plugin"] == "meals","guard":"removal-pin",
                    "actions":if params["plugin"] == "meals" {fixture_queue()["items"].clone()} else {json!([])}})
                }
                "retry"
                    if params["options"]["id"] == "action-4"
                        && params["options"]["confirm"] != true =>
                {
                    return json!({"error":"org.thehoster.forskapd.admin.PluginError",
                        "parameters":{"code":"invalid_arguments","message":"action may have committed"}});
                }

                "status" => json!({"plugins":[{"name":"demo","enabled":true,"jobs":[
                    {"job":"pull","status":"backing_off","interval_secs":300,"last_success":0,
                     "last_full":0,"due_at":0,"retry_at":0,"failures":2,"error":"fixture failure\n\u{1b}[2J"}]}]}),
                "search" if params["options"]["query"] == "absent" => json!({"results":[]}),
                "search" => {
                    json!({"results":[{"plugin":"demo","resource":"rows","title":"alpha"}]})
                }
                _ => json!({}),
            };
            json!({"result":result})
        }
        "GetInfo" => {
            json!({"vendor":"test","product":"forskapd","version":env!("CARGO_PKG_VERSION"),"url":"","interfaces":[]})
        }
        "GetStatus" => {
            json!({"api_version":forskap_api::API_VERSION,"daemon_version":env!("CARGO_PKG_VERSION"),"connected":true})
        }
        "WhoAmI" => {
            json!({"host":"example.test","user_id":1,"username":"demo","token_rotates":false})
        }
        "GetQueue" => json!({"writes":[{"id":7,"op":"Close","kind":"work_item","project_id":1,
            "iid":32,"detail":"","queued_at":123,"attempts":0,"running":false,"blocked":false,"expires_at":456}]}),
        "GetFailures" => {
            json!({"failures":[{"id":9,"op":"AssignSelf","kind":"work_item","project_id":1,
            "iid":42,"detail":"","queued_at":123,"failed_at":456,"error":"GitLab refused"}]})
        }
        "RetryFailure" | "DismissFailure" | "ClearFailures" => json!({}),
        "GetSyncJobs" => json!({"jobs":[]}),
        "Search" if params["query"] == "alpha" => {
            return json!({"error":"org.thehoster.forskapd.NotAuthenticated","parameters":{}});
        }
        "Search" => json!({"work_items":[],"merge_requests":[],"projects":[],"groups":[]}),
        _ => {
            return json!({"error":"org.varlink.service.MethodNotFound","parameters":{"method":"fixture"}});
        }
    };
    json!({"parameters":parameters})
}

fn fixture_queue() -> Value {
    let items = ["pending", "failed", "suspended", "uncertain"]
        .into_iter()
        .enumerate()
        .map(|(i, state)| {
            json!({
                "id":format!("action-{}", i + 1), "plugin":"meals", "command":["add","booking"],
                "submitted_at":"2026-01-02T03:04:05Z","state":state,"attempts":i,
                "error":(state == "failed").then_some("booking refused")
            })
        })
        .collect::<Vec<_>>();
    json!({"items":items})
}

fn stdout(output: &Output) -> String {
    assert!(output.status.success(), "{output:?}");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn package_and_inspect_offline_without_executing_a_trapping_guest() {
    let dir = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| cli(dir.path()).env("PATH", "").args(args).output().unwrap();
    let raw = b"\0asm\x01\0\0\0\x01\x04\x01\x60\0\0\x03\x02\x01\0\
        \x05\x03\x01\0\x01\x07\x13\x02\x06memory\x02\0\x06_start\0\0\x0a\x05\x01\x03\0\0\x0b";
    std::fs::write(dir.path().join("raw.wasm"), raw).unwrap();
    let manifest = dir.path().join("manifest.json");
    std::fs::write(
        &manifest,
        json!({
            "protocol":"v0","name":"demo","version":"1.0.1","commands":[{"path":["list"]}]
        })
        .to_string(),
    )
    .unwrap();
    let package = [
        "plugin",
        "package",
        "raw.wasm",
        "--manifest",
        "manifest.json",
    ];
    stdout(&run(&package));
    let dest = dir.path().join("demo.wasm");
    let bytes = std::fs::read(&dest).unwrap();
    assert!(bytes.starts_with(raw));
    assert_eq!(std::fs::read(dir.path().join("raw.wasm")).unwrap(), raw);
    let output = run(&["plugin", "inspect", "demo.wasm", "-o", "json"]);
    let info: Value = serde_json::from_str(&stdout(&output)).unwrap();
    assert_eq!(info["descriptor"]["name"], "demo");
    assert_eq!(info["revision"], forskap_plugin::digest(&bytes));

    assert!(!run(&package).status.success());
    assert!(!run(&["plugin", "inspect", "raw.wasm"]).status.success());
    std::fs::write(&manifest, "{}").unwrap();
    let mut replace = package.to_vec();
    replace.extend(["-o", "demo.wasm"]);
    assert!(!run(&replace).status.success());
    assert_eq!(std::fs::read(dest).unwrap(), bytes);
}

#[test]
fn discovery_only_for_plugins_and_root_help() {
    let (out, calls) = run(&["--help"]);
    let help = stdout(&out);
    assert!(
        help.contains("Example plugin")
            && !help.contains("Disabled plugin")
            && !help.contains("Collision")
    );
    assert_eq!(calls.len(), 1);
    let (out, calls) = run(&["help", "demo", "get", "rows"]);
    assert!(stdout(&out).contains("List rows"));
    assert_eq!(calls.len(), 2);
    let (out, calls) = run(&["--color", "never", "demo", "get", "item", "issue"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        calls.last().unwrap()["parameters"]["arguments"],
        json!({"id":"issue"})
    );
    for args in [
        &["config", "path"][..],
        &["--color", "never", "config", "path"],
        &["--version"],
        &["help", "issue"],
        &["time", "hook", "bash"],
        &["issue", "--help"],
    ] {
        let (out, calls) = run(args);
        assert!(out.status.success() && calls.is_empty());
    }
}

#[test]
fn disconnected_help_warns_and_completion_falls_back_silently() {
    let dir = tempfile::tempdir().unwrap();
    let out = cli(dir.path()).arg("--help").output().unwrap();
    assert!(stdout(&out).contains("issue"));
    assert!(String::from_utf8_lossy(&out.stderr).contains("warning"));
    let out = cli(dir.path())
        .env("COMPLETE", "nushell")
        .args(["--", "forskap", "iss"])
        .output()
        .unwrap();
    assert!(stdout(&out).contains("issue") && out.stderr.is_empty());
}

#[test]
fn nested_commands_use_declared_arguments_and_pin_the_revision() {
    let (out, calls) = run(&[
        "--color=never",
        "demo",
        "-o",
        "json",
        "get",
        "rows",
        "--offline",
        "--full",
    ]);
    assert_eq!(
        serde_json::from_str::<Value>(&stdout(&out)).unwrap(),
        json!({"result":{"rows":[1]},"warnings":["stale data"]})
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("stale data"));
    assert_eq!(
        calls.last().unwrap()["parameters"],
        json!({
        "plugin":"demo", "command":["get","rows"],"arguments":{"range":"1w","full":true},
        "options":{"offline":true,"refresh":false,"revision":"abc"}})
    );
    let (out, _) = run(&["demo", "get", "rows", "2w", "-o", "yaml"]);
    assert!(stdout(&out).contains("rows:"));
    let (out, _) = run(&["demo", "get", "rows", "--refresh"]);
    assert!(
        !out.status.success()
            && String::from_utf8_lossy(&out.stderr).contains("stale plugin descriptor")
    );
    for args in [
        &["demo", "get", "item"][..],
        &["demo", "get", "rows", "--full", "--limit", "1"],
        &["demo", "get", "rows", "--offline", "--refresh"],
        &["demo", "get", "item", "42", "--offline"],
    ] {
        let (out, calls) = run(args);
        assert!(!out.status.success() && calls.len() == 2, "{out:?}");
    }
}

#[test]
fn completions_include_declared_and_cached_values() {
    for (words, expected) in [
        (&["--", "forskap", "dem"][..], "demo"),
        (&["--", "forskap", "plugin", "enable", "hi"], "hidden"),
        (&["--", "forskap", "auth", "login", "de"], "demo"),
        (&["--", "forskap", "demo", "get", "rows", "2"], "2w"),
        (
            &["--", "forskap", "demo", "get", "rows", "--key", "al"],
            "alpha",
        ),
    ] {
        let (out, _) = run(words);
        assert!(
            stdout(&out).contains(expected) && out.stderr.is_empty(),
            "{words:?} {out:?}"
        );
    }
}

#[test]
fn import_requires_a_terminal_before_discovery() {
    let (out, calls) = run(&["auth", "login", "demo", "--from", "legacy"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("interactive terminal"));
    assert!(calls.is_empty());
}

#[test]
fn grants_login_and_retention_are_explicit() {
    let (out, calls) = run(&["plugin", "install", "demo.wasm"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("https://example.test"));
    assert!(!calls.iter().any(|c| c["parameters"]["action"] == "install"));
    let (out, calls) = run(&["plugin", "install", "demo.wasm", "--yes"]);
    assert!(out.status.success());
    assert_eq!(
        calls.last().unwrap()["parameters"]["options"],
        json!({"artifact":"d2FzbQ==","revision":"abc","approve":true,"approval":"local-approval"})
    );
    let (out, calls) = run(&["auth", "login", "demo", "--credentials-stdin"]);
    assert!(!stdout(&out).contains("fixture") && out.stderr.is_empty());
    assert!(
        calls
            .iter()
            .any(|c| c["parameters"]["action"] == "link_info")
    );
    assert_eq!(
        calls.last().unwrap()["parameters"]["options"]["credentials"]["password"],
        "fixture"
    );
    let (out, calls) = run(&["plugin", "remove", "demo", "--yes"]);
    assert!(out.status.success());
    assert_eq!(
        calls.last().unwrap()["parameters"]["options"],
        json!({"guard":"removal-pin","purge":false,"credentials":false})
    );
    let (out, calls) = run(&[
        "plugin",
        "remove",
        "demo",
        "--yes",
        "--purge",
        "--credentials",
    ]);
    assert!(out.status.success());
    assert_eq!(
        calls.last().unwrap()["parameters"]["options"],
        json!({"guard":"removal-pin","purge":true,"credentials":true})
    );
    for (group, action) in [
        ("auth", "logout"),
        ("plugin", "disable"),
        ("plugin", "enable"),
    ] {
        let (out, calls) = run(&[group, action, "demo"]);
        assert!(out.status.success());
        assert_eq!(
            calls.last().unwrap()["parameters"],
            json!({"action":action,"plugin":"demo","options": if action=="logout" {json!({"guard":"login-pin"})} else {json!({})}})
        );
    }
}

#[test]
fn plugin_jobs_and_search_survive_a_disconnected_gitlab() {
    let (out, _) = run(&["sync", "jobs"]);
    let jobs = stdout(&out);
    assert!(jobs.contains("pull  backing_off  last never  every 5m"));
    assert!(jobs.contains(r"failed 2 times: fixture failure\n\u{1b}[2J"));
    let (out, _) = run(&["search", "alpha", "-o", "json"]);
    let data: Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(data["plugins"][0]["title"], "alpha");
    assert_eq!(data["work_items"], json!([]));
    let (out, _) = run(&["search", "alpha"]);
    assert!(stdout(&out).contains("demo/rows  alpha"));
    let (out, _) = run(&["search", "alpha", "-o", "yaml"]);
    assert!(stdout(&out).contains("plugins:"));
    let (out, _) = run(&["search", "absent", "-o", "json"]);
    let data: Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert!(data.get("plugins").is_none());
    let (out, _) = run(&["status"]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("fixture failure"));
    let (out, calls) = run(&["search", "anything", "--kind", "issues", "-o", "json"]);
    let data: Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert!(data.get("plugins").is_none());
    assert_eq!(calls.len(), 1);
}

#[test]
fn actions_use_public_calls_and_queue_without_query_flags() {
    let (out, calls) = run(&["demo", "add", "booking", "2", "--offline"]);
    let text = stdout(&out);
    assert!(text.contains("action-1") && text.contains("queue list") && !text.contains("Booked"));
    assert_eq!(calls.len(), 3);
    for (call, method) in calls
        .iter()
        .zip(["ListPlugins", "DescribePlugin", "InvokePlugin"])
    {
        assert_eq!(call["method"], format!("org.thehoster.forskapd.{method}"));
    }
    assert_eq!(
        calls[2]["parameters"],
        json!({
            "plugin":"demo","command":["add","booking"],"arguments":{"menu":"2"},
            "options":{"offline":true,"refresh":false,"revision":"abc"}
        })
    );
    let (out, _) = run(&["demo", "add", "booking", "2", "--offline", "-o", "json"]);
    assert_eq!(
        serde_json::from_str::<Value>(&stdout(&out)).unwrap(),
        json!({"queued":{"id":"action-1"},"warnings":[]})
    );
    let (out, calls) = run(&["demo", "add", "booking", "2"]);
    assert_eq!(stdout(&out).trim(), "Booked soup");
    assert!(String::from_utf8_lossy(&out.stderr).contains("fixture token save failed"));
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[2]["parameters"]["options"]["offline"], false);
    for verb in ["send", "schedule"] {
        let (out, calls) = run(&["demo", verb, "--refresh"]);
        assert!(!out.status.success());
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[2]["parameters"]["options"]["refresh"], true);
        assert!(String::from_utf8_lossy(&out.stderr).contains("stale plugin descriptor"));
    }
    for args in [
        &["demo", "add", "booking", "2", "--refresh"][..],
        &["demo", "send", "--offline"],
        &["demo", "schedule", "--refresh", "--offline"],
    ] {
        let (out, calls) = run(args);
        assert!(
            !out.status.success() && calls.len() == 2,
            "{args:?} {out:?}"
        );
    }
}

#[test]
fn combined_queue_preserves_native_writes_and_all_action_states() {
    let (out, _) = run(&["queue", "list"]);
    let text = stdout(&out);
    for word in [
        "Close #32",
        "GitLab refused",
        "meals add booking",
        "pending",
        "booking refused",
        "suspended",
        "uncertain",
        "--confirm",
        "attempts 3",
        "2026-01-02T03:04:05Z",
    ] {
        assert!(text.contains(word), "{text}");
    }
    let (out, calls) = run(&["queue", "list", "-o", "json"]);
    let data: Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(data["queued"][0]["id"], 7);
    assert_eq!(data["failures"][0]["id"], 9);
    assert_eq!(data["plugins"], fixture_queue()["items"]);
    assert_eq!(
        calls.last().unwrap()["parameters"],
        json!({"action":"queue","plugin":"","options":{}})
    );
    let (out, _) = run(&["status", "-o", "json"]);
    let data: Value = serde_json::from_str(&stdout(&out)).unwrap();
    let queue = &data["checks"]["queue"];
    assert_eq!(queue["level"], "warning");
    assert_eq!(queue["summary"], "2 failed writes");
    assert_eq!(queue["failed_writes"], 2);
    assert_eq!(queue["queued_writes"], 2);
    assert_eq!(
        queue["plugin_actions"],
        json!({"pending":1,"failed":1,"uncertain":1,"suspended":1})
    );
}

#[test]
fn resolve_actions_on_admin_and_keep_gitlab_ids_on_public_methods() {
    for (action, method) in [("retry", "RetryFailure"), ("dismiss", "DismissFailure")] {
        let (out, calls) = run(&["queue", action, "9"]);
        assert!(out.status.success(), "{out:?}");
        assert_eq!(
            calls[0]["method"],
            format!("org.thehoster.forskapd.{method}")
        );
        assert_eq!(calls[0]["parameters"], json!({"id":9}));
        for (id, name) in [("action-2", ""), ("9", "meals")] {
            let mut args = vec!["queue", action, id];
            if !name.is_empty() {
                args.extend(["--plugin", name]);
            }
            let (out, calls) = run(&args);
            assert!(out.status.success(), "{out:?}");
            assert_eq!(calls.len(), 1);
            assert_eq!(
                calls[0]["method"],
                "org.thehoster.forskapd.admin.ManagePlugin"
            );
            assert_eq!(
                calls[0]["parameters"],
                json!({"action":action,"plugin":name,
                "options":{"id":id,"confirm":false}})
            );
        }
    }
    let (out, calls) = run(&["queue", "retry", "action-4"]);
    assert!(!out.status.success() && calls.len() == 1);
    assert!(String::from_utf8_lossy(&out.stderr).contains("may have committed"));
    let (out, calls) = run(&["queue", "retry", "action-4", "--confirm"]);
    assert!(out.status.success() && calls.len() == 1);
    assert_eq!(
        calls[0]["parameters"]["options"],
        json!({"id":"action-4","confirm":true})
    );
    let (out, calls) = run(&["queue", "clear"]);
    assert!(out.status.success() && calls.len() == 1);
    assert_eq!(calls[0]["method"], "org.thehoster.forskapd.ClearFailures");
}

#[test]
fn removal_discloses_reinstallation_and_requires_an_explicit_policy() {
    let (out, calls) = run(&[
        "plugin",
        "remove",
        "meals",
        "--yes",
        "--purge",
        "--credentials",
    ]);
    assert!(!out.status.success());
    let warning = String::from_utf8_lossy(&out.stderr);
    for expected in [
        "reinstall",
        "action-4",
        "uncertain",
        "--queue keep",
        "--queue discard",
    ] {
        assert!(warning.contains(expected), "{warning}");
    }
    assert!(!calls.iter().any(|c| c["parameters"]["action"] == "remove"));
    for policy in ["keep", "discard"] {
        let (out, calls) = run(&["plugin", "remove", "meals", "--yes", "--queue", policy]);
        assert!(out.status.success(), "{out:?}");
        assert!(calls.iter().all(
            |c| c["method"] == "org.thehoster.forskapd.admin.ManagePlugin"
                && c["parameters"]["plugin"] == "meals"
        ));
        assert_eq!(
            calls.last().unwrap()["parameters"]["options"],
            json!({"guard":"removal-pin","purge":false,"credentials":false,"queue":policy})
        );
    }
}

#[test]
fn login_rejects_stored_outputs_without_exposing_credentials() {
    let (out, calls) = run_with_input(
        &["auth", "login", "demo", "--credentials-stdin"],
        br#"{"user":"demo","password":"fixture","token":"stored-fixture"}"#,
    );
    assert!(!out.status.success() && calls.len() == 2);
    assert_eq!(calls[1]["parameters"]["action"], "link_info");
    assert_eq!(
        calls[0]["method"],
        "org.thehoster.forskapd.admin.DescribePlugin"
    );
    assert!(!String::from_utf8_lossy(&out.stderr).contains("fixture") && out.stdout.is_empty());
}

#[test]
fn updates_and_rollbacks_require_approval_of_the_preview() {
    for action in ["update", "rollback"] {
        let (out, calls) = run(&["plugin", action, "demo"]);
        assert!(!out.status.success() && calls.len() == 1);
        let text = String::from_utf8_lossy(&out.stderr);
        for expected in [
            "https://previous.invalid",
            "--yes",
            "fixture.wasm",
            "https://example.test",
            "stored secret token",
            "fixture warning",
            "empty cache",
            "standalone link",
            "action-4",
            "uncertain",
        ] {
            assert!(text.contains(expected), "{text}");
        }
        let (out, calls) = run(&["plugin", action, "demo", "--yes"]);
        assert!(out.status.success() && calls.len() == 2, "{out:?}");
        assert!(!String::from_utf8_lossy(&out.stderr).contains("opaque-approval"));
        for call in &calls {
            assert_eq!(call["method"], "org.thehoster.forskapd.admin.ManagePlugin");
            assert_eq!(call["parameters"]["plugin"], "demo");
            assert_eq!(call["parameters"]["action"], action);
        }
        assert_eq!(calls[0]["parameters"]["options"], json!({}));
        assert_eq!(
            calls[1]["parameters"]["options"],
            json!({"approve":true,"revision":"def","approval":"opaque-approval"})
        );
    }
}
