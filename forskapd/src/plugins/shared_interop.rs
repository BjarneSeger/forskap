//! Exercise both hosts against one disposable Linux Secret Service.
use super::{distribution::random_id, shared::Entry};
use crate::secrets::{Keychain, Unlock};
use serde_json::json;
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::process::{Command, Stdio};

#[tokio::test]
#[ignore = "requires Go 1.27, bubblewrap, dbus-run-session, gdbus and oo7-daemon"]
async fn secret_service_interop() {
    const PEER: &str = "FORSKAP_TEST_PEER";
    let Some(peer) = std::env::var_os(PEER) else {
        let home = tempfile::tempdir().unwrap();
        let peer = home.path().join("peer");
        assert!(
            Command::new("go")
                .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../sdk/go/standalone"))
                .args(["test", "-c", "-o"])
                .arg(&peer)
                .status()
                .unwrap()
                .success()
        );
        // oo7's PAM listener uses /run/user/<uid> regardless of XDG_RUNTIME_DIR.
        let uid = home.path().metadata().unwrap().uid();
        assert!(
            Command::new("bwrap")
                .args([
                    "--die-with-parent",
                    "--unshare-net",
                    "--ro-bind",
                    "/",
                    "/",
                    "--dev",
                    "/dev",
                    "--proc",
                    "/proc",
                    "--tmpfs",
                    "/tmp",
                    "--tmpfs",
                    "/run",
                    "--dir"
                ])
                .arg(format!("/run/user/{uid}"))
                .arg("--bind")
                .arg(home.path())
                .arg(home.path())
                .arg("dbus-run-session")
                .arg("--")
                .arg(std::env::current_exe().unwrap())
                .args([
                    "--ignored",
                    "--exact",
                    "plugins::shared_interop::secret_service_interop",
                    "--nocapture"
                ])
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap())
                .env("HOME", home.path())
                .env("XDG_RUNTIME_DIR", home.path())
                .env(PEER, peer)
                .status()
                .unwrap()
                .success()
        );
        return;
    };
    let mut service = Command::new("/usr/libexec/oo7-daemon")
        .arg("--login")
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    service
        .stdin
        .take()
        .unwrap()
        .write_all(b"fixture-password")
        .unwrap();
    assert!(
        Command::new("gdbus")
            .args([
                "wait",
                "--session",
                "--timeout",
                "10",
                "org.freedesktop.secrets"
            ])
            .status()
            .unwrap()
            .success()
    );
    let id = random_id().unwrap();
    let go = |step: &str| {
        assert!(
            Command::new(&peer)
                .arg("-test.run=^TestSecretServicePeer$")
                .env("FORSKAP_TEST_LOGIN_ID", &id)
                .env("FORSKAP_TEST_STEP", step)
                .status()
                .unwrap()
                .success()
        );
    };
    let entry = Entry::new(&Keychain::Os, "fixture", &id).unwrap();
    go("create");
    for step in ["rotate", "logout"] {
        let lock = entry.lock().await.unwrap();
        let old = entry.read(Unlock::Never).await.unwrap().unwrap();
        assert_eq!(old.account, "alice");
        assert_eq!(old.credentials, json!({"jwt":"from-go"}));
        entry
            .write("alice", json!({"jwt":"from-rust"}), Unlock::Never)
            .await
            .unwrap();
        drop(lock);
        go(step);
    }
    assert!(entry.read(Unlock::Never).await.unwrap().is_none());
    entry
        .write("alice", json!({"jwt":"from-rust"}), Unlock::Never)
        .await
        .unwrap();
    entry.delete().await.unwrap();
    go("deleted");
    let _ = service.kill();
    service.wait().unwrap();
}
