use crate::{config, secrets::Keychain, wasm};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use fjall::Database;
use forskap_api::plugin::{QueueStatus, QueuedAction};
use std::sync::{Arc, RwLock};

use super::*;

#[test]
fn execution_requires_a_public_object_and_an_explicit_failure_class() {
    let cmd = Command::default();
    let credentials = [Credential {
        name: "jwt".into(),
        stored: true,
        ..Default::default()
    }];
    let parse = |output| classify(output, &cmd, &credentials);
    for output in [
        json!({}),
        json!({"result":null}),
        json!({"result":[]}),
        json!({"result":{"credentials":{"token":"private"}}}),
        json!({"result":{"items":[{"jwt":"private"}]}}),
        json!({"failure":"unknown","result":{}}),
        json!({"failure":"ambiguous"}),
    ] {
        assert!(matches!(parse(output), Err(Problem::Ambiguous)));
    }
    assert!(matches!(
        parse(json!({"failure":"retry"})),
        Err(Problem::Retry)
    ));
    assert!(matches!(
        parse(json!({"failure":"rejected"})),
        Err(Problem::Rejected)
    ));
    let success = parse(json!({"result":{"id":4},"credentials":{"token":"private"}})).unwrap();
    assert_eq!(success.result, json!({"id":4}));
    assert_eq!(success.credentials, Some(json!({"token":"private"})));
}

fn manifest() -> Value {
    json!({
        "protocol":"v0","name":"meals","version":"1.0.1",
        "commands":[{"path":["book"],"arguments":[{"name":"number","value":"INDEX","required":true}],
            "action":{"execute":"book","version":1,"queue":true},
            "result":{"ok":"bool"}}]
    })
}

fn open(path: &std::path::Path) -> Result<Arc<Registry>> {
    let db = Database::builder(path).open()?;
    Registry::open(
        &db,
        Keychain::Fake(Default::default()),
        Arc::new(RwLock::new(config::defaults())),
    )
}

// A WASI guest that only writes the given envelope to stdout.
async fn install(r: &Registry, manifest: Value, reply: Value) -> Result<()> {
    fn length(out: &mut Vec<u8>, mut n: usize) {
        while n >= 128 {
            out.push(n as u8 | 128);
            n >>= 7;
        }
        out.push(n as u8);
    }
    let mut bytes = b"\0asm\x01\0\0\0".to_vec();
    let mut section = |id, data: &[u8]| {
        bytes.push(id);
        length(&mut bytes, data.len());
        bytes.extend(data);
    };
    section(1, b"\x02\x60\x04\x7f\x7f\x7f\x7f\x01\x7f\x60\0\0");
    section(2, b"\x01\x16wasi_snapshot_preview1\x08fd_write\0\0");
    section(3, &[1, 1]);
    section(5, &[1, 0, 1]);
    section(7, b"\x02\x06memory\x02\0\x06_start\0\x01");
    section(10, &[1, 13, 0, 65, 1, 65, 0, 65, 1, 65, 8, 16, 0, 26, 11]);
    let response = serde_json::to_vec(&reply)?;
    let mut data = vec![1, 0, 65, 0, 11];
    length(&mut data, 12 + response.len());
    for word in [12, response.len() as u32, 0] {
        data.extend(word.to_le_bytes());
    }
    data.extend(response);
    section(11, &data);
    let mut descriptor = b"\x10forskap.manifest".to_vec();
    descriptor.extend(serde_json::to_vec(&manifest)?);
    section(0, &descriptor);
    let options =
        json!({"artifact":STANDARD.encode(&bytes),"revision":wasm::digest(&bytes),"approve":true});
    r.install_fixture(manifest["name"].as_str().unwrap(), options)
        .await?;
    Ok(())
}

async fn book(r: &Registry, offline: bool) -> Result<Value> {
    Ok(serde_json::to_value(
        r.invoke(
            "meals",
            &["book".into()],
            json!({"number":"1"}),
            json!({"offline":offline}),
        )
        .await?
        .0,
    )?)
}

fn queue(r: &Registry) -> Result<Vec<QueuedAction>> {
    let status: QueueStatus = serde_json::from_value(r.manage_queue("queue", "", &json!({}))?)?;
    Ok(status.items)
}

fn one(r: &Registry) -> Result<QueuedAction> {
    let mut items = queue(r)?;
    assert_eq!(items.len(), 1);
    Ok(items.remove(0))
}

#[tokio::test]
async fn prepared_intent_and_submission_survive_restart_and_compatible_upgrade() -> Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let r = open(dir.path())?;
    let mut m = manifest();
    m["commands"][0]["action"]["prepare"] = json!("resolve");
    let payload = json!({"taskId":42,"date":"2026-10-12"});
    install(
        &r,
        m.clone(),
        json!({"result":{"payload":payload,"target":"lunch"}}),
    )
    .await?;
    let receipt = book(&r, true).await?;
    let first = one(&r)?;
    assert_eq!(receipt, json!({"queued":{"id":first.id}}));
    assert_eq!(first.attempts, 0);
    assert_eq!(first.command, ["book"]);
    chrono::DateTime::parse_from_rfc3339(&first.submitted_at).unwrap();
    drop(r);
    let r = open(dir.path())?;
    let entry = r.load_action(&first.id)?.unwrap();
    assert_eq!(Value::Object(entry.prepared.payload), payload);
    assert_eq!(entry.submission.submitted_at, first.submitted_at);
    assert!(!entry.submission.timezone.is_empty());
    assert_eq!(entry.prepared.target, "lunch");
    // This replacement can only execute. A second preparation would fail.
    m["version"] = json!("1.0.2");
    install(&r, m, json!({"result":{"result":{"ok":true}}})).await?;
    r.replay_actions().await?;
    assert!(queue(&r)?.is_empty());
    Ok(())
}

#[tokio::test]
async fn failures_block_the_same_target_and_manual_retry_preserves_order() -> Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let r = open(dir.path())?;
    let mut m = manifest();
    m["commands"][0]["action"]["prepare"] = json!("resolve");
    let reply = |target: &str| json!({"result":{"payload":{"taskId":7},"target":target,"failure":"rejected"}});
    install(&r, m.clone(), reply("a")).await?;
    let first = book(&r, true).await?;
    let second = book(&r, false).await?;
    assert!(second["queued"]["id"].is_string());
    install(&r, m.clone(), reply("b")).await?;
    let third = book(&r, true).await?;
    r.replay_actions().await?;
    let items = queue(&r)?;
    assert_eq!(items.len(), 3);
    assert_eq!(items[0].id, first["queued"]["id"]);
    assert_eq!(items[1].id, second["queued"]["id"]);
    assert_eq!(items[2].id, third["queued"]["id"]);
    assert_eq!(items[0].state, ActionState::Failed);
    assert_eq!(items[1].attempts, 0);
    assert_eq!(items[2].state, ActionState::Failed);
    assert!(
        r.manage("dismiss", "wrong", json!({"id":third["queued"]["id"]}))
            .await
            .is_err()
    );
    r.manage("dismiss", "", json!({"id":third["queued"]["id"]}))
        .await?;
    r.manage("retry", "meals", json!({"id":first["queued"]["id"]}))
        .await?;
    assert_eq!(queue(&r)?[0].submitted_at, items[0].submitted_at);
    install(&r, m, json!({"result":{"result":{"ok":true}}})).await?;
    r.replay_actions().await?;
    assert!(queue(&r)?.is_empty());
    Ok(())
}

#[tokio::test]
async fn uncertain_after_interruption_or_guest_error_needs_confirmation() -> Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let r = open(dir.path())?;
    install(&r, manifest(), json!({"error":"retry private-token"})).await?;
    book(&r, true).await?;
    let mut entry = r.entries().next().unwrap()?;
    entry.begin(r.now().timestamp(), config::defaults().queue);
    r.save_action(&entry)?;
    drop(r);
    let r = open(dir.path())?;
    r.replay_actions().await?;
    let item = one(&r)?;
    assert_eq!(item.state, ActionState::Uncertain);
    assert_eq!(item.attempts, 1);
    assert!(
        r.manage("retry", "", json!({"id":item.id,"confirm":false}))
            .await
            .is_err()
    );
    r.manage("retry", "", json!({"id":item.id,"confirm":true}))
        .await?;
    r.replay_actions().await?;
    r.replay_actions().await?;
    let item = one(&r)?;
    assert_eq!(item.attempts, 2);
    assert_eq!(item.state, ActionState::Uncertain);
    let bytes = r.actions.get(&item.id)?.unwrap();
    assert!(!std::str::from_utf8(&bytes)?.contains("private-token"));
    r.manage("dismiss", "meals", json!({"id":item.id})).await?;
    assert!(queue(&r)?.is_empty());
    Ok(())
}

#[tokio::test]
async fn backoff_survives_restart_and_manual_retry_reopens_the_window() -> Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let r = open(dir.path())?;
    r.config.write().unwrap().queue.base_delay_secs = 900;
    install(
        &r,
        manifest(),
        json!({"result":{"failure":"retry","credentials":{"token":"private"}}}),
    )
    .await?;
    let receipt = book(&r, false).await?;
    assert!(receipt["queued"]["id"].is_string());
    drop(r);
    let r = open(dir.path())?;
    r.replay_actions().await?;
    let item = one(&r)?;
    assert_eq!(item.attempts, 1);
    assert_eq!(item.state, ActionState::Pending);
    let mut entry = r.load_action(&item.id)?.unwrap();
    assert_eq!(entry.delay, 900);
    assert!(!serde_json::to_string(&entry)?.contains("private"));
    entry.retry_at = 0;
    r.save_action(&entry)?;
    r.replay_actions().await?;
    let mut entry = r.load_action(&item.id)?.unwrap();
    assert_eq!(entry.delay, 1800);
    assert_eq!(entry.attempts, 2);
    entry.window_start = 0;
    r.save_action(&entry)?;
    r.replay_actions().await?;
    assert_eq!(one(&r)?.state, ActionState::Failed);
    r.manage("retry", "", json!({"id":item.id})).await?;
    r.replay_actions().await?;
    let entry = r.load_action(&item.id)?.unwrap();
    assert_eq!(entry.submission.submitted_at, item.submitted_at);
    assert_eq!(entry.attempts, 3);
    assert_eq!(entry.delay, 1);
    assert_eq!(entry.state(), ActionState::Pending);
    Ok(())
}

#[tokio::test]
async fn suspended_until_the_original_account_grants_and_versions_return() -> Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let r = open(dir.path())?;
    let mut m = manifest();
    m["credentials"] = json!([{"name":"tenant"},{"name":"user"},{"name":"password","secret":true}]);
    m["identity"] = json!(["user", "tenant"]);
    m["origins"] = json!(["https://example.invalid"]);
    let reply = json!({"result":{"result":{"ok":true}}});
    install(&r, m.clone(), reply.clone()).await?;
    let credentials = |user: &str| json!({"credentials":{"tenant":"acme","user":user,"password":"fixture-password"}});
    r.reviewed("login", "meals", credentials("alice")).await?;
    book(&r, true).await?;
    let entry = r.entries().next().unwrap()?;
    assert_eq!(entry.submission.account, "tenant=acme,user=alice");
    assert_eq!(entry.prepared.payload["number"], "1");
    assert!(!serde_json::to_string(&entry)?.contains("fixture-password"));
    async fn suspended(r: &Registry) -> Result<()> {
        assert_eq!(one(r)?.state, ActionState::Suspended);
        r.replay_actions().await?;
        assert_eq!(one(r)?.attempts, 0);
        Ok(())
    }
    r.reviewed("logout", "meals", json!({})).await?;
    suspended(&r).await?;
    r.reviewed("login", "meals", credentials("bob")).await?;
    suspended(&r).await?;
    r.reviewed("login", "meals", credentials("alice")).await?;
    r.manage("disable", "meals", json!({})).await?;
    suspended(&r).await?;
    r.manage("enable", "meals", json!({})).await?;
    for permissions in [json!({"network":[]}), json!({"credentials":["user"]})] {
        r.config.write().unwrap().plugins = Some(serde_json::from_value(
            json!({"meals":{"permissions":permissions}}),
        )?);
        suspended(&r).await?;
    }
    r.config.write().unwrap().plugins = None;
    for (field, value) in [
        ("/schema_version", json!(2)),
        ("/action/version", json!(2)),
        ("/action/queue", json!(false)),
    ] {
        let mut update = m.clone();
        let cmd = &mut update["commands"][0];
        cmd["schema_version"] = json!(1);
        *cmd.pointer_mut(field).unwrap() = value;
        install(&r, update, reply.clone()).await?;
        suspended(&r).await?;
    }
    install(&r, m, reply).await?;
    let Keychain::Fake(fake) = &r.keychain else {
        unreachable!()
    };
    let prompts = fake.asked();
    fake.lock();
    r.replay_actions().await?;
    assert_eq!(one(&r)?.state, ActionState::Suspended);
    assert_eq!(one(&r)?.attempts, 0);
    assert_eq!(fake.asked(), prompts);
    fake.unlock();
    r.replay_actions().await?;
    assert!(queue(&r)?.is_empty());
    Ok(())
}

#[tokio::test]
async fn removal_requires_a_choice_and_discard_is_atomic_with_uninstall() -> Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let r = open(dir.path())?;
    let mut m = manifest();
    m["credentials"] = json!([{"name":"user"}]);
    let reply = json!({"result":{"result":{"ok":true}}});
    install(&r, m.clone(), reply.clone()).await?;
    r.reviewed("login", "meals", json!({"credentials":{"user":"alice"}}))
        .await?;
    book(&r, true).await?;
    for options in [json!({}), json!({"queue":"invalid"})] {
        assert!(r.reviewed("remove", "meals", options).await.is_err());
    }
    r.reviewed("remove", "meals", json!({"queue":"keep","purge":true}))
        .await?;
    r.replay_actions().await?;
    assert_eq!(one(&r)?.state, ActionState::Suspended);
    install(&r, m, reply).await?;
    assert_eq!(one(&r)?.state, ActionState::Pending);
    let Keychain::Fake(fake) = &r.keychain else {
        unreachable!()
    };
    fake.lock();
    let discard = json!({"queue":"discard","credentials":true});
    assert!(
        r.reviewed("remove", "meals", discard.clone())
            .await
            .is_err()
    );
    assert_eq!(one(&r)?.state, ActionState::Pending);
    fake.unlock();
    r.reviewed("remove", "meals", discard).await?;
    drop(r);
    let r = open(dir.path())?;
    assert!(queue(&r)?.is_empty());
    assert!(r.list().is_empty());
    Ok(())
}

#[tokio::test]
async fn ambiguous_requires_idempotence_and_replay_skips_a_busy_writer() -> Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let r = open(dir.path())?;
    let mut m = manifest();
    m["commands"][0]["action"]["idempotent"] = json!(true);
    install(&r, m.clone(), json!({"result":{"failure":"ambiguous"}})).await?;
    assert!(book(&r, false).await?["queued"]["id"].is_string());
    let item = one(&r)?;
    assert_eq!(item.state, ActionState::Pending);
    let mut entry = r.load_action(&item.id)?.unwrap();
    entry.retry_at = 0;
    r.save_action(&entry)?;
    let success = json!({"result":{"result":{"ok":true}}});
    install(&r, manifest(), success.clone()).await?;
    r.replay_actions().await?;
    assert_eq!(one(&r)?.state, ActionState::Suspended);
    install(&r, m, success).await?;
    let source = r.get("meals")?;
    let guard = source.writer.lock().await;
    tokio::time::timeout(std::time::Duration::from_secs(1), r.replay_actions())
        .await
        .unwrap()?;
    assert_eq!(one(&r)?.attempts, 1);
    drop(guard);
    r.replay_actions().await?;
    assert!(queue(&r)?.is_empty());
    Ok(())
}

#[tokio::test]
async fn successful_write_is_final_even_when_follow_up_effects_fail() -> Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let r = open(dir.path())?;
    let reply = json!({"result":{"result":{"ok":true},"credentials":{"jwt":"fixture-token"},"resources":{"undeclared":[]}}});
    install(&r, manifest(), reply.clone()).await?;
    let (result, warnings) = r
        .invoke("meals", &["book".into()], json!({"number":"1"}), json!({}))
        .await?;
    assert_eq!(result, Outcome::Result(json!({"ok":true})));
    assert_eq!(warnings.len(), 2);
    assert!(!warnings.join(" ").contains("fixture-token"));
    r.replay_actions().await?;
    assert!(queue(&r)?.is_empty());
    let mut m = manifest();
    m["commands"][0]["action"]["queue"] = json!(false);
    install(&r, m, json!({"result":{"failure":"retry"}})).await?;
    assert!(book(&r, true).await.is_err());
    assert!(book(&r, false).await.is_err());
    assert!(queue(&r)?.is_empty());
    Ok(())
}

#[tokio::test]
async fn malformed_preparation_never_enters_the_queue() -> Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let r = open(dir.path())?;
    let mut m = manifest();
    m["commands"][0]["action"]["prepare"] = json!("resolve");
    for prepared in [
        json!({"payload":[],"target":"lunch"}),
        json!({"payload":{},"target":" "}),
        json!({"payload":{"nested":{"credentials":{"token":"private"}}},"target":"lunch"}),
    ] {
        install(&r, m.clone(), json!({"result":prepared})).await?;
        assert!(matches!(book(&r, true).await, Err(Error::InvalidOutput(_))));
    }
    assert!(queue(&r)?.is_empty());
    Ok(())
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn shared_action_rotates_only_the_generation_it_used() -> Result<()> {
    use crate::{plugins::shared, secrets::Unlock};
    let dir = tempfile::tempdir().unwrap();
    let r = open(dir.path())?;
    let mut m = manifest();
    m["credentials"] =
        json!([{"name":"password","secret":true},{"name":"jwt","stored":true,"secret":true}]);
    m["authenticate"] = json!("auth");
    install(
        &r,
        m.clone(),
        json!({"result":{"account":"alice","credentials":{"jwt":"first"}}}),
    )
    .await?;
    r.reviewed(
        "login",
        "meals",
        json!({"credentials":{"password":"secret"}}),
    )
    .await?;
    let info = r.manage("link_info", "meals", json!({})).await?;
    let id = "fedcba9876543210fedcba9876543210";
    let options = json!({"guard":info["guard"],"login_id":id,"account":"alice","prefer":"daemon"});
    let link = r.manage("link", "meals", options).await?;
    let private = &r.get("meals")?.installation.id;
    assert!(
        r.keychain
            .load_plugin(private, Unlock::Never)
            .await?
            .is_none()
    );
    let entry = shared::Entry::new(&r.keychain, "meals", id)?;
    let first = entry.read(Unlock::Never).await?.unwrap();
    assert_eq!(first.credentials, json!({"jwt":"first"}));
    install(
        &r,
        m,
        json!({"result":{"result":{"ok":true},"credentials":{"jwt":"second"}}}),
    )
    .await?;
    assert_eq!(book(&r, false).await?, json!({"result":{"ok":true}}));
    let second = entry.read(Unlock::Never).await?.unwrap();
    assert_eq!(second.credentials, json!({"jwt":"second"}));
    assert_ne!(second.generation, first.generation);
    let s = r.session(r.get("meals")?)?;
    let cookies = s.source.cookies(Some(&second.generation));
    let lock = entry.lock().await?;
    let pending = r.renew(&s, json!({"jwt":"late"}), Some(&second.generation));
    tokio::pin!(pending);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(20), &mut pending)
            .await
            .is_err()
    );
    entry
        .write("alice", json!({"jwt":"standalone"}), Unlock::Never)
        .await?;
    drop(lock);
    assert!(matches!(pending.await, Err(Error::Superseded(_))));
    let (fresh, generation) = r.session_credentials(&s).await?;
    assert_eq!(fresh, json!({"jwt":"standalone"}));
    assert!(!Arc::ptr_eq(
        &cookies,
        &s.source.cookies(generation.as_deref())
    ));
    assert_eq!(
        r.manage("link_info", "meals", json!({})).await?["binding"],
        link["binding"]
    );
    r.reviewed("logout", "meals", json!({})).await?;
    assert!(
        r.renew(&s, json!({"jwt":"late"}), generation.as_deref())
            .await
            .is_err()
    );
    assert!(entry.read(Unlock::Never).await?.is_none());
    Ok(())
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn linking_another_account_suspends_writes_and_invalidates_dispatch() -> Result<()> {
    use crate::{plugins::shared, secrets::Unlock};
    let dir = tempfile::tempdir().unwrap();
    let r = open(dir.path())?;
    let mut m = manifest();
    m["credentials"] = json!([{"name":"user"}]);
    install(&r, m, json!({"result":{"result":{"ok":true}}})).await?;
    r.reviewed("login", "meals", json!({"credentials":{"user":"alice"}}))
        .await?;
    let info = r.manage("link_info", "meals", json!({})).await?;
    book(&r, true).await?;
    let id = "fedcba9876543210fedcba9876543210";
    let entry = shared::Entry::new(&r.keychain, "meals", id)?;
    let lock = entry.lock().await?;
    entry
        .write("bob", json!({"user":"bob"}), Unlock::Never)
        .await?;
    drop(lock);
    let options =
        json!({"guard":info["guard"],"login_id":id,"account":"bob","prefer":"standalone"});
    let linked = r.manage("link", "meals", options).await?;
    let stale = json!({"revision":info["guard"]});
    assert!(matches!(
        r.invoke("meals", &["book".into()], json!({"number":"2"}), stale)
            .await,
        Err(Error::StaleDescriptor)
    ));
    r.replay_actions().await?;
    assert_eq!(one(&r)?.state, ActionState::Suspended);
    assert_eq!(one(&r)?.attempts, 0);
    r.reviewed(
        "login",
        "meals",
        json!({"credentials":{"user":"alice"},"guard":linked["guard"]}),
    )
    .await?;
    r.replay_actions().await?;
    assert!(queue(&r)?.is_empty());
    Ok(())
}

#[tokio::test]
async fn incompatible_queue_is_suspended_until_explicitly_discarded() -> Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let r = open(dir.path())?;
    let reply = json!({"result":{"result":{"ok":true}}});
    let mut m = manifest();
    m["compatibility"] = json!({"cache":1,"queue":1});
    install(&r, m.clone(), reply.clone()).await?;
    let first = book(&r, true).await?;
    let cache_scope = r.session(r.get("meals")?)?.scope;
    m["version"] = json!("2.0.0");
    m["compatibility"]["queue"] = json!(2);
    install(&r, m, reply).await?;
    r.replay_actions().await?;
    let suspended = one(&r)?;
    assert_eq!(suspended.id, first["queued"]["id"]);
    assert_eq!(suspended.state, ActionState::Suspended);
    assert_eq!(r.session(r.get("meals")?)?.scope, cache_scope);
    let review = || r.manage("rollback", "meals", json!({}));
    let discard =
        |p: Value| {
            r.manage("rollback", "meals", json!({
        "revision": p["revision"], "approval":p["approval"], "approve":true, "discard":true
    }))
        };
    let preview = review().await?;
    assert_eq!(
        preview["upgrade"]["actions"][0]["id"],
        first["queued"]["id"]
    );
    book(&r, true).await?;
    assert!(matches!(
        discard(preview).await,
        Err(Error::ApprovalRequired)
    ));
    assert_eq!(queue(&r)?.len(), 2);
    discard(review().await?).await?;
    assert!(queue(&r)?.is_empty());
    Ok(())
}
