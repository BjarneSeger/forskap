//! Build and exercise the Go example against a real dry-run daemon.
#![cfg(unix)]

use std::env;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::os::fd::OwnedFd;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tempfile::TempDir;

const CLI: &str = env!("CARGO_BIN_EXE_forskap");
const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/..");

fn isolated(binary: &Path, dir: &Path) -> Command {
    let mut cmd = Command::new(binary);
    cmd.current_dir(dir)
        .env_clear()
        .env("PATH", env::var_os("PATH").unwrap())
        .env("HOME", dir)
        .env("TMPDIR", dir)
        .env("XDG_RUNTIME_DIR", dir)
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("XDG_DATA_HOME", dir.join("data"))
        .env("XDG_STATE_HOME", dir.join("state"))
        .env("XDG_CACHE_HOME", dir.join("cache"))
        .env("NO_COLOR", "1")
        .env(
            "FORSKAPD_SOCKET",
            format!("unix:{}/demo.sock", dir.display()),
        );
    cmd
}

struct Daemon {
    child: Child,
    dir: TempDir,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if thread::panicking()
            && let Ok(log) = fs::read_to_string(self.dir.path().join("daemon.log"))
        {
            eprintln!("{log}");
        }
    }
}

impl Daemon {
    fn start(dir: TempDir) -> Self {
        let binary = env::var_os("FORSKAPD_BIN")
            .map(|path| Path::new(ROOT).join(path))
            .unwrap_or_else(|| Path::new(CLI).with_file_name("forskapd"));
        let socket = dir.path().join("demo.sock");
        let (reader, writer) = UnixStream::pair().unwrap();
        reader
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let child = isolated(&binary, dir.path())
            .args(["--dry-run", "--socket"])
            .arg(&socket)
            .stdout(Stdio::from(OwnedFd::from(writer)))
            .stderr(File::create(dir.path().join("daemon.log")).unwrap())
            .spawn()
            .unwrap_or_else(|e| {
                panic!(
                    "starting {}: {e}. Build forskapd or set FORSKAPD_BIN",
                    binary.display()
                )
            });
        let daemon = Self { child, dir };
        let mut address = String::new();
        BufReader::new(reader).read_line(&mut address).unwrap();
        assert_eq!(address.trim_end(), format!("unix:{}", socket.display()));
        assert!(socket.metadata().unwrap().file_type().is_socket());
        daemon
    }

    fn cli(&self, args: &[&str]) -> Command {
        let mut cmd = isolated(Path::new(CLI), self.dir.path());
        cmd.args(args);
        cmd
    }

    fn run(&self, args: &[&str]) -> String {
        stdout(&mut self.cli(args))
    }

    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&stdout(self.cli(args).args(["-o", "json"]))).unwrap()
    }

    fn reject(&self, args: &[&str]) {
        let out = self.cli(args).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?} {out:?}");
    }

    fn wait_for_sync(&mut self) -> Value {
        // Only background sync can populate the cache before this read.
        let deadline = Instant::now() + Duration::from_secs(180);
        loop {
            let out = self
                .cli(&["example", "list", "--offline", "-o", "json"])
                .output()
                .unwrap();
            if out.status.success() {
                return serde_json::from_slice::<Value>(&out.stdout).unwrap()["result"].take();
            }
            assert!(
                self.child.try_wait().unwrap().is_none(),
                "daemon exited: {out:?}"
            );
            assert!(Instant::now() < deadline, "waiting for sync: {out:?}");
            thread::sleep(Duration::from_millis(500));
        }
    }
}

fn stdout(cmd: &mut Command) -> String {
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "{cmd:?} {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

fn check_varlink(socket: &Path, items: Value) {
    let stream = UnixStream::connect(socket).unwrap();
    let timeout = Some(Duration::from_secs(10));
    stream.set_read_timeout(timeout).unwrap();
    stream.set_write_timeout(timeout).unwrap();
    let mut client = BufReader::new(stream);
    let mut call = |method: &str, parameters: Value| -> Value {
        let request = json!({
            "method": format!("org.thehoster.forskapd.admin.{method}"),
            "parameters": parameters
        });
        serde_json::to_writer(client.get_mut(), &request).unwrap();
        client.get_mut().write_all(&[0]).unwrap();
        let mut frame = Vec::new();
        client.read_until(0, &mut frame).unwrap();
        assert_eq!(frame.pop(), Some(0), "incomplete Varlink reply");
        serde_json::from_slice(&frame).unwrap()
    };
    let invoke = |arguments: Value| {
        json!({
            "plugin": "example", "command": ["list"],
            "arguments": arguments, "options": {"offline": true}
        })
    };
    assert_eq!(
        call("InvokePlugin", invoke(json!({}))),
        json!({"parameters": {"result": items, "warnings": []}})
    );
    for (method, parameters, code) in [
        (
            "InvokePlugin",
            invoke(json!({"unknown": true})),
            "invalid_arguments",
        ),
        (
            "DescribePlugin",
            json!({"plugin":"missing"}),
            "unknown_plugin",
        ),
        (
            "ManagePlugin",
            json!({"action":"enable","plugin":"missing","options":{}}),
            "unknown_plugin",
        ),
    ] {
        let error = call(method, parameters);
        assert_eq!(
            error["error"], "org.thehoster.forskapd.admin.PluginError",
            "{error}"
        );
        assert_eq!(error["parameters"]["code"], code, "{error}");
    }
}

#[test]
#[ignore = "requires upstream Go 1.24+ and a matching prebuilt forskapd"]
fn example_plugin_lifecycle() {
    let dir = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in("/tmp")
        .unwrap();
    stdout(
        isolated(Path::new(CLI), dir.path())
            .args(["plugin", "build", ".", "-o"])
            .arg(dir.path().join("example.wasm"))
            .env("GOOS", "wasip1")
            .env("GOARCH", "wasm")
            .current_dir(Path::new(ROOT).join("plugins/example"))
            .env("GOENV", "off")
            .env("GOWORK", "off")
            .env("GOTOOLCHAIN", "local")
            .env("GOPROXY", "off")
            .env("GOSUMDB", "off")
            .env("GOFLAGS", "-mod=readonly"),
    );
    let local: Value = serde_json::from_str(&stdout(
        isolated(Path::new(CLI), dir.path()).env("PATH", "").args([
            "plugin",
            "inspect",
            "example.wasm",
            "-o",
            "json",
        ]),
    ))
    .unwrap();
    let mut daemon = Daemon::start(dir);
    assert_eq!(daemon.json(&["plugin", "list"]), json!([]));
    daemon.run(&["plugin", "install", "--yes", "example.wasm"]);
    assert_eq!(daemon.json(&["plugin", "inspect", "example"]), local);
    for (args, word) in [
        (&["--help"][..], "example"),
        (&["example", "--help"], "stats"),
        (&["example", "get", "item", "--help"], "NAME"),
    ] {
        let help = daemon.run(args);
        assert!(
            help.split([' ', '\n', '<', '>']).any(|w| w == word),
            "{help}"
        );
    }

    let items = daemon.wait_for_sync();
    let jobs = daemon.run(&["sync", "jobs"]);
    assert!(
        jobs.contains("example  enabled") && jobs.contains("items  waiting"),
        "{jobs}"
    );
    assert_eq!(
        items,
        json!({"items": [
            {"name": "gamma", "state": "open", "points": 8},
            {"name": "delta", "state": "open", "points": 3}
        ]})
    );
    check_varlink(&daemon.dir.path().join("demo.sock"), items);
    assert_eq!(
        daemon.json(&["example", "get", "item", "beta"])["result"],
        json!({"item": {"name": "beta", "state": "closed", "points": 5}})
    );
    assert_eq!(
        daemon.json(&["search", "gamma"])["plugins"],
        json!([{"plugin": "example", "resource": "items", "title": "gamma"}])
    );
    let stats = ["example", "stats", "--offline"];
    assert_eq!(daemon.run(&stats).trim_end(), "5 items worth 19 points");
    let completions = stdout(
        daemon
            .cli(&["--", "forskap", "example", "get", "item", "gam"])
            .env("COMPLETE", "bash")
            .env("_CLAP_COMPLETE_INDEX", "4")
            .env("_CLAP_COMPLETE_SPACE", "false"),
    );
    assert!(
        completions.lines().any(|line| line == "gamma"),
        "{completions}"
    );

    let table = daemon.run(&["example", "list", "--refresh", "--state", "closed"]);
    assert!(
        table
            .lines()
            .any(|row| row.split_whitespace().eq(["beta", "closed", "5"])),
        "{table}"
    );
    daemon.reject(&["example", "list", "--unknown"]);
    daemon.reject(&["example", "list", "--offline", "--refresh"]);
    daemon.reject(&["example", "get", "item"]);

    daemon.run(&["plugin", "disable", "example"]);
    let list = daemon.run(&["plugin", "list"]);
    assert!(
        list.lines()
            .any(|row| row.starts_with("example ") && row.contains(" disabled ")),
        "{list}"
    );
    daemon.reject(&["example", "--help"]);
    daemon.run(&["plugin", "enable", "example"]);
    assert_eq!(daemon.run(&stats).trim_end(), "5 items worth 19 points");
    daemon.run(&["plugin", "remove", "--yes", "--purge", "example"]);
    assert_eq!(daemon.json(&["plugin", "list"]), json!([]));
    daemon.reject(&["example", "--help"]);
}
