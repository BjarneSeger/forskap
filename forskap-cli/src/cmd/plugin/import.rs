//! Interactive, read-only keyring review before guarded plugin login.

use std::collections::BTreeMap;
use std::io::{self, BufRead, Write};

use anyhow::{Result, ensure};
use forskap_api::admin::VarlinkClient;
use forskap_api::plugin::{CredentialImport, valid_import_account};
use serde::Deserialize;
use serde_json::json;

use crate::{client, config, pick, provider};

#[derive(Deserialize, PartialEq)]
pub(super) struct Destination {
    account: String,
    pub(super) binding: String,
    pub(super) revision: String,
    pub(super) guard: String,
    network: Vec<String>,
}

pub(super) async fn destination(admin: &VarlinkClient, name: &str) -> Result<Destination> {
    let reply = provider::manage(admin, "link_info", name, json!({})).await?;
    Ok(serde_json::from_value(reply)?)
}

pub(super) async fn login(name: &str, recipe: &str) -> Result<()> {
    ensure!(
        pick::interactive(),
        "import requires an interactive terminal"
    );
    ensure!(
        cfg!(target_os = "linux"),
        "legacy import requires Linux Secret Service"
    );
    let socket = client::socket(&config::load()?)?;
    ensure!(
        socket.starts_with("unix:"),
        "import requires a local Unix socket"
    );
    let admin = VarlinkClient::new(client::open(&socket).await?);
    let d = provider::describe(&admin, name).await?;
    let manifest = d.descriptor;
    forskap_plugin::validate_manifest(&manifest)?;
    let source = manifest
        .imports
        .iter()
        .find(|r| r.name == recipe)
        .ok_or_else(|| anyhow::anyhow!("unknown keyring import recipe"))?;
    let target = destination(&admin, name).await?;
    ensure!(
        !target.guard.is_empty() && !d.revision.is_empty() && target.revision == d.revision,
        "login destination changed, review again"
    );
    let credentials = review(
        name,
        source,
        &target,
        io::stdin().lock(),
        io::stderr(),
        read_legacy,
    )
    .await?;
    ensure!(
        destination(&admin, name).await? == target,
        "login destination changed, review again"
    );
    let options = json!({"guard": target.guard, "credentials": credentials});
    provider::manage(&admin, "login", name, options)
        .await
        .map_err(|_| {
            anyhow::anyhow!("import login failed, check the destination before retrying")
        })?;
    if manifest.authenticate.is_empty() {
        outln!("{name} login imported. Unverified until first fetch.")
    } else {
        outln!("{name} login imported and verified by the plugin.")
    }
}

const SOURCE_ERROR: &str = "legacy keyring entry missing, locked, ambiguous or unreadable";

async fn review(
    name: &str,
    r: &CredentialImport,
    target: &Destination,
    mut input: impl BufRead,
    mut out: impl Write,
    read: impl AsyncFn(&str, &str) -> Option<String>,
) -> Result<BTreeMap<String, String>> {
    let mut ask = |out: &mut dyn Write, prompt: &str| -> Result<String> {
        write!(out, "{prompt} ")?;
        out.flush()?;
        let mut line = String::new();
        input.read_line(&mut line)?;
        Ok(line.trim_end_matches(['\r', '\n']).to_owned())
    };
    writeln!(out, "Import into {name:?} from the OS keyring?")?;
    if target.binding.is_empty() {
        writeln!(
            out,
            "forskapd can use this login for background sync. Sharing with the standalone CLI requires linking later."
        )?;
    } else {
        writeln!(
            out,
            "The standalone CLI and forskapd will share this login, including background sync."
        )?;
    }
    writeln!(out, "Network  {:?}", target.network)?;

    let mut account = r.account.clone();
    if let Some(l) = &r.lookup {
        writeln!(out, "Lookup   {:?}, account {:?}", l.service, l.account)?;
        match ask(
            &mut out,
            "Type lookup to read and display the account, or manual to enter it [cancel]",
        )?
        .as_str()
        {
            "lookup" => {
                account = read(&l.service, &l.account)
                    .await
                    .filter(|s| valid_import_account(s))
                    .ok_or_else(|| anyhow::anyhow!(SOURCE_ERROR))?;
            }
            "manual" => {}
            _ => return Err(pick::Cancelled.into()),
        }
    }
    if account.is_empty() {
        account = ask(&mut out, "Enter the keyring account [cancel]")?;
        ensure!(valid_import_account(&account), pick::Cancelled);
    }
    writeln!(out, "Source   {:?}, account {account:?}", r.service)?;
    if !r.account_field.is_empty() {
        writeln!(out, "Selected account -> {}", r.account_field)?;
    }
    writeln!(out, "Keyring secret -> {}", r.value_field)?;
    let action = ask(
        &mut out,
        "Type preview for a local read or import to log in [cancel]",
    )?;
    ensure!(
        matches!(action.as_str(), "preview" | "import"),
        pick::Cancelled
    );
    let value = read(&r.service, &account)
        .await
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!(SOURCE_ERROR))?;
    if action == "preview" {
        if !r.account_field.is_empty() {
            writeln!(out, "{}  {account:?} (selected account)", r.account_field)?;
        }
        writeln!(
            out,
            "{}  present, hidden\nNo data has been sent to the plugin or service.",
            r.value_field
        )?;
        ensure!(
            ask(&mut out, "Type import to log in [cancel]")? == "import",
            pick::Cancelled
        );
    }
    if !target.account.is_empty() {
        writeln!(out, "This will replace the login for {:?}.", target.account)?;
        ensure!(
            ask(&mut out, "Type replace to continue [cancel]")? == "replace",
            pick::Cancelled
        );
    }
    let mut fields = BTreeMap::from([(r.value_field.clone(), value)]);
    if !r.account_field.is_empty() {
        fields.insert(r.account_field.clone(), account);
    }
    Ok(fields)
}

#[cfg(target_os = "linux")]
async fn read_legacy(service: &str, account: &str) -> Option<String> {
    use std::collections::HashMap;

    let bus = oo7::dbus::Service::new().await.ok()?;
    // Avoid default_collection(), which can create a missing keyring.
    let collection = bus.with_alias("default").await.ok()??;
    if collection.is_locked().await.ok()? {
        return None;
    }
    let attrs = HashMap::from([("service", service), ("username", account)]);
    let items = collection.search_items(&attrs).await.ok()?;
    let [item] = items.as_slice() else {
        return None;
    };
    if item.is_locked().await.ok()? {
        return None;
    }
    let secret = item.secret().await.ok()?;
    std::str::from_utf8(&secret).ok().map(str::to_owned)
}

#[cfg(not(target_os = "linux"))]
async fn read_legacy(_: &str, _: &str) -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn recipe() -> CredentialImport {
        serde_json::from_value(json!({
            "name":"legacy-tool", "service":"legacy-tool",
            "lookup":{"service":"legacy-tool-userid","account":"default"},
            "account_field":"userid","value_field":"password"
        }))
        .unwrap()
    }

    fn destination(account: &str) -> Destination {
        Destination {
            account: account.into(),
            binding: "shared".into(),
            revision: "rev".into(),
            guard: "opaque".into(),
            network: vec!["https://example.test".into()],
        }
    }

    #[tokio::test]
    async fn review_requires_consent_for_each_read_and_replacement() {
        for (answers, calls, approved) in [
            ("\n", 0, false),
            ("lookup\n\n", 1, false),
            ("manual\n*\nimport\n", 0, false),
            ("manual\ndemo\nimport\nreplace\n", 1, true),
            ("lookup\npreview\n", 2, false),
            ("lookup\npreview\nimport\n", 2, false),
            ("lookup\npreview\nimport\nreplace\n", 2, true),
        ] {
            let count = Cell::new(0);
            let read = async |service: &str, account: &str| {
                count.set(count.get() + 1);
                match (service, account) {
                    ("legacy-tool-userid", "default") => Some("demo".into()),
                    ("legacy-tool", "demo") => Some("private-value".into()),
                    _ => panic!("unexpected lookup"),
                }
            };
            let mut out = Vec::new();
            let result = review(
                "demo",
                &recipe(),
                &destination("old"),
                answers.as_bytes(),
                &mut out,
                read,
            )
            .await;
            assert_eq!(count.get(), calls);
            assert_eq!(result.is_ok(), approved);
            if let Ok(fields) = result {
                assert!(
                    fields.len() == 2
                        && fields["userid"] == "demo"
                        && fields["password"] == "private-value"
                );
            }
            let text = String::from_utf8(out).unwrap();
            assert!(!text.contains("private-value"));
            if answers.contains("preview") {
                assert!(text.contains("password  present, hidden"));
                assert!(text.contains("demo"));
                assert!(text.contains("https://example.test"));
                assert!(text.contains("background sync"));
            }
        }
    }

    #[tokio::test]
    async fn unavailable_or_invalid_source_aborts() {
        for value in [None, Some(""), Some("bad\x1bid")] {
            let mut out = Vec::new();
            let result = review(
                "demo",
                &recipe(),
                &destination(""),
                &b"lookup\nimport\n"[..],
                &mut out,
                async |_, _| value.map(str::to_owned),
            )
            .await;
            assert_eq!(result.err().unwrap().to_string(), SOURCE_ERROR);
            assert!(!out.contains(&0x1b));
        }
    }
}
