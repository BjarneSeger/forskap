//! Registry credentials and challenge responses live for one pull.
use docker_credential::DockerCredential;
use http_auth::ChallengeParser;
use reqwest::{
    Client, RequestBuilder, StatusCode, Url,
    header::{ACCEPT, HeaderMap, WWW_AUTHENTICATE},
};
use serde::Deserialize;
use tokio::sync::OnceCell;

use super::{Error, Fetch, Reference, Result, bounded};

pub(super) fn origin(host: &str) -> Result<Url> {
    if host.is_empty()
        || host.ends_with(':')
        || !host
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b".-:".contains(&c))
    {
        return Err(Error::Host);
    }
    Url::parse(&format!("https://{host}/")).map_err(|_| Error::Host)
}

pub(super) struct Session<'a> {
    source: &'a Reference<'a>,
    client: Client,
    trusted: Vec<Url>,
    credentials: Option<DockerCredential>,
    authorization: OnceCell<Authorization>,
}

enum Authorization {
    Basic,
    Bearer(String),
}

#[derive(Deserialize)]
struct Token {
    token: Option<String>,
    access_token: Option<String>,
}

enum Challenge {
    Basic,
    Bearer { realm: Url, service: Option<String> },
}

fn challenge(headers: &HeaderMap) -> Result<Challenge> {
    let mut basic = false;
    for header in headers.get_all(WWW_AUTHENTICATE) {
        let value = header.to_str().map_err(|_| Error::Authentication)?;
        for parsed in ChallengeParser::new(value) {
            let item = parsed.map_err(|_| Error::Authentication)?;
            if item.scheme.eq_ignore_ascii_case("Bearer") {
                let param = |name: &str| {
                    item.params
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case(name))
                        .map(|(_, v)| v.to_unescaped())
                };
                let realm = param("realm").ok_or(Error::Authentication)?;
                return Ok(Challenge::Bearer {
                    realm: Url::parse(&realm).map_err(|_| Error::Untrusted)?,
                    service: param("service"),
                });
            }
            basic |= item.scheme.eq_ignore_ascii_case("Basic");
        }
    }
    basic
        .then_some(Challenge::Basic)
        .ok_or(Error::Authentication)
}

pub(super) async fn docker_login(registry: &str) -> Result<DockerCredential> {
    let registry = match registry {
        "docker.io" | "registry-1.docker.io" | "index.docker.io" => "https://index.docker.io/v1/",
        host => host,
    }
    .to_owned();
    // Helper errors can contain private stdout and stderr.
    let task = tokio::task::spawn_blocking(move || docker_credential::get_credential(&registry));
    match tokio::time::timeout(std::time::Duration::from_secs(30), task).await {
        Ok(Ok(Ok(credential))) => Ok(credential),
        _ => Err(Error::Credentials),
    }
}

impl<'a> Session<'a> {
    pub(super) fn new(
        source: &'a Reference<'a>,
        client: Client,
        credentials: Option<DockerCredential>,
        hosts: &[String],
    ) -> Result<Self> {
        let trusted = hosts.iter().map(|s| origin(s)).collect::<Result<_>>()?;
        Ok(Self {
            source,
            client,
            trusted,
            credentials,
            authorization: OnceCell::new(),
        })
    }

    fn basic(&self, request: RequestBuilder) -> Result<RequestBuilder> {
        match &self.credentials {
            Some(DockerCredential::UsernamePassword(user, pass)) => {
                Ok(request.basic_auth(user, Some(pass)))
            }
            _ => Err(Error::Authentication),
        }
    }

    fn token_request(&self, mut realm: Url, service: Option<String>) -> Result<RequestBuilder> {
        if realm.scheme() != self.source.base.scheme()
            || !realm.username().is_empty()
            || realm.password().is_some()
            || realm.query().is_some()
            || realm.fragment().is_some()
            || (realm.origin() != self.source.base.origin()
                && !self.trusted.iter().any(|u| u.origin() == realm.origin()))
        {
            return Err(Error::Untrusted);
        }
        // Never accept push access or another repository from the challenge.
        let scope = format!("repository:{}:pull", self.source.repo);
        let mut params = vec![("scope", scope.as_str())];
        if let Some(service) = service.as_deref() {
            params.push(("service", service));
        }
        if let Some(DockerCredential::IdentityToken(token)) = &self.credentials {
            params.extend([
                ("grant_type", "refresh_token"),
                ("refresh_token", token.as_str()),
                ("client_id", "forskapd"),
            ]);
            return Ok(self.client.post(realm).form(&params));
        }
        realm.query_pairs_mut().extend_pairs(params);
        let request = self.client.get(realm);
        if self.credentials.is_some() {
            self.basic(request)
        } else {
            Ok(request)
        }
    }

    async fn authorize(&self, headers: &HeaderMap) -> Result<Authorization> {
        let Challenge::Bearer { realm, service } = challenge(headers)? else {
            return Ok(Authorization::Basic);
        };
        let response = self
            .token_request(realm, service)?
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;
        let bytes = bounded(response, 64 << 10).await?;
        let token: Token = serde_json::from_slice(&bytes).map_err(|_| Error::Authentication)?;
        let value = [token.token, token.access_token]
            .into_iter()
            .flatten()
            .find(|s| !s.trim().is_empty())
            .ok_or(Error::Authentication)?;
        Ok(Authorization::Bearer(value))
    }
}

#[async_trait::async_trait]
impl Fetch for Session<'_> {
    async fn get(&self, url: Url, accept: &str, limit: u64) -> Result<Vec<u8>> {
        if url.origin() != self.source.base.origin() {
            return Err(Error::Untrusted);
        }
        let request = || self.client.get(url.clone()).header(ACCEPT, accept);
        let auth = match self.authorization.get() {
            Some(auth) => auth,
            None => {
                let response = request()
                    .send()
                    .await
                    .map_err(reqwest::Error::without_url)?;
                if response.status() != StatusCode::UNAUTHORIZED {
                    return bounded(response, limit).await;
                }
                self.authorization
                    .get_or_try_init(|| self.authorize(response.headers()))
                    .await?
            }
        };
        let authorized = match auth {
            Authorization::Basic => self.basic(request())?,
            Authorization::Bearer(token) => request().bearer_auth(token),
        };
        let response = authorized
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;
        bounded(response, limit).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::AUTHORIZATION;

    #[tokio::test]
    async fn only_explicit_https_origins_can_receive_credentials() -> Result<()> {
        let source = Reference::parse("registry.invalid/team/demo:stable")?;
        let mut session =
            Session::new(&source, Client::new(), None, &["login.invalid:8443".into()])?;
        let request =
            |session: &Session<'_>, url: &str| session.token_request(url.parse().unwrap(), None);
        let trusted = "https://login.invalid:8443/token";
        let anonymous = request(&session, trusted)?.build()?;
        assert!(!anonymous.headers().contains_key(AUTHORIZATION));
        assert!(session.basic(session.client.get(trusted)).is_err());

        session.credentials = Some(DockerCredential::IdentityToken("private".into()));
        for url in [
            "http://registry.invalid/token",
            "https://login.invalid/token",
            "https://registry.invalid.evil.invalid/token",
            "https://user@registry.invalid/token",
            "https://login.invalid:8443/token?scope=repository:other:push",
        ] {
            assert!(matches!(request(&session, url), Err(Error::Untrusted)));
        }
        let refresh = request(&session, trusted)?.build()?;
        assert_eq!(refresh.method(), reqwest::Method::POST);
        assert_eq!(refresh.url().as_str(), trusted);
        let body = std::str::from_utf8(refresh.body().unwrap().as_bytes().unwrap()).unwrap();
        assert!(
            body.contains("grant_type=refresh_token") && body.contains("refresh_token=private")
        );
        assert!(origin("https://login.invalid").is_err());
        assert!(origin("login.invalid/path").is_err());
        Ok(())
    }
}
