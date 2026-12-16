//! One OCI image manifest and one raw Wasm layer. Never unpack registry paths.
use std::time::Duration;

use oci_spec::{
    distribution::Reference as Image,
    image::{DigestAlgorithm, ImageManifest, MediaType},
};
use reqwest::{Client, Url, redirect::Policy};

mod auth;
#[cfg(test)]
mod tests;

use super::{MAX_BYTES, valid_digest};
use crate::wasm;

const MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
const WASM: &str = "application/wasm";

#[derive(Debug, thiserror::Error)]
pub(super) enum Error {
    #[error("expected registry/repository:tag or registry/repository@sha256:<digest>")]
    Reference,
    #[error("OCI request failed: {0}")]
    Request(#[from] reqwest::Error),
    #[error("OCI request returned {0}")]
    Status(reqwest::StatusCode),
    #[error("OCI authentication failed. Check source.docker_auth and the daemon's Docker login")]
    Authentication,
    #[error(
        "could not load Docker credentials. Check docker login and the daemon's credential helper"
    )]
    Credentials,
    #[error("expected source.token_hosts entries of the form host or host:port")]
    Host,
    #[error("untrusted OCI token endpoint. Check HTTPS and source.token_hosts")]
    Untrusted,
    #[error("OCI response exceeds size limit")]
    Limit,
    #[error("invalid OCI manifest")]
    Manifest(#[from] serde_json::Error),
    #[error("expected one application/wasm layer with a SHA-256 digest")]
    Layer,
    #[error("OCI manifest digest mismatch")]
    ManifestDigest,
    #[error("OCI layer size or digest mismatch")]
    BlobDigest,
}

impl From<Error> for super::Error {
    fn from(error: Error) -> Self {
        match error {
            Error::Reference => Self::InvalidConfiguration(error.to_string()),
            Error::Limit => Self::Runtime(wasm::Error::LimitExceeded(
                "OCI response exceeds size limit",
            )),
            Error::Request(e) => Self::Runtime(wasm::Error::Client(e)),
            Error::Status(_)
            | Error::Authentication
            | Error::Credentials
            | Error::Host
            | Error::Untrusted => Self::InvalidConfiguration(error.to_string()),
            Error::Manifest(_) => Self::InvalidArtifact("invalid OCI manifest"),
            Error::Layer => {
                Self::InvalidArtifact("expected one application/wasm layer with a SHA-256 digest")
            }
            Error::ManifestDigest => Self::InvalidArtifact("OCI manifest digest mismatch"),
            Error::BlobDigest => Self::InvalidArtifact("OCI layer size or digest mismatch"),
        }
    }
}

type Result<T> = std::result::Result<T, Error>;

struct Reference<'a> {
    base: Url,
    registry: &'a str,
    repo: &'a str,
    version: &'a str,
    pin: Option<&'a str>,
}

impl<'a> Reference<'a> {
    fn parse(value: &'a str) -> Result<Self> {
        // Validate OCI syntax but keep the exact configured host and require an explicit version.
        let image: Image = value.parse().map_err(|_| Error::Reference)?;
        let (registry, rest) = value.split_once('/').ok_or(Error::Reference)?;
        let (repo, version, pin) = match (image.tag(), image.digest()) {
            (None, Some(digest)) => {
                let (repo, version) = rest.split_once('@').ok_or(Error::Reference)?;
                let pin = version
                    .strip_prefix("sha256:")
                    .filter(|s| valid_digest(s))
                    .ok_or(Error::Reference)?;
                if version != digest {
                    return Err(Error::Reference);
                }
                (repo, version, Some(pin))
            }
            (Some(tag), None) => {
                let (repo, version) = rest.rsplit_once(':').ok_or(Error::Reference)?;
                if version != tag || !version.is_ascii() {
                    return Err(Error::Reference);
                }
                (repo, version, None)
            }
            _ => return Err(Error::Reference),
        };
        let base = auth::origin(registry)
            .map_err(|_| Error::Reference)?
            .join(&format!("v2/{repo}/"))
            .map_err(|_| Error::Reference)?;
        Ok(Self {
            base,
            registry,
            repo,
            version,
            pin,
        })
    }

    async fn pull(&self, http: &impl Fetch) -> Result<Vec<u8>> {
        let manifest = self
            .base
            .join(&format!("manifests/{}", self.version))
            .map_err(|_| Error::Reference)?;
        let raw = http.get(manifest, MANIFEST, 1 << 20).await?;
        if self.pin.is_some_and(|pin| pin != wasm::digest(&raw)) {
            return Err(Error::ManifestDigest);
        }
        let index: ImageManifest = serde_json::from_slice(&raw)?;
        let [layer] = index.layers().as_slice() else {
            return Err(Error::Layer);
        };
        let digest = layer.digest();
        if index.schema_version() != 2
            || index.media_type() != &Some(MediaType::ImageManifest)
            || layer.media_type().as_ref() != WASM
            || digest.algorithm() != &DigestAlgorithm::Sha256
        {
            return Err(Error::Layer);
        }
        if layer.size() > MAX_BYTES {
            return Err(Error::Limit);
        }
        let blob = self
            .base
            .join(&format!("blobs/{digest}"))
            .map_err(|_| Error::Reference)?;
        let bytes = http
            .get(blob, "application/octet-stream", layer.size())
            .await?;
        if bytes.len() as u64 != layer.size() || digest.digest() != wasm::digest(&bytes) {
            return Err(Error::BlobDigest);
        }
        Ok(bytes)
    }
}

#[async_trait::async_trait]
trait Fetch: Sync {
    async fn get(&self, url: Url, accept: &str, limit: u64) -> Result<Vec<u8>>;
}

async fn bounded(mut response: reqwest::Response, limit: u64) -> Result<Vec<u8>> {
    if matches!(
        response.status(),
        reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN
    ) {
        return Err(Error::Authentication);
    }
    if response.status() != reqwest::StatusCode::OK {
        return Err(Error::Status(response.status()));
    }
    if response.content_length().is_some_and(|n| n > limit) {
        return Err(Error::Limit);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(reqwest::Error::without_url)?
    {
        if chunk.len() > limit as usize - body.len() {
            return Err(Error::Limit);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

pub(super) async fn pull(
    reference: &str,
    docker_auth: bool,
    token_hosts: &[String],
) -> Result<Vec<u8>> {
    let source = Reference::parse(reference)?;
    let client = Client::builder()
        .https_only(true)
        .redirect(Policy::none())
        .timeout(Duration::from_secs(30))
        .build()?;
    let credentials = if docker_auth {
        Some(auth::docker_login(source.registry).await?)
    } else {
        None
    };
    let session = auth::Session::new(&source, client, credentials, token_hosts)?;
    source.pull(&session).await
}
