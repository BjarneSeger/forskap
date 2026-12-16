//! External clients on a private dry-run socket.
use base64::{Engine as _, engine::general_purpose::STANDARD};
use forskap_api::{
    ErrorKind, PluginErrorCode as Code, PluginInvokeOptions, VarlinkClient, VarlinkClientInterface,
    admin::{self, VarlinkClientInterface as _},
};
use forskapd::{
    args::Args,
    daemon::{Daemon, Environment, Scratch},
};
use serde_json::{Value, json};

// A no-op WASI _start followed by the manifest custom section.
async fn install(admin: &admin::VarlinkClient, manifest: Value) {
    let raw = b"\0asm\x01\0\0\0\x01\x04\x01\x60\0\0\x03\x02\x01\0\
                      \x05\x03\x01\0\x01\x07\x13\x02\x06memory\x02\0\x06_start\0\0\x0a\x04\x01\x02\0\x0b";
    let (bytes, _) =
        forskap_plugin::package(raw.to_vec(), &serde_json::to_vec(&manifest).unwrap()).unwrap();
    let artifact = STANDARD.encode(bytes);
    let preview = admin
        .manage_plugin("preview".into(), "".into(), json!({"artifact":artifact}))
        .call()
        .await
        .unwrap()
        .result;
    let options = json!({
        "revision": preview["revision"],
        "approval": preview["approval"],
        "artifact": artifact,
        "approve": true,
    });
    admin
        .manage_plugin("install".into(), "demo".into(), options)
        .call()
        .await
        .unwrap();
}

fn rejected(error: forskap_api::Error, expected: Code) {
    let ErrorKind::PluginError(Some(details)) = error.kind() else {
        panic!("unexpected error {error:?}");
    };
    assert_eq!(details.code, expected);
    assert!(!details.message.is_empty());
}

#[tokio::test]
async fn public_plugin_discovery_and_invocation() {
    let scratch = Scratch::create().unwrap();
    let mut env = Environment::dry_run(
        &scratch,
        &Args {
            dry_run: true,
            socket: None,
        },
    )
    .unwrap();
    env.announce = false;
    let keychain = env.keychain.clone();
    let daemon = Daemon::start(env).unwrap();
    let address = format!("unix:{}", daemon.socket().unwrap());
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let served = tokio::spawn(daemon.serve_until(async {
        let _ = stopped.await;
    }));
    let connection = varlink::AsyncConnection::with_address(address)
        .await
        .unwrap();
    let client = VarlinkClient::new(connection.clone());
    let admin = admin::VarlinkClient::new(connection.clone());
    let raw = |method: &str, params| {
        varlink::AsyncMethodCall::<Value, Value, forskap_api::Error>::new(
            connection.clone(),
            format!("org.thehoster.forskapd.{method}"),
            params,
        )
    };

    assert!(
        client
            .list_plugins()
            .call()
            .await
            .unwrap()
            .plugins
            .is_empty()
    );
    rejected(
        client
            .describe_plugin("demo".into())
            .call()
            .await
            .unwrap_err(),
        Code::unknown_plugin,
    );
    let mut manifest = json!({
        "protocol":"v0", "name":"demo", "version":"1.0.1", "about":"Demo",
        "origins":["https://private.invalid"], "authenticate":"private_login",
        "credentials":[{"name":"password","secret":true},{"name":"token","stored":true,"secret":true}],
        "settings":{"team":{"help":"Team","default":"private_team"}},
        "resources":[{"name":"rows","keys":["id"],"fields":{"id":"uint64"}}],
        "jobs":[{"name":"sync","handler":"private_fetch","interval_secs":60,
            "outputs":[{"resource":"rows","mode":"replace"}]}],
        "commands":[
            {"path":["list"], "inputs":[{"resource":"rows","name":"items"}]},
            {"path":["count"],"handler":"private_query","result":{"total":"int64"},
             "widgets":[{"kind":"summary","label":"{total} items"}]},
            {"path":["add","item"],"schema_version":7,
             "arguments":[{"name":"item","value":"ITEM","required":true}],
             "action":{"prepare":"private_prepare","execute":"private_execute","version":3,
                       "queue":true,"refresh":["sync"],"upsert":["rows"]}}
        ]
    });
    install(&admin, manifest.clone()).await;
    let plugins = client.list_plugins().call().await.unwrap().plugins;
    assert_eq!(
        json!(plugins),
        json!([{"name":"demo","version":"1.0.1","about":"Demo"}])
    );
    let first = client.describe_plugin("demo".into()).call().await.unwrap();
    let full = admin.describe_plugin("demo".into()).call().await.unwrap();
    assert_eq!(first.revision, full.revision);
    assert_eq!(full.descriptor["authenticate"], "private_login");
    let response = raw("DescribePlugin", json!({"plugin":"demo"}))
        .call()
        .await
        .unwrap();
    assert_eq!(response, json!(first));
    let public = &response["descriptor"];
    assert!(!public.to_string().contains("private"));
    for key in [
        "credentials",
        "authenticate",
        "settings",
        "origins",
        "jobs",
        "protocol",
    ] {
        assert!(public.get(key).is_none());
    }
    let commands = &first.descriptor.commands;
    assert_eq!(commands[0].schema_version, 1);
    assert_eq!(commands[0].inputs[0].resource, "rows");
    assert_eq!(first.descriptor.resources[0].fields["id"], "uint64");
    assert_eq!(commands[1].result["total"], "int64");
    assert_eq!(commands[1].widgets[0]["label"], "{total} items");
    assert!(commands[1].action.is_none());
    assert_eq!(commands[2].schema_version, 7);
    assert!(commands[2].arguments[0].required);
    assert_eq!(public["commands"][2]["action"], json!({"queue":true}));

    let write = manifest["commands"][2].take();
    manifest = json!({"protocol":"v0","name":"demo","version":"2.0.0",
        "commands":[{"path":["get","item"]},write]});
    manifest["commands"][1]["action"] = json!({"execute":"save","version":3,"queue":true});
    install(&admin, manifest).await;
    let current = client.describe_plugin("demo".into()).call().await.unwrap();
    assert_ne!(first.revision, current.revision);
    let read = client
        .invoke_plugin(
            "demo".into(),
            vec!["get".into(), "item".into()],
            json!({}),
            None,
        )
        .call()
        .await
        .unwrap();
    assert_eq!(read.result, Some(json!({})));
    assert!(read.queued.is_none());
    assert!(read.warnings.is_empty());
    for options in [
        Value::Null,
        json!({"offline":null,"refresh":null,"revision":null}),
    ] {
        let reply = raw(
            "InvokePlugin",
            json!({
                "plugin":"demo","command":["get","item"],"arguments":{},"options":options
            }),
        )
        .call()
        .await
        .unwrap();
        assert_eq!(reply, json!(read));
    }
    let submit = |revision, args| {
        client.invoke_plugin(
            "demo".into(),
            commands[2].path.clone(),
            args,
            Some(PluginInvokeOptions {
                revision: Some(revision),
                offline: Some(true),
                ..Default::default()
            }),
        )
    };
    let args = json!({"item":"one"});
    rejected(
        submit(first.revision, args.clone())
            .call()
            .await
            .unwrap_err(),
        Code::stale_descriptor,
    );
    rejected(
        submit(current.revision.clone(), json!({}))
            .call()
            .await
            .unwrap_err(),
        Code::invalid_arguments,
    );
    let queued = submit(current.revision, args).call().await.unwrap();
    assert!(queued.result.is_none());
    assert!(!queued.queued.unwrap().id.is_empty());

    admin
        .manage_plugin("disable".into(), "demo".into(), json!({}))
        .call()
        .await
        .unwrap();
    assert!(
        client
            .list_plugins()
            .call()
            .await
            .unwrap()
            .plugins
            .is_empty()
    );
    assert_eq!(
        admin.list_plugins().call().await.unwrap().plugins[0]["enabled"],
        false
    );
    rejected(
        client
            .describe_plugin("demo".into())
            .call()
            .await
            .unwrap_err(),
        Code::plugin_disabled,
    );
    rejected(
        client
            .invoke_plugin(
                "demo".into(),
                vec!["get".into(), "item".into()],
                json!({}),
                None,
            )
            .call()
            .await
            .unwrap_err(),
        Code::plugin_disabled,
    );

    stop.send(()).unwrap();
    served.await.unwrap().unwrap();
    assert_eq!(keychain.refused(), 0);
}
