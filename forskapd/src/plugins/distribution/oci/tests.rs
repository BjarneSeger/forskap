use serde_json::{Value, json};

use super::*;

struct Registry {
    manifest: Value,
    blob: Vec<u8>,
}

impl Registry {
    fn fixture() -> Self {
        let blob = b"fixture".to_vec();
        let manifest = json!({
            "schemaVersion": 2, "mediaType": MANIFEST,
            "config":{"mediaType":"application/vnd.oci.empty.v1+json","size":2,
                "digest":format!("sha256:{}",wasm::digest(b"{}"))},
            "layers": [{"mediaType": WASM, "size": blob.len(),
                "digest":format!("sha256:{}",wasm::digest(&blob)),
                "annotations":{"org.opencontainers.image.title":"../ignore.wasm"}}]
        });
        Self { manifest, blob }
    }

    fn pin(&self) -> String {
        format!(
            "registry.invalid:5443/team/demo@sha256:{}",
            wasm::digest(self.manifest.to_string().as_bytes())
        )
    }
}

#[async_trait::async_trait]
impl Fetch for Registry {
    async fn get(&self, url: Url, accept: &str, limit: u64) -> Result<Vec<u8>> {
        assert_eq!(
            url.origin().ascii_serialization(),
            "https://registry.invalid:5443"
        );
        let path = url.path().strip_prefix("/v2/team/demo/").unwrap();
        if let Some(version) = path.strip_prefix("manifests/") {
            assert!(version == "stable" || version.starts_with("sha256:"));
            assert_eq!(accept, MANIFEST);
            assert_eq!(limit, 1 << 20);
            return Ok(self.manifest.to_string().into_bytes());
        }
        assert_eq!(path, format!("blobs/sha256:{}", wasm::digest(b"fixture")));
        assert_eq!(limit, 7);
        Ok(self.blob.clone())
    }
}

#[tokio::test]
async fn pin_covers_manifest_and_tag_resolves_to_a_verified_blob() -> Result<()> {
    let mut registry = Registry::fixture();
    let pin = registry.pin();
    let pinned = Reference::parse(&pin)?;
    let tag = Reference::parse("registry.invalid:5443/team/demo:stable")?;
    assert_eq!(pinned.pull(&registry).await?, registry.blob);
    assert_eq!(tag.pull(&registry).await?, registry.blob);
    registry.blob[2] ^= 1;
    assert!(matches!(tag.pull(&registry).await, Err(Error::BlobDigest)));
    registry.blob.truncate(2);
    assert!(matches!(
        pinned.pull(&registry).await,
        Err(Error::BlobDigest)
    ));
    registry.manifest["layers"][0]["size"] = json!(MAX_BYTES + 1);
    assert!(matches!(
        pinned.pull(&registry).await,
        Err(Error::ManifestDigest)
    ));
    assert!(matches!(tag.pull(&registry).await, Err(Error::Limit)));
    registry.manifest["layers"] = json!([]);
    assert!(matches!(tag.pull(&registry).await, Err(Error::Layer)));
    Ok(())
}

#[test]
fn only_explicit_tags_and_sha256_pins_are_accepted() {
    for reference in [
        "registry.invalid/demo",
        "registry.invalid:443/demo",
        "user@registry.invalid/demo:latest",
        "https://registry.invalid/demo:tag",
        "registry.invalid/../demo:tag",
        "registry.invalid/demo@sha256:bad",
        "registry.invalid/demo:tag?x",
        "registry.invalid/demo:tag#x",
    ] {
        assert!(Reference::parse(reference).is_err(), "{reference}");
    }
}

#[tokio::test]
async fn docker_login_is_scoped_to_the_challenge_and_pull() -> anyhow::Result<()> {
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        net::TcpListener,
    };
    for bearer in [true, false] {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let image = format!("{addr}/team/demo:stable");
        let mut source = Reference::parse(&image)?;
        // Only the loopback fixture uses plain HTTP.
        source.base.set_scheme("http").unwrap();
        let client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()?;
        let config = json!({"auths":{addr.to_string():{"auth":"dXNlcjpwYXNz"}}}).to_string();
        let credentials = Some(docker_credential::get_credential_from_reader(
            config.as_bytes(),
            source.registry,
        )?);
        let session = auth::Session::new(&source, client, credentials, &[])?;
        let fixture = Registry::fixture();
        let challenge = if bearer {
            format!(
                r#"Bearer realm="http://{addr}/token",service="registry",scope="repository:other:push""#
            )
        } else {
            r#"Basic realm="registry""#.to_string()
        };
        let manifest = "/v2/team/demo/manifests/stable";
        let blob = format!("/v2/team/demo/blobs/sha256:{}", wasm::digest(&fixture.blob));
        let basic = "Basic dXNlcjpwYXNz";
        let auth = if bearer { "Bearer granted" } else { basic };
        let mut steps = vec![(
            manifest,
            "",
            format!("401 Unauthorized\r\nWWW-Authenticate: {challenge}"),
            String::new(),
        )];
        if bearer {
            steps.push((
                "/token?scope=repository%3Ateam%2Fdemo%3Apull&service=registry",
                basic,
                "200 OK".into(),
                r#"{"access_token":"granted"}"#.into(),
            ));
        }
        steps.push((
            manifest,
            auth,
            "200 OK".into(),
            fixture.manifest.to_string(),
        ));
        steps.push((&blob, auth, "200 OK".into(), "fixture".into()));
        let server = async {
            for (path, authorization, status, body) in steps {
                let (socket, _) = listener.accept().await?;
                let mut reader = BufReader::new(socket).lines();
                assert_eq!(
                    reader.next_line().await?.unwrap(),
                    format!("GET {path} HTTP/1.1")
                );
                let mut seen = String::new();
                while let Some(line) = reader.next_line().await? {
                    if line.is_empty() {
                        break;
                    }
                    if let Some((name, value)) = line.split_once(':')
                        && name.eq_ignore_ascii_case("authorization")
                    {
                        seen = value.trim().to_owned();
                    }
                }
                assert_eq!(seen, authorization);
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                reader
                    .into_inner()
                    .get_mut()
                    .write_all(response.as_bytes())
                    .await?;
            }
            anyhow::Ok(())
        };
        let (actual, ()) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::try_join!(
                async { Ok::<_, anyhow::Error>(source.pull(&session).await?) },
                server
            )
        })
        .await??;
        assert_eq!(actual, fixture.blob);
    }
    Ok(())
}

#[tokio::test]
async fn oversized_responses_and_redirects_are_rejected() {
    let response = |status, body| {
        http::Response::builder()
            .status(status)
            .body(body)
            .unwrap()
            .into()
    };
    assert!(matches!(
        bounded(response(200, "oversize"), 3).await,
        Err(Error::Limit)
    ));
    assert!(matches!(
        bounded(response(307, ""), 3).await,
        Err(Error::Status(_))
    ));
}
