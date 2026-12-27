use std::time::Duration;

use base64::{engine::general_purpose::STANDARD, Engine};
use harnx_http_auth::{
    redact::SecretRedactor,
    tls::{credentialed_client_builder, TlsPaths},
    AccessToken, ClientCredentialsProvider,
};
use reqwest::{
    header::{HeaderValue, AUTHORIZATION},
    Client, Method, Request, Response, StatusCode,
};
use tokio::sync::OnceCell;

use crate::destination::guarded_client;

use super::{
    config::{DispatchConfig, Endpoint, Endpoints, OAuthEndpoint},
    error::{DispatchError, DispatchResult},
    headers::{check_header_budget, HeaderPolicy},
    limits::{DispatchLimits, HEADER_COUNT},
    patches::ResultPatch,
    response,
};

pub(super) const INVOCATION_TIMEOUT: Duration = Duration::from_secs(60);
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);

pub(super) struct HttpDispatch {
    pub(super) api: Option<Endpoint>,
    oauth: Option<OAuthEndpoint>,
    tls: TlsMaterial,
    client: OnceCell<HttpClients>,
}

#[derive(Clone)]
struct TlsMaterial {
    cert: Option<std::path::PathBuf>,
    key: Option<std::path::PathBuf>,
    ca: Option<std::path::PathBuf>,
}

struct HttpClients {
    api: Client,
    oauth: Option<ClientCredentialsProvider>,
}

impl HttpDispatch {
    pub(super) fn lazy(endpoints: Endpoints, config: DispatchConfig) -> Self {
        Self {
            api: endpoints.api,
            oauth: endpoints.oauth,
            tls: TlsMaterial {
                cert: config.tls_cert,
                key: config.tls_key,
                ca: config.tls_ca,
            },
            client: OnceCell::new(),
        }
    }

    pub(super) fn has_oauth(&self) -> bool {
        self.oauth.is_some()
    }

    pub(super) async fn execute(
        &self,
        request: Request,
        headers: &HeaderPolicy,
        limits: DispatchLimits,
        patch: ResultPatch<'_>,
    ) -> DispatchResult<serde_json::Value> {
        let clients = self.client.get_or_try_init(|| self.initialize()).await?;
        let method = request.method().clone();
        let (response, sent) = clients.send(request).await?;
        let redactor = build_redactor(headers, clients.oauth.as_ref(), &sent)?;
        response::finish(response, &method, limits, &redactor, patch).await
    }

    async fn initialize(&self) -> DispatchResult<HttpClients> {
        let api = self
            .api
            .clone()
            .ok_or_else(|| DispatchError::transport("operator must configure an API base URL"))?;
        let tls = self.tls.clone();
        let oauth = self.oauth.clone();
        tokio::task::spawn_blocking(move || build_clients(api, tls, oauth))
            .await
            .map_err(|_| DispatchError::transport("HTTP client setup did not complete"))?
    }
}

fn build_clients(
    api: Endpoint,
    tls: TlsMaterial,
    oauth: Option<OAuthEndpoint>,
) -> DispatchResult<HttpClients> {
    let api = build_client(&api, &tls)?;
    let oauth = oauth.map(|oauth| build_provider(oauth, &tls)).transpose()?;
    Ok(HttpClients { api, oauth })
}

fn build_client(endpoint: &Endpoint, tls: &TlsMaterial) -> DispatchResult<Client> {
    const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
    let paths = TlsPaths {
        cert: tls.cert.as_deref(),
        key: tls.key.as_deref(),
        ca: tls.ca.as_deref(),
    };
    let builder = credentialed_client_builder(&paths)
        .map_err(|_| DispatchError::transport("HTTP TLS material could not be loaded"))?;
    guarded_client(builder, endpoint.classes.clone())
        // Keep HTTP parsing bounded even before the adapter checks aggregate
        // header bytes. The extra slot lets it report its own size error.
        .http1_max_headers(HEADER_COUNT + 1)
        .timeout(HTTP_TIMEOUT)
        .connect_timeout(CONNECT_TIMEOUT)
        .build()
        .map_err(|_| DispatchError::transport("HTTP client could not be built"))
}

fn build_provider(
    config: OAuthEndpoint,
    tls: &TlsMaterial,
) -> DispatchResult<ClientCredentialsProvider> {
    let client = build_client(&config.endpoint, tls)?;
    ClientCredentialsProvider::new(
        config.endpoint.url,
        config.client_id,
        &config.secret_file,
        config.scopes,
        client,
    )
    .map_err(|_| DispatchError::transport("OAuth client-secret file could not be loaded"))
}

impl HttpClients {
    async fn send(&self, request: Request) -> DispatchResult<(Response, Vec<AccessToken>)> {
        let Some(provider) = &self.oauth else {
            return Ok((self.exchange(request).await?, Vec::new()));
        };
        let replay = is_safe(request.method())
            .then(|| request.try_clone())
            .flatten();
        let initial = provider
            .token()
            .await
            .map_err(|_| DispatchError::transport("OAuth token acquisition failed"))?;
        let response = self.with_token(request, &initial).await?;
        if response.status() != StatusCode::UNAUTHORIZED {
            return Ok((response, vec![initial]));
        }
        provider.reject(&initial);
        match replay {
            Some(request) => self.replay(request, response, provider, initial).await,
            None => Ok((response, vec![initial])),
        }
    }

    async fn replay(
        &self,
        request: Request,
        unauthorized: Response,
        provider: &ClientCredentialsProvider,
        initial: AccessToken,
    ) -> DispatchResult<(Response, Vec<AccessToken>)> {
        drop(unauthorized);
        let replacement = provider.renew_rejected(&initial).await.map_err(|_| {
            DispatchError::transport("OAuth token renewal after HTTP 401 failed")
                .with_status(StatusCode::UNAUTHORIZED)
        })?;
        let response = self.with_token(request, &replacement).await?;
        if response.status() == StatusCode::UNAUTHORIZED {
            provider.reject(&replacement);
        }
        Ok((response, vec![initial, replacement]))
    }

    async fn with_token(
        &self,
        mut request: Request,
        token: &AccessToken,
    ) -> DispatchResult<Response> {
        request
            .headers_mut()
            .insert(AUTHORIZATION, token.authorization_header());
        check_header_budget(request.headers())?;
        self.exchange(request).await
    }

    async fn exchange(&self, request: Request) -> DispatchResult<Response> {
        self.api
            .execute(request)
            .await
            .map_err(|error| DispatchError::network(&error))
    }
}

fn is_safe(method: &Method) -> bool {
    matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) || method.as_str() == "QUERY"
}

fn build_redactor(
    headers: &HeaderPolicy,
    provider: Option<&ClientCredentialsProvider>,
    sent: &[AccessToken],
) -> DispatchResult<SecretRedactor> {
    let mut secrets: Vec<String> = headers
        .fixed
        .values()
        .filter_map(|value| value.to_str().ok().map(str::to_owned))
        .collect();
    if let Some(authorization) = headers.fixed.get(AUTHORIZATION) {
        authorization_secrets(authorization, &mut secrets);
    }
    for token in sent {
        let header = token.authorization_header();
        if let Ok(text) = header.to_str() {
            secrets.push(text.to_owned());
        }
        authorization_secrets(&header, &mut secrets);
    }
    let additional = secrets.iter().map(String::as_str);
    let error = || DispatchError::transport("upstream response could not be sanitized");
    match provider {
        Some(provider) => provider.response_redactor(additional).map_err(|_| error()),
        None => SecretRedactor::new(additional).map_err(|_| error()),
    }
}

fn authorization_secrets(header: &HeaderValue, secrets: &mut Vec<String>) {
    let Some((scheme, credential)) = header.to_str().ok().and_then(|text| text.split_once(' '))
    else {
        return;
    };
    let credential = credential.trim();
    secrets.push(credential.to_owned());
    if scheme.eq_ignore_ascii_case("basic") {
        if let Some(decoded) = STANDARD
            .decode(credential)
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
        {
            if let Some((name, password)) = decoded.split_once(':') {
                secrets.extend([name.to_owned(), password.to_owned()]);
            }
            secrets.push(decoded);
        }
    }
}
