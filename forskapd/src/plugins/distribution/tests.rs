use std::{fs, sync::RwLock};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use fjall::Database;
use tempfile::TempDir;

use super::*;
use crate::{config, secrets::Keychain};

fn manifest(version: u32) -> Value {
    json!({"protocol":"v0","name":"demo","version":format!("1.0.{version}"),
        "commands":[{"path":["ping"],"handler":"ping","result":{"ok":"bool"}}]})
}

// A WASI command that writes a fixed query result through fd_write.
fn module(manifest: Value) -> Vec<u8> {
    let mut bytes = b"\0asm\x01\0\0\0".to_vec();
    let mut section = |id, data: &[u8]| {
        bytes.push(id);
        let mut size = data.len();
        while size >= 128 {
            bytes.push(size as u8 | 128);
            size >>= 7;
        }
        bytes.push(size as u8);
        bytes.extend(data);
    };
    section(1, b"\x02\x60\x04\x7f\x7f\x7f\x7f\x01\x7f\x60\0\0");
    section(2, b"\x01\x16wasi_snapshot_preview1\x08fd_write\0\0");
    section(3, &[1, 1]);
    section(5, &[1, 0, 1]);
    section(7, b"\x02\x06memory\x02\0\x06_start\0\x01");
    section(10, &[1, 13, 0, 65, 1, 65, 0, 65, 1, 65, 8, 16, 0, 26, 11]);
    let reply = br#"{"result":{"ok":true}}"#;
    let mut data = vec![1, 0, 65, 0, 11, 12 + reply.len() as u8];
    for word in [12, reply.len() as u32, 0] {
        data.extend(word.to_le_bytes());
    }
    data.extend(reply);
    section(11, &data);
    let mut descriptor = b"\x10forskap.manifest".to_vec();
    descriptor.extend(manifest.to_string().bytes());
    section(0, &descriptor);
    bytes
}

struct Fixture {
    r: Arc<Registry>,
    path: PathBuf,
    _dir: TempDir,
}

impl Fixture {
    fn new() -> Result<Self> {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::builder(dir.path().join("db")).open()?;
        let path = dir.path().join("demo.wasm");
        fs::write(&path, module(manifest(1))).unwrap();
        let r = Registry::open(
            &db,
            Keychain::Fake(Default::default()),
            Arc::new(RwLock::new(config::defaults())),
        )?;
        let f = Self { r, path, _dir: dir };
        f.configure(json!({"path": f.path, "automatic":true}));
        Ok(f)
    }

    fn configure(&self, source: Value) {
        self.r.config.write().unwrap().plugins =
            Some(serde_json::from_value(json!({"demo":{"source":source}})).unwrap());
    }

    async fn automatic(&self) -> Result<Value> {
        self.r.stage("update", "demo", None).await
    }

    async fn preview(&self, action: &str) -> Result<Value> {
        self.r.manage(action, "demo", json!({})).await
    }

    async fn accept(&self, action: &str, preview: &Value) -> Result<Value> {
        let approval = json!({
            "approve": true,
            "revision": preview["revision"],
            "approval": preview["approval"]
        });
        self.r.manage(action, "demo", approval).await
    }

    async fn confirm(&self, action: &str) -> Result<Value> {
        self.accept(action, &self.preview(action).await?).await
    }
}

#[tokio::test]
async fn bad_updates_preserve_a_runnable_installation_across_restart() -> Result<()> {
    let f = Fixture::new()?;
    f.automatic().await?;
    let original = f.r.describe("demo")?;
    let mut wrong = manifest(2);
    wrong["name"] = json!("other");
    let mut unsupported = manifest(2);
    unsupported["protocol"] = json!("v1");
    let rename = |symbol: &[u8]| {
        let mut bytes = module(manifest(2));
        let offset = bytes
            .windows(symbol.len())
            .position(|s| s == symbol)
            .unwrap();
        bytes[offset] = b'x';
        bytes
    };
    let mut huge = module(manifest(2));
    let offset = huge.windows(5).position(|w| w == [5, 3, 1, 0, 1]).unwrap();
    // Request 2049 Wasm pages, one above the limit.
    huge.splice(offset..offset + 5, [5, 4, 1, 0, 0x81, 0x10]);
    let mut wide = manifest(2);
    wide["jobs"] = json!([{"name":"sync","handler":"fetch","window_days":u32::MAX,"interval_secs":1,
        "outputs":[{"resource":"items","mode":"replace"}]}]);
    wide["resources"] = json!([{"name":"items","keys":["id"],"fields":{"id":"string"}}]);
    for bad in [
        huge,
        module(wide),
        module(manifest(2))[..25].to_vec(),
        module(wrong),
        module(unsupported),
        rename(b"_start"),
        rename(b"fd_write"),
        rename(b"memory"),
    ] {
        fs::write(&f.path, &bad).unwrap();
        assert!(f.automatic().await.is_err());
        let upload = json!({"artifact": STANDARD.encode(&bad),
            "approve": true, "revision": wasm::digest(&bad)});
        assert!(f.r.manage("install", "demo", upload).await.is_err());
        assert_eq!(f.r.describe("demo")?, original);
    }
    fs::write(&f.path, module(manifest(2))).unwrap();
    f.configure(json!({"path":f.path,"sha256":"0".repeat(64)}));
    assert!(matches!(
        f.preview("update").await,
        Err(Error::InvalidArtifact(_))
    ));
    let r = Registry::open(&f.r.db, f.r.keychain.clone(), f.r.config.clone())?;
    assert_eq!(r.describe("demo")?, original);
    assert_eq!(
        r.invoke("demo", &["ping".into()], json!({}), json!({}))
            .await?
            .0,
        crate::plugins::Outcome::Result(json!({"ok":true}))
    );
    Ok(())
}

#[tokio::test]
async fn approval_covers_source_revision_grants_and_installation_generation() -> Result<()> {
    let f = Fixture::new()?;
    f.configure(json!({"path":f.path}));
    assert!(matches!(f.automatic().await, Err(Error::ApprovalRequired)));
    let preview = f.preview("update").await?;
    assert!(f.r.list().is_empty());
    assert!(preview["previous"].is_null());
    assert_eq!(preview["descriptor"]["name"], "demo");
    assert_eq!(preview["warnings"].as_array().unwrap().len(), 1);
    let other = f.path.with_extension("other");
    fs::copy(&f.path, &other).unwrap();
    f.configure(json!({"path":other}));
    assert!(matches!(
        f.accept("update", &preview).await,
        Err(Error::ApprovalRequired)
    ));
    f.configure(json!({"path":f.path}));
    fs::write(&f.path, module(manifest(2))).unwrap();
    assert!(matches!(
        f.accept("update", &preview).await,
        Err(Error::ApprovalRequired)
    ));
    let revision = wasm::digest(&module(manifest(2)));
    f.configure(json!({"path":f.path,"sha256":revision}));
    let preview = f.preview("update").await?;
    assert_eq!(preview["warnings"], json!([]));
    f.accept("update", &preview).await?;
    assert!(matches!(
        f.accept("update", &preview).await,
        Err(Error::ApprovalRequired)
    ));
    let preview = f.preview("update").await?;
    assert_eq!(preview["previous"]["version"], "1.0.2");
    f.r.config
        .write()
        .unwrap()
        .plugins
        .as_mut()
        .unwrap()
        .get_mut("demo")
        .unwrap()
        .permissions
        .credentials = Some(vec![]);
    assert!(matches!(
        f.accept("update", &preview).await,
        Err(Error::ApprovalRequired)
    ));
    Ok(())
}

#[tokio::test]
async fn unattended_updates_never_inherit_grants_from_another_source_or_version() -> Result<()> {
    let f = Fixture::new()?;
    let mut network = manifest(1);
    network["origins"] = json!(["https://example.invalid"]);
    fs::write(&f.path, module(network.clone())).unwrap();
    assert!(matches!(f.automatic().await, Err(Error::ApprovalRequired)));
    f.confirm("update").await?;
    let mut credentials = network.clone();
    credentials["credentials"] = json!([{"name":"password","secret":true}]);
    fs::write(&f.path, module(credentials)).unwrap();
    assert!(matches!(f.automatic().await, Err(Error::ApprovalRequired)));
    fs::write(&f.path, module(manifest(2))).unwrap();
    f.automatic().await?;
    fs::write(&f.path, module(network)).unwrap();
    assert!(matches!(f.automatic().await, Err(Error::ApprovalRequired)));
    assert_eq!(f.r.describe("demo")?.0["version"], "1.0.2");
    let other = f.path.with_extension("other");
    fs::write(&other, module(manifest(3))).unwrap();
    f.configure(json!({"path":other, "automatic":true}));
    assert!(matches!(f.automatic().await, Err(Error::ApprovalRequired)));
    f.confirm("update").await?;
    let local = module(manifest(1));
    f.r.install_fixture(
        "demo",
        json!({"artifact":STANDARD.encode(&local),
        "approve":true,"revision":wasm::digest(&local)}),
    )
    .await?;
    assert!(matches!(f.automatic().await, Err(Error::ApprovalRequired)));
    assert_eq!(
        f.preview("rollback").await?["descriptor"]["version"],
        "1.0.3"
    );
    Ok(())
}

#[tokio::test]
async fn rollback_survives_restart_checks_bytes_and_pauses_tracking() -> Result<()> {
    let f = Fixture::new()?;
    f.automatic().await?;
    let id = f.r.get("demo")?.installation.id.clone();
    f.r.manage("disable", "demo", json!({})).await?;
    fs::write(&f.path, module(manifest(2))).unwrap();
    f.automatic().await?;
    f.automatic().await?;
    let r = Registry::open(&f.r.db, f.r.keychain.clone(), f.r.config.clone())?;
    let preview = r.manage("rollback", "demo", json!({})).await?;
    assert_eq!(preview["descriptor"]["version"], "1.0.1");
    assert!(matches!(
        f.accept("update", &preview).await,
        Err(Error::ApprovalRequired)
    ));
    r.artifacts
        .insert(previous_key("demo"), module(manifest(9)))?;
    assert!(matches!(
        f.accept("rollback", &preview).await,
        Err(Error::InvalidArtifact(_))
    ));
    assert_eq!(r.describe("demo")?.0["version"], "1.0.2");
    r.artifacts
        .insert(previous_key("demo"), module(manifest(1)))?;
    f.accept("rollback", &preview).await?;
    assert!(matches!(f.automatic().await, Err(Error::ApprovalRequired)));
    let active = f.r.get("demo")?;
    assert_eq!(active.manifest.version, "1.0.1");
    assert!(!active.installation.enabled);
    assert_eq!(active.installation.id, id);
    f.confirm("update").await?;
    assert_eq!(f.r.describe("demo")?.0["version"], "1.0.2");
    Ok(())
}

#[tokio::test]
async fn removal_only_reinstalls_the_same_approved_artifact() -> Result<()> {
    let f = Fixture::new()?;
    f.automatic().await?;
    let id = f.r.get("demo")?.installation.id.clone();
    fs::write(&f.path, module(manifest(2))).unwrap();
    f.automatic().await?;
    assert!(f.r.will_reinstall("demo")?);
    f.r.reviewed("remove", "demo", json!({})).await?;
    assert!(f.r.artifacts.get(previous_key("demo"))?.is_none());
    fs::write(&f.path, module(manifest(3))).unwrap();
    assert!(matches!(f.automatic().await, Err(Error::ApprovalRequired)));
    fs::write(&f.path, module(manifest(2))).unwrap();
    let reopened = Registry::open(&f.r.db, f.r.keychain.clone(), f.r.config.clone())?;
    assert!(reopened.list().is_empty());
    reopened.start_distribution();
    tokio::time::timeout(Duration::from_secs(10), reopened.wake.notified())
        .await
        .expect("startup should reinstall the configured plugin");
    assert_eq!(reopened.get("demo")?.installation.id, id);
    assert!(
        reopened
            .manage("rollback", "demo", json!({}))
            .await
            .is_err()
    );
    Ok(())
}

#[test]
fn template_and_toml_keep_automatic_updates_opt_in() {
    use confique::Config as _;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs::write(
        &path,
        r#"
        [plugins.demo.source]
        path = "/opt/demo.wasm"
        [plugins.other.source]
        oci = "registry.invalid/plugins/other:stable"
        docker_auth = true
        token_hosts = ["login.invalid:443"]
        automatic = true
    "#,
    )
    .unwrap();
    let plugins = config::Config::builder()
        .file(path)
        .load()
        .unwrap()
        .plugins
        .unwrap();
    let local = plugins["demo"].source.as_ref().unwrap();
    assert!(!local.automatic);
    assert_eq!(local.label().unwrap(), "/opt/demo.wasm");
    let remote = plugins["other"].source.as_ref().unwrap();
    assert!(remote.unpinned() && remote.automatic);
    assert!(remote.docker_auth && remote.label().unwrap().contains("login.invalid:443"));
    let mut changed = remote.clone();
    changed.token_hosts.clear();
    assert_ne!(remote.identity().unwrap(), changed.identity().unwrap());
    changed.docker_auth = false;
    assert_ne!(remote.identity().unwrap(), changed.identity().unwrap());
    assert_eq!(
        changed.identity().unwrap(),
        fingerprint((&changed.path, &changed.oci, &changed.sha256)).unwrap()
    );
    let mut invalid = local.clone();
    invalid.docker_auth = true;
    assert!(invalid.label().is_err());
    assert!(config::template().contains("[plugins.example.source]"));
}

#[tokio::test]
async fn superseded_or_misconfigured_candidates_do_not_replace_the_rollback_slot() -> Result<()> {
    let f = Fixture::new()?;
    f.automatic().await?;
    fs::write(&f.path, module(manifest(2))).unwrap();
    f.automatic().await?;
    let saved = f.r.saved_installation("demo")?;
    let config = f.r.overrides("demo");
    let staged = Candidate::validate(module(manifest(3)), "demo", None, None)?.unwrap();
    f.r.manage("disable", "demo", json!({})).await?;
    let stage = Stage {
        action: "update",
        saved,
        config: config.clone(),
        source: "test".into(),
        approved_source: None,
        warnings: vec![],
    };
    let result = f.r.review(stage, staged, None).await;
    assert!(matches!(result, Err(Error::Superseded(_))));
    fs::write(&f.path, module(manifest(3))).unwrap();
    f.r.config.write().unwrap().plugins = Some(serde_json::from_value(json!({
        "demo":{"source": config.source, "settings":{"removed":true}}
    }))?);
    assert!(matches!(
        f.automatic().await,
        Err(Error::InvalidConfiguration(_))
    ));
    assert_eq!(f.r.describe("demo")?.0["version"], "1.0.2");
    assert_eq!(
        f.preview("rollback").await?["descriptor"]["version"],
        "1.0.1"
    );
    Ok(())
}

#[tokio::test]
async fn compatibility_markers_survive_skips_and_apply_in_both_directions() -> Result<()> {
    for (from, patch, to) in [
        ("0.8.1", "0.8.2", "0.10.0-rc.1"),
        ("1.0.0", "1.9.0", "3.0.0"),
    ] {
        let f = Fixture::new()?;
        let mut m = manifest(1);
        m["version"] = json!(from);
        m["compatibility"] = json!({"cache":1,"queue":1});
        let publish = |m: &Value| fs::write(&f.path, module(m.clone())).unwrap();
        publish(&m);
        f.automatic().await?;
        m["version"] = json!(patch);
        for key in ["cache", "queue", "login"] {
            let mut changed = m.clone();
            changed["compatibility"][key] = json!(2);
            publish(&changed);
            assert!(matches!(
                f.preview("update").await,
                Err(Error::InvalidArtifact(_))
            ));
        }
        publish(&m);
        f.automatic().await?;
        let session = || f.r.session(f.r.get("demo")?);
        let before = session()?;
        m["version"] = json!(to);
        m["compatibility"]["cache"] = json!(2);
        publish(&m);
        assert!(matches!(f.automatic().await, Err(Error::ApprovalRequired)));
        for action in ["update", "rollback"] {
            let preview = f.preview(action).await?;
            let plan = &preview["upgrade"];
            assert_eq!(plan["cache"], true);
            assert_eq!(plan["queue"], false);
            assert_eq!(plan["login"], false);
            f.accept(action, &preview).await?;
            let after = session()?;
            assert_ne!(before.scope, after.scope);
            assert_eq!(before.queue_scope, after.queue_scope);
        }
    }
    Ok(())
}

#[tokio::test]
async fn login_changes_override_explicit_reuse_and_require_a_breaking_release() -> Result<()> {
    let f = Fixture::new()?;
    let mut m = manifest(1);
    m["version"] = json!("0.1.0");
    m["compatibility"] = json!({"cache":1,"queue":1});
    m["credentials"] = json!([{"name":"user"},{"name":"password","secret":true}]);
    let publish = |m: &Value| fs::write(&f.path, module(m.clone())).unwrap();
    publish(&m);
    f.confirm("update").await?;
    f.r.reviewed(
        "login",
        "demo",
        json!({"credentials":{"user":"alice","password":"fixture"}}),
    )
    .await?;
    m["credentials"] = json!([{"name":"password","secret":true},{"name":"user","help":"Account"}]);
    m["version"] = json!("0.1.1+build");
    publish(&m);
    f.automatic().await?;
    assert_eq!(
        f.r.get("demo")?.installation.account.as_deref(),
        Some("alice")
    );

    m["credentials"] = json!([]);
    for version in ["0.1.1+other", "0.1.2-rc.1", "0.1.2"] {
        m["version"] = json!(version);
        publish(&m);
        assert!(matches!(
            f.preview("update").await,
            Err(Error::InvalidArtifact(_))
        ));
    }
    m["version"] = json!("0.2.0");
    publish(&m);
    assert!(matches!(f.automatic().await, Err(Error::ApprovalRequired)));
    let preview = f.preview("update").await?;
    assert_eq!(preview["upgrade"]["account"], "alice");
    for key in ["cache", "queue", "login"] {
        assert_eq!(preview["upgrade"][key], true);
    }
    f.accept("update", &preview).await?;
    assert_eq!(f.r.get("demo")?.installation.account, None);
    f.confirm("rollback").await?;
    assert!(matches!(
        f.r.session(f.r.get("demo")?),
        Err(Error::LoginRequired)
    ));
    Ok(())
}

#[tokio::test]
async fn corrupt_active_slot_can_only_restore_verified_rollback() -> Result<()> {
    let f = Fixture::new()?;
    f.automatic().await?;
    fs::write(&f.path, module(manifest(2))).unwrap();
    f.automatic().await?;
    f.r.artifacts.insert("demo", b"corrupt")?;
    let r = Registry::open(&f.r.db, f.r.keychain.clone(), f.r.config.clone())?;
    assert!(r.get("demo").is_err());
    let p = r.manage("rollback", "demo", json!({})).await?;
    r.manage(
        "rollback",
        "demo",
        json!({"approve":true,"approval":p["approval"],"revision":p["revision"]}),
    )
    .await?;
    assert_eq!(r.describe("demo")?.0["version"], "1.0.1");
    assert!(r.artifacts.get(previous_key("demo"))?.is_none());
    Ok(())
}

#[tokio::test]
async fn unrelated_namespace_does_not_block_administration() -> Result<()> {
    let f = Fixture::new()?;
    f.automatic().await?;
    let _busy = f.r.administer("busy").await;
    tokio::time::timeout(
        Duration::from_secs(2),
        f.r.manage("disable", "demo", json!({})),
    )
    .await
    .unwrap()?;
    assert!(!f.r.get("demo")?.installation.enabled);
    Ok(())
}
