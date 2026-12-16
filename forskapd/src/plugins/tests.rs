use super::*;
use crate::{config, secrets::FakeKeychain};
use forskap_api::admin::PluginErrorCode as Code;

fn manifest() -> Value {
    json!({
        "protocol":"v0", "name":"demo", "version":"1.0.1",
        "credentials":[{"name":"password","secret":true},{"name":"userid"}],
        "settings":{"team":{"help":"Team name","default":"main"}},
        "resources":[{"name":"items","keys":["id"],"fields":{"id":"string"},"search":["id"]}],
        "jobs":[{"name":"sync","handler":"fetch","interval_secs":60,
            "outputs":[{"resource":"items","mode":"replace"}]}],
        "commands":[
            {"path":["list"],"inputs":[{"name":"items","resource":"items"}]},
            {"path":["get"],"arguments":[
                {"name":"id","value":"ID","required":true,"completion":"items.id"},
                {"name":"userid","long":"userid","value":"USER","conflicts":"all"},
                {"name":"all","long":"all"}
            ]}
        ]
    })
}

fn artifact(manifest: Value) -> Value {
    module(manifest, false)
}

fn module(manifest: Value, probe_http: bool) -> Value {
    let mut bytes = b"\0asm\x01\0\0\0".to_vec();
    let mut section = |id, data: &[u8]| {
        bytes.push(id);
        let mut len = data.len();
        while len >= 128 {
            bytes.push(len as u8 | 128);
            len >>= 7;
        }
        bytes.push(len as u8);
        bytes.extend_from_slice(data);
    };
    section(1, b"\x02\x60\x04\x7f\x7f\x7f\x7f\x01\x7f\x60\0\0");
    section(
        2,
        b"\x02\x16wasi_snapshot_preview1\x08fd_write\0\0\x0aforskap_v1\x0dhttp_exchange\0\0",
    );
    section(3, &[1, 1]);
    section(5, &[1, 0, 1]);
    section(7, b"\x02\x06memory\x02\0\x06_start\0\x02");
    // The empty URL fails locally even when HTTP is granted.
    let request = br#"{"method":"GET","url":"","body":""}"#;
    let mut code = vec![1, 0, 0];
    if probe_http {
        // http_exchange(12, request.len(), 128, 512), discard the response.
        let len = request.len() as u8;
        code.extend([65, 12, 65, len, 65, 128, 1, 65, 128, 4, 16, 1, 26]);
    }
    // fd_write(1, 0, 1, 8) writes the fixed fetch reply.
    code.extend([65, 1, 65, 0, 65, 1, 65, 8, 16, 0, 26, 11]);
    code[1] = (code.len() - 2) as u8;
    section(10, &code);
    let reply = br#"{"result":{"resources":{"items":[{"id":"one"}]}}}"#;
    let start = 12 + request.len();
    let mut data = vec![1, 0, 65, 0, 11, (start + reply.len()) as u8];
    for word in [start as u32, reply.len() as u32, 0] {
        data.extend(word.to_le_bytes());
    }
    data.extend(request);
    data.extend(reply);
    section(11, &data);
    let mut descriptor = b"\x10forskap.manifest".to_vec();
    descriptor.extend(manifest.to_string().bytes());
    section(0, &descriptor);
    json!({"artifact":STANDARD.encode(&bytes),"revision":wasm::digest(&bytes),"approve":true})
}

fn open(db: &Database, keychain: Keychain) -> Result<Arc<Registry>> {
    Registry::open(db, keychain, Arc::new(RwLock::new(config::defaults())))
}

impl Registry {
    pub(super) async fn reviewed(
        &self,
        action: &str,
        name: &str,
        mut options: Value,
    ) -> Result<Value> {
        if options.get("guard").is_none() {
            let review = if action == "remove" {
                "removal_info"
            } else {
                "link_info"
            };
            options["guard"] = self.manage(review, name, json!({})).await?["guard"].clone();
        }
        self.manage(action, name, options).await
    }

    pub(super) async fn install_fixture(&self, name: &str, mut options: Value) -> Result<Value> {
        let preview = self
            .manage("preview", "", json!({"artifact": options["artifact"]}))
            .await?;
        options["approval"] = preview["approval"].clone();
        self.manage("install", name, options).await
    }
}

async fn installed() -> Result<Arc<Registry>> {
    let db = Database::builder(tempfile::tempdir().unwrap().keep())
        .temporary(true)
        .open()?;
    let r = open(&db, Keychain::Fake(Default::default()))?;
    r.install_fixture("demo", artifact(manifest())).await?;
    Ok(r)
}

fn configure(r: &Registry, options: Value) {
    r.config.write().unwrap().plugins =
        Some(serde_json::from_value(json!({"demo":options})).unwrap());
}

async fn login(r: &Registry, user: &str) -> Result<Value> {
    r.reviewed(
        "login",
        "demo",
        json!({"credentials":{"userid":user,"password":"secret"}}),
    )
    .await
}

async fn list(r: &Registry, refresh: bool) -> Result<Value> {
    let options = json!({"refresh":refresh,"offline":!refresh});
    let (Outcome::Result(data), _) = r
        .invoke("demo", &["list".into()], json!({}), options)
        .await?
    else {
        panic!("queued a read")
    };
    Ok(data)
}

fn rejected<T: std::fmt::Debug>(result: Result<T>, code: Code) {
    let error = result.unwrap_err();
    assert_eq!(error.code(), code, "{error:?}");
}

#[tokio::test]
async fn failed_installs_leave_the_approved_artifact_intact() -> Result<()> {
    let r = installed().await?;
    let original = r.describe("demo")?;
    let mut update = manifest();
    update["version"] = json!("1.0.2");
    let mut approved = artifact(update);
    let preview = r
        .manage("preview", "", json!({"artifact":approved["artifact"]}))
        .await?;
    approved["approval"] = preview["approval"].clone();
    assert_eq!(preview["revision"], approved["revision"]);
    assert_eq!(preview["descriptor"]["version"], "1.0.2");

    for bad in [
        json!({}),
        json!({"artifact":"!"}),
        json!({"artifact":STANDARD.encode(b"\0asm\x01\0\0\0")}),
        artifact(json!({"protocol":"v1"})),
        artifact(json!({"unknown":true})),
    ] {
        assert!(r.manage("preview", "", bad.clone()).await.is_err());
        assert!(r.manage("install", "demo", bad).await.is_err());
    }
    for (field, value) in [("approve", json!(false)), ("revision", json!(original.1))] {
        let mut bad = approved.clone();
        bad[field] = value;
        assert!(r.manage("install", "demo", bad).await.is_err());
    }
    let wrong_name = r.manage("install", "other", approved.clone()).await;
    rejected(wrong_name, Code::approval_required);
    assert_eq!(r.describe("demo")?, original);
    assert_eq!(open(&r.db, r.keychain.clone())?.describe("demo")?, original);
    r.manage("install", "demo", approved).await?;
    assert_eq!(r.describe("demo")?.0["version"], "1.0.2");
    // A valid but unapproved rollback on disk must not load at startup.
    let old = artifact(manifest());
    r.artifacts
        .insert("demo", decode(old["artifact"].as_str().unwrap())?)?;
    assert!(open(&r.db, r.keychain.clone())?.list().is_empty());
    Ok(())
}

#[tokio::test]
async fn namespace_and_command_collisions_are_rejected_before_activation() -> Result<()> {
    let r = installed().await?;
    for name in ["auth", "issue", "plugin", "../demo"] {
        let mut m = manifest();
        m["name"] = json!(name);
        rejected(
            r.manage("install", name, artifact(m)).await,
            Code::invalid_manifest,
        );
    }
    for path in [json!(["get"]), json!(["get", "item"])] {
        let mut m = manifest();
        m["commands"][0]["path"] = path;
        assert!(r.manage("install", "demo", artifact(m)).await.is_err());
    }
    for argument in [
        json!({"name":"offline", "long":"test"}),
        json!({"name":"id", "long":"another"}),
        json!({"name":"test", "long":"userid"}),
        json!({"name":"test", "long":"other", "conflicts":"unknown"}),
        json!({"name":"test"}),
    ] {
        let mut m = manifest();
        m["commands"][1]["arguments"]
            .as_array_mut()
            .unwrap()
            .push(argument);
        assert!(r.manage("install", "demo", artifact(m)).await.is_err());
    }
    assert_eq!(r.list().len(), 1);
    Ok(())
}

#[tokio::test]
async fn external_calls_cannot_bypass_argument_or_identity_checks() -> Result<()> {
    let r = installed().await?;
    login(&r, "alice").await?;
    let path = ["get".into()];
    let good = json!({"id":"one","userid":"alice","all":false});
    r.invoke("demo", &path, good.clone(), json!({})).await?;
    for (args, reason) in [
        (json!([]), Code::invalid_arguments),
        (json!({}), Code::invalid_arguments),
        (json!({"id":1}), Code::invalid_arguments),
        (json!({"id":"one","other":true}), Code::invalid_arguments),
        (json!({"id":"one","all":"true"}), Code::invalid_arguments),
        (
            json!({"id":"one","userid":"alice","all":true}),
            Code::invalid_arguments,
        ),
        (json!({"id":"one","userid":"bob"}), Code::account_mismatch),
    ] {
        rejected(r.invoke("demo", &path, args, json!({})).await, reason);
    }
    for (options, reason) in [
        (json!({"revision":"stale"}), Code::stale_descriptor),
        (json!({"refresh":"yes"}), Code::invalid_arguments),
        (json!({"ofline":true}), Code::invalid_arguments),
        (json!({"offline":true}), Code::invalid_arguments),
        (
            json!({"offline":true,"refresh":true}),
            Code::invalid_arguments,
        ),
    ] {
        rejected(r.invoke("demo", &path, good.clone(), options).await, reason);
    }
    let private = r
        .invoke("demo", &["fetch".into()], json!({}), json!({}))
        .await;
    rejected(private, Code::unknown_command);
    Ok(())
}

#[tokio::test]
async fn only_declared_and_granted_origins_enable_http() -> Result<()> {
    let r = installed().await?;
    let mut m = manifest();
    m["origins"] = json!(["https://demo.invalid"]);
    r.install_fixture("demo", module(m, true)).await?;
    login(&r, "alice").await?;
    configure(
        &r,
        json!({"permissions":{"network":["https://other.invalid"]}}),
    );
    rejected(list(&r, true).await, Code::permission_denied);
    configure(
        &r,
        json!({"permissions":{"network":["https://demo.invalid"]}}),
    );
    list(&r, true).await?;
    Ok(())
}

#[tokio::test]
async fn grants_and_keyring_identity_are_rechecked_on_every_refresh() -> Result<()> {
    let r = installed().await?;
    let Keychain::Fake(fake) = &r.keychain else {
        unreachable!()
    };
    for credentials in [
        json!({"userid":"a"}),
        json!({"userid":" ","password":"p"}),
        json!({"userid":"a","password":"p","extra":"x"}),
    ] {
        let options = json!({"credentials":credentials});
        assert!(r.reviewed("login", "demo", options).await.is_err());
    }
    assert_eq!(fake.asked(), 0);
    login(&r, "alice").await?;
    let rows = list(&r, true).await?;
    fake.lock();
    configure(&r, json!({"permissions":{"credentials":["userid"]}}));
    rejected(list(&r, true).await, Code::permission_denied);
    configure(
        &r,
        json!({"permissions":{"credentials":["userid","password"]}}),
    );
    rejected(list(&r, true).await, Code::keychain_locked);
    assert_eq!(
        r.status("demo")?.plugins[0].jobs[0].error_code,
        Some(Code::keychain_locked)
    );
    assert_eq!(fake.asked(), 1);
    assert_eq!(list(&r, false).await?, rows);
    assert!(login(&r, "bob").await.is_err());
    assert!(r.reviewed("logout", "demo", json!({})).await.is_err());
    fake.unlock();
    let source = r.get("demo")?;
    assert_eq!(source.installation.account.as_deref(), Some("alice"));
    auth::store(
        &r.keychain,
        &source.installation.id,
        &json!({"userid":"bob","password":"other"}),
    )
    .await?;
    rejected(list(&r, true).await, Code::account_mismatch);
    assert_eq!(list(&r, false).await?, rows);
    Ok(())
}

#[tokio::test]
async fn plugin_and_job_failure_codes_survive_reopening() -> Result<()> {
    let r = installed().await?;
    rejected(r.describe("missing"), Code::unknown_plugin);
    rejected(list(&r, false).await, Code::login_required);
    assert_eq!(
        r.status("demo")?.plugins[0].error_code,
        Some(Code::login_required)
    );
    login(&r, "alice").await?;
    configure(&r, json!({"permissions":{"credentials":[]}}));
    rejected(list(&r, true).await, Code::permission_denied);
    let reopened = open(&r.db, r.keychain.clone())?;
    let status = reopened.status("demo")?;
    assert_eq!(
        status.plugins[0].jobs[0].error_code,
        Some(Code::permission_denied)
    );
    rejected(list(&reopened, false).await, Code::sync_failed);
    list(&reopened, true).await?;
    assert!(
        reopened.status("demo")?.plugins[0].jobs[0]
            .error_code
            .is_none()
    );
    Ok(())
}

#[tokio::test]
async fn restart_and_removal_preserve_only_retained_data() -> Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let keychain = Keychain::Fake(Arc::new(FakeKeychain::default()));
    let reopen = || open(&Database::builder(dir.path()).open()?, keychain.clone());
    let r = reopen()?;
    r.install_fixture("demo", artifact(manifest())).await?;
    login(&r, "alice").await?;
    let id = r.get("demo")?.installation.id.clone();
    let rows = list(&r, true).await?;
    assert_eq!(rows, json!({"items":[{"id":"one"}]}));
    r.manage("disable", "demo", json!({})).await?;
    drop(r);

    let r = reopen()?;
    assert_eq!(r.list()[0]["enabled"], false);
    rejected(list(&r, false).await, Code::plugin_disabled);
    r.manage("enable", "demo", json!({})).await?;
    assert_eq!(r.get("demo")?.installation.id, id);
    assert_eq!(list(&r, false).await?, rows);
    r.reviewed("remove", "demo", json!({})).await?;
    assert!(r.artifacts.get("demo")?.is_none());
    drop(r);

    let r = reopen()?;
    assert!(r.list().is_empty());
    assert_eq!(auth::load(&keychain, &id).await?["userid"], "alice");
    r.install_fixture("demo", artifact(manifest())).await?;
    assert_eq!(list(&r, false).await?, rows);
    r.reviewed("remove", "demo", json!({"purge":true,"credentials":true}))
        .await?;
    assert!(auth::load(&keychain, &id).await.is_err());
    r.install_fixture("demo", artifact(manifest())).await?;
    login(&r, "alice").await?;
    rejected(list(&r, false).await, Code::missing_coverage);
    Ok(())
}

#[tokio::test]
async fn late_fetch_cannot_commit_after_login_or_grant_revocation() -> Result<()> {
    let r = installed().await?;
    login(&r, "alice").await?;
    let bob = json!({"guard": info(&r).await?["guard"], "credentials":{"userid":"bob","password":"secret"}});
    // Queue Bob first, then let the fetch snapshot Alice before releasing the lock.
    let admin = r.administration.lock().await;
    let (changed, late, ()) =
        tokio::join!(biased; r.manage("login", "demo", bob), list(&r, true), async { drop(admin) });
    changed?;
    rejected(late, Code::superseded);
    rejected(list(&r, false).await, Code::missing_coverage);
    login(&r, "alice").await?;
    rejected(list(&r, false).await, Code::missing_coverage);

    let admin = r.administration.lock().await;
    let (late, ()) = tokio::join!(biased; list(&r, true), async {
        configure(&r, json!({"permissions":{"credentials":[]}}));
        drop(admin);
    });
    rejected(late, Code::superseded);
    let status = r.status("demo")?;
    let job = &status.plugins[0].jobs[0];
    assert_eq!(job.last_success, 0);
    assert_eq!(job.failures, 0);
    configure(&r, json!({}));
    list(&r, true).await?;
    Ok(())
}

#[tokio::test]
async fn account_and_setting_changes_isolate_reads_and_discovery() -> Result<()> {
    let r = installed().await?;
    login(&r, "alice").await?;
    let alice = r.get("demo")?;
    let rows = list(&r, true).await?;
    let values = || r.complete("demo", &json!({"field":"items.id"}));
    assert_eq!(values()?["values"], json!(["one"]));
    assert!(r.complete("demo", &json!({"field":"items.other"})).is_err());
    login(&r, "bob").await?;
    assert!(!Arc::ptr_eq(
        &alice.cookies(None),
        &r.get("demo")?.cookies(None)
    ));
    rejected(list(&r, false).await, Code::missing_coverage);
    assert_eq!(values()?["values"], json!([]));
    assert_eq!(r.search(&json!({"query":"one"}))?["results"], json!([]));
    r.reviewed("logout", "demo", json!({})).await?;
    assert!(
        auth::load(&r.keychain, &alice.installation.id)
            .await
            .is_err()
    );
    assert!(values().is_err());
    login(&r, "alice").await?;
    assert_eq!(list(&r, false).await?, rows);
    configure(
        &r,
        json!({"settings":{"team":"other"},"sync":{"sync":{"interval_secs":90}}}),
    );
    assert_eq!(r.status("demo")?.plugins[0].jobs[0].interval_secs, 90);
    rejected(list(&r, false).await, Code::missing_coverage);
    configure(&r, json!({"settings":{"team":true}}));
    rejected(list(&r, false).await, Code::invalid_configuration);
    Ok(())
}

#[tokio::test]
async fn account_arguments_are_explicit_and_independent_of_login_field_names() -> Result<()> {
    let r = installed().await?;
    login(&r, "alice").await?;
    let mut m = manifest();
    m["commands"][1]["account_arg"] = json!("id");
    r.install_fixture("demo", artifact(m.clone())).await?;
    let get = |id: &str| json!({"id":id,"userid":"another"});
    let path = ["get".into()];
    r.invoke("demo", &path, get("alice"), json!({})).await?;
    rejected(
        r.invoke("demo", &path, get("bob"), json!({})).await,
        Code::account_mismatch,
    );
    m["commands"][1]["account_arg"] = json!("");
    r.install_fixture("demo", artifact(m)).await?;
    r.invoke("demo", &path, get("bob"), json!({})).await?;
    Ok(())
}

#[test]
fn action_manifest_rejects_mixed_handlers_and_undeclared_effects() {
    let mut m = manifest();
    m["commands"][1]["action"] =
        json!({"execute":"save","version":1,"queue":true,"refresh":["sync"],"upsert":["items"]});
    let valid =
        |m: Value| forskap_plugin::validate_manifest(&serde_json::from_value(m).unwrap()).is_ok();
    assert!(valid(m.clone()));
    for (key, value) in [
        ("execute", json!("")),
        ("prepare", json!("bad name")),
        ("version", json!(0)),
        ("refresh", json!(["items"])),
        ("upsert", json!(["other"])),
        ("refresh", json!(["sync", "sync"])),
    ] {
        let mut bad = m.clone();
        bad["commands"][1]["action"][key] = value;
        assert!(!valid(bad));
    }
    for (key, value) in [
        ("schema_version", json!(0)),
        ("account_arg", json!("all")),
        ("handler", json!("query")),
    ] {
        let mut bad = m.clone();
        bad["commands"][1][key] = value;
        assert!(!valid(bad));
    }
    m["credentials"][0]["stored"] = json!(true);
    assert!(!valid(m.clone()));
    m["authenticate"] = json!("login");
    assert!(valid(m));
}

const LOGIN_ID: &str = "0123456789abcdef0123456789abcdef";

async fn info(r: &Registry) -> Result<Value> {
    r.manage("link_info", "demo", json!({})).await
}

fn link_options(review: &Value, prefer: &str, account: &str) -> Value {
    json!({"guard":review["guard"],"login_id":LOGIN_ID,"prefer":prefer,"account":account})
}

#[tokio::test]
async fn dry_run_can_link_without_credentials_and_recover_a_lost_reply() -> Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::builder(dir.path()).open()?;
    let r = open(&db, Keychain::disabled())?;
    let mut m = manifest();
    m["credentials"] = json!([]);
    r.install_fixture("demo", artifact(m.clone())).await?;
    let before = info(&r).await?;
    assert_eq!(before["login_id"], "");
    assert_eq!(before["binding"], "");
    let options = link_options(&before, "none", "");
    r.manage("link", "demo", options.clone()).await?;
    let recovered = info(open(&db, r.keychain.clone())?.as_ref()).await?;
    assert_eq!(recovered["login_id"], LOGIN_ID);
    assert_ne!(recovered["binding"], "");
    assert_eq!(recovered["account"], "");
    assert_eq!(recovered["revision"], before["revision"]);
    assert_ne!(recovered["guard"], before["guard"]);
    rejected(
        r.manage("link", "demo", options).await,
        Code::stale_descriptor,
    );
    let public = serde_json::to_string(&r.enabled_descriptor("demo")?)?;
    assert!(!public.contains(LOGIN_ID));
    assert!(!public.contains(recovered["binding"].as_str().unwrap()));
    let path = ["get".into()];
    for revision in [&recovered["revision"], &recovered["guard"]] {
        r.invoke(
            "demo",
            &path,
            json!({"id":"1"}),
            json!({"revision":revision}),
        )
        .await?;
    }
    rejected(
        r.invoke(
            "demo",
            &path,
            json!({"id":"1"}),
            json!({"revision":before["guard"]}),
        )
        .await,
        Code::stale_descriptor,
    );
    r.manage("disable", "demo", json!({})).await?;
    rejected(r.enabled_descriptor("demo"), Code::plugin_disabled);
    rejected(
        r.invoke(
            "demo",
            &path,
            json!({"id":"1"}),
            json!({"revision":recovered["guard"]}),
        )
        .await,
        Code::plugin_disabled,
    );
    r.manage("enable", "demo", json!({})).await?;
    m["version"] = json!("1.0.2");
    r.install_fixture("demo", artifact(m)).await?;
    let upgraded = info(&r).await?;
    assert_eq!(upgraded["binding"], recovered["binding"]);
    assert_ne!(upgraded["guard"], recovered["guard"]);
    rejected(
        r.manage("unlink", "demo", json!({"guard":recovered["guard"]}))
            .await,
        Code::stale_descriptor,
    );
    r.manage("unlink", "demo", json!({"guard":upgraded["guard"]}))
        .await?;
    assert_eq!(r.keychain.refused(), 0);
    Ok(())
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn shared_login_changes_pin_cached_reads_and_reject_stale_reviews() -> Result<()> {
    use crate::secrets::Unlock;
    let r = installed().await?;
    let Keychain::Fake(fake) = &r.keychain else {
        unreachable!()
    };
    let mut m = manifest();
    m["origins"] = json!(["https://demo.invalid"]);
    r.install_fixture("demo", artifact(m.clone())).await?;
    let empty = info(&r).await?;
    let link = link_options(&empty, "none", "");
    assert_eq!(empty["network"], m["origins"]);
    configure(&r, json!({"permissions":{"network":[]}}));
    let restricted = info(&r).await?;
    assert_eq!(restricted["network"], json!([]));
    rejected(
        r.manage("link", "demo", link.clone()).await,
        Code::stale_descriptor,
    );
    rejected(
        r.reviewed("login", "demo", json!({"guard":empty["guard"]}))
            .await,
        Code::stale_descriptor,
    );
    assert_eq!(fake.asked(), 0);
    configure(&r, json!({}));
    let linked = r.manage("link", "demo", link).await?;
    assert_eq!(linked["account"], "");
    rejected(list(&r, false).await, Code::login_required);
    let credentials = json!({"userid":"alice","password":"fixture"});
    let options = json!({"credentials":credentials,"guard":linked["guard"]});
    r.reviewed("login", "demo", options.clone()).await?;
    rejected(
        r.reviewed("login", "demo", options).await,
        Code::stale_descriptor,
    );
    let alice = info(&r).await?;
    assert_eq!(alice["binding"], linked["binding"]);
    let shared = shared::Entry::new(&r.keychain, "demo", LOGIN_ID)?;
    let stored = shared.read(Unlock::Never).await?.unwrap();
    assert_eq!(stored.account, "alice");
    assert_eq!(stored.credentials, credentials);
    let rows = list(&r, true).await?;
    fake.lock();
    assert_eq!(list(&r, false).await?, rows);
    rejected(list(&r, true).await, Code::keychain_locked);
    assert_eq!(info(&r).await?, alice);
    fake.unlock();
    login(&r, "bob").await?;
    rejected(list(&r, false).await, Code::missing_coverage);
    let stale = json!({"revision":alice["guard"],"offline":true});
    rejected(
        r.invoke("demo", &["list".into()], json!({}), stale).await,
        Code::stale_descriptor,
    );
    rejected(
        r.reviewed("logout", "demo", json!({"guard":alice["guard"]}))
            .await,
        Code::stale_descriptor,
    );
    assert_eq!(shared.read(Unlock::Never).await?.unwrap().account, "bob");
    r.reviewed("logout", "demo", json!({})).await?;
    assert!(shared.read(Unlock::Never).await?.is_none());
    assert_eq!(info(&r).await?["binding"], linked["binding"]);
    login(&r, "alice").await?;
    assert_ne!(info(&r).await?["guard"], alice["guard"]);
    assert_eq!(list(&r, false).await?, rows);
    m["origins"] = json!(["https://elsewhere.invalid"]);
    rejected(
        r.install_fixture("demo", artifact(m)).await,
        Code::invalid_configuration,
    );
    r.reviewed("remove", "demo", json!({})).await?;
    r.install_fixture("demo", artifact(manifest())).await?;
    assert_eq!(info(&r).await?["binding"], "");
    rejected(list(&r, false).await, Code::login_required);
    assert!(shared.read(Unlock::Never).await?.is_some());
    Ok(())
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn choosing_standalone_preserves_the_unselected_login() -> Result<()> {
    use crate::secrets::Unlock;
    let r = installed().await?;
    login(&r, "alice").await?;
    let id = r.get("demo")?.installation.id.clone();
    let original = info(&r).await?;
    let request = link_options(&original, "standalone", "bob");
    for id in ["../other", "ABCDEF0123456789abcdef0123456789"] {
        let mut bad = request.clone();
        bad["login_id"] = json!(id);
        rejected(r.manage("link", "demo", bad).await, Code::invalid_arguments);
    }
    let payload = json!({"version":1,"plugin":"demo","account":"bob",
        "credentials":{"userid":"bob","password":"fixture"},"generation":"a".repeat(32)});
    for (field, value) in [
        ("plugin", json!("other")),
        ("version", json!(2)),
        ("account", json!("alice")),
        ("generation", json!("bad")),
        (
            "credentials",
            json!({"userid":"alice","password":"fixture"}),
        ),
    ] {
        let mut bad = payload.clone();
        bad[field] = value;
        r.keychain
            .store_shared(LOGIN_ID, serde_json::to_vec(&bad)?, Unlock::Never)
            .await?;
        assert!(r.manage("link", "demo", request.clone()).await.is_err());
        assert_eq!(info(&r).await?, original);
    }
    r.keychain
        .store_shared(LOGIN_ID, serde_json::to_vec(&payload)?, Unlock::Never)
        .await?;
    for preference in ["none", "daemon"] {
        assert!(
            r.manage("link", "demo", link_options(&original, preference, "alice"))
                .await
                .is_err()
        );
    }
    let linked = r.manage("link", "demo", request).await?;
    assert_eq!(linked["account"], "bob");
    list(&r, true).await?;
    rejected(
        r.manage("unlink", "demo", json!({})).await,
        Code::stale_descriptor,
    );
    let detached = r
        .manage("unlink", "demo", json!({"guard":linked["guard"]}))
        .await?;
    assert_eq!(detached["binding"], "");
    assert_eq!(detached["account"], "");
    assert_eq!(auth::load(&r.keychain, &id).await?["userid"], "alice");
    let bytes = r
        .keychain
        .load_shared(LOGIN_ID, Unlock::Never)
        .await?
        .unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&bytes)?, payload);
    Ok(())
}

#[tokio::test]
async fn replacement_pins_login_and_only_purges_on_success() -> Result<()> {
    let r = installed().await?;
    login(&r, "alice").await?;
    let original = list(&r, true).await?;
    let mut m = manifest();
    m["version"] = json!("2.0.0");
    let mut request = artifact(m);
    let review = || r.manage("preview", "", json!({"artifact":request["artifact"]}));
    let preview = review().await?;
    assert_eq!(preview["upgrade"]["cache"], true);
    assert_eq!(list(&r, false).await?, original);
    let mut stale = request.clone();
    stale["approval"] = preview["approval"].clone();
    stale["purge"] = true.into();
    login(&r, "alice").await?;
    rejected(
        r.manage("install", "demo", stale).await,
        Code::approval_required,
    );
    let preview = review().await?;
    request["approval"] = preview["approval"].clone();
    request["purge"] = true.into();
    configure(&r, json!({"settings":{"unknown":true}}));
    assert!(r.manage("install", "demo", request.clone()).await.is_err());
    configure(&r, json!({}));
    assert_eq!(list(&r, false).await?, original);
    let cache = r.db.keyspace("plugin_cache_v0", Default::default)?;
    assert!(!cache.is_empty()?);
    r.manage("install", "demo", request).await?;
    assert!(cache.is_empty()?);
    rejected(list(&r, false).await, Code::missing_coverage);
    Ok(())
}

#[tokio::test]
async fn uninstall_cannot_bypass_the_credential_version_gate() -> Result<()> {
    let r = installed().await?;
    r.reviewed("remove", "demo", json!({})).await?;
    let mut m = manifest();
    m["credentials"] = json!([]);
    m["version"] = json!("1.10.0");
    assert!(matches!(
        r.install_fixture("demo", artifact(m)).await,
        Err(Error::InvalidArtifact(_))
    ));
    Ok(())
}

#[tokio::test]
async fn composite_accounts_isolate_cached_reads_and_accept_password_rotation() -> Result<()> {
    let r = installed().await?;
    let mut m = manifest();
    m["version"] = json!("2.0.0");
    m["credentials"] = json!([{"name":"tenant"},{"name":"user"},{"name":"password","secret":true}]);
    for invalid in [
        json!([]),
        json!(["tenant", "tenant"]),
        json!(["password"]),
        json!(["unknown"]),
    ] {
        m["identity"] = invalid;
        assert!(
            r.install_fixture("demo", artifact(m.clone()))
                .await
                .is_err()
        );
    }
    m["identity"] = json!(["user", "tenant"]);
    r.install_fixture("demo", artifact(m)).await?;
    let cases: Vec<Value> =
        serde_json::from_str(include_str!("../../../sdk/go/testdata/identities.json"))?;
    let mut rows = Value::Null;
    for (i, c) in cases.iter().chain([&cases[0]]).enumerate() {
        let options = json!({"credentials":{"tenant":c["tenant"],"user":c["user"],"password":format!("secret-{i}")}});
        rejected(
            r.manage("login", "demo", options.clone()).await,
            Code::stale_descriptor,
        );
        r.reviewed("login", "demo", options).await?;
        assert_eq!(info(&r).await?["account"], c["id"]);
        if i == 0 {
            rows = list(&r, true).await?;
        } else if i == cases.len() {
            assert_eq!(list(&r, false).await?, rows);
        } else {
            rejected(list(&r, false).await, Code::missing_coverage);
        }
    }
    Ok(())
}

#[test]
fn false_flag_defaults_never_conflict() -> Result<()> {
    let mut m = manifest();
    m["commands"][1]["arguments"][2]["default"] = json!("false");
    let m: Manifest = serde_json::from_value(m)?;
    let mut args = json!({"id":"1","userid":"alice"});
    validate::arguments(&m.commands[1], &mut args, &Default::default())?;
    assert_eq!(args["all"], false);
    Ok(())
}
