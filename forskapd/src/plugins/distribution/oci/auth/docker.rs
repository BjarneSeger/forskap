//! Keep Docker helper execution cancellable and never include its output in errors.
use std::{collections::BTreeMap, path::PathBuf, process::Stdio, time::Duration};

use docker_credential::{CredentialRetrievalError, DockerCredential};
use serde::Deserialize;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
};

use super::{Error, Result};

const MAX_CONFIG: usize = 1 << 20;
const MAX_REPLY: usize = 64 << 10;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DockerConfig {
    #[serde(default)]
    cred_helpers: BTreeMap<String, String>,
    creds_store: Option<String>,
    #[serde(default)]
    auths: serde_json::Value,
}

pub(in crate::plugins::distribution::oci) async fn login(
    registry: &str,
) -> Result<DockerCredential> {
    let registry = match registry {
        "docker.io" | "registry-1.docker.io" | "index.docker.io" => "https://index.docker.io/v1/",
        host => host,
    };
    let dir = std::env::var_os("DOCKER_CONFIG")
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|p| p.join(".docker")))
        .ok_or(Error::Credentials)?;
    let path = dir.join("config.json");
    if !tokio::fs::metadata(&path).await.is_ok_and(|m| m.is_file()) {
        return Err(Error::Credentials);
    }
    let mut buf = Vec::new();
    tokio::fs::File::open(path)
        .await
        .map_err(|_| Error::Credentials)?
        .take(MAX_CONFIG as u64 + 1)
        .read_to_end(&mut buf)
        .await
        .map_err(|_| Error::Credentials)?;
    if buf.len() > MAX_CONFIG {
        return Err(Error::Credentials);
    }
    let config = serde_json::from_slice(&buf).map_err(|_| Error::Credentials)?;
    resolve(registry, config).await
}

async fn resolve(registry: &str, config: DockerConfig) -> Result<DockerCredential> {
    let explicit = config
        .cred_helpers
        .get(registry)
        .map(String::as_str)
        .filter(|v| !v.is_empty());
    if explicit.is_none() {
        // Only pass inline credentials. The library's helper path has no timeout.
        let inline = serde_json::to_vec(&serde_json::json!({"auths":config.auths}))
            .map_err(|_| Error::Credentials)?;
        match docker_credential::get_credential_from_reader(&inline[..], registry) {
            Ok(credential) => return Ok(credential),
            Err(CredentialRetrievalError::NoCredentialConfigured) => {}
            Err(_) => return Err(Error::Credentials),
        }
    }
    let helper = explicit
        .or(config.creds_store.as_deref())
        .ok_or(Error::Credentials)?;
    if helper.is_empty()
        || !helper
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
    {
        return Err(Error::Credentials);
    }
    let mut command = Command::new(format!("docker-credential-{helper}"));
    command.arg("get");
    run(command, registry, Duration::from_secs(30)).await
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Reply {
    username: String,
    secret: String,
}

async fn run(mut command: Command, registry: &str, timeout: Duration) -> Result<DockerCredential> {
    let mut child = command
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| Error::Credentials)?;
    let exchange = async {
        let mut stdin = child.stdin.take().ok_or(Error::Credentials)?;
        stdin
            .write_all(registry.as_bytes())
            .await
            .map_err(|_| Error::Credentials)?;
        drop(stdin);
        let mut data = Vec::new();
        child
            .stdout
            .take()
            .ok_or(Error::Credentials)?
            .take(MAX_REPLY as u64 + 1)
            .read_to_end(&mut data)
            .await
            .map_err(|_| Error::Credentials)?;
        if data.len() > MAX_REPLY || !child.wait().await.is_ok_and(|s| s.success()) {
            return Err(Error::Credentials);
        }
        let reply: Reply = serde_json::from_slice(&data).map_err(|_| Error::Credentials)?;
        if reply.secret.is_empty() {
            return Err(Error::Credentials);
        }
        Ok(if reply.username == "<token>" {
            DockerCredential::IdentityToken(reply.secret)
        } else {
            DockerCredential::UsernamePassword(reply.username, reply.secret)
        })
    };
    if let Ok(Ok(credential)) = tokio::time::timeout(timeout, exchange).await {
        return Ok(credential);
    }
    let _ = child.start_kill();
    let _ = child.wait().await;
    Err(Error::Credentials)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn inline_auth_and_bounded_helper() {
        let c = resolve(
            "registry.test",
            serde_json::from_str(r#"{"auths":{"registry.test":{"auth":"dTpw"}}}"#).unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(
            c,
            DockerCredential::UsernamePassword("u".into(), "p".into())
        );
        let mut helper = Command::new("sh");
        helper.args(["-c", r#"read -r host; test "$host" = registry.test && printf '%s' '{"Username":"<token>","Secret":"sample"}'"#]);
        assert_eq!(
            run(helper, "registry.test", Duration::from_secs(3))
                .await
                .unwrap(),
            DockerCredential::IdentityToken("sample".into())
        );
        let mut slow = Command::new("sleep");
        slow.arg("10");
        let err = run(slow, "registry.test", Duration::from_millis(100))
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Credentials));
        let mut noisy = Command::new("yes");
        noisy.arg("sample-secret");
        let err = run(noisy, "registry.test", Duration::from_secs(3))
            .await
            .unwrap_err();
        assert!(!err.to_string().contains("sample-secret"));
    }
}
