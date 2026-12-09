//! Selects local handling or the configured official Cursor upstream.
use std::time::Instant;

use axum::{
    body::{to_bytes, Body, Bytes},
    extract::Extension,
    http::{header, Request, Response, StatusCode},
};

use crate::Result;

const CURSOR_UPSTREAM: &str = "https://api2.cursor.sh";
const AGENT_UPSTREAM: &str = "https://agentn.api5.cursor.sh";
pub const UPSTREAM_URL_HEADER: &str = "x-server-upstream-url";

#[derive(Clone)]
pub struct CursorProxy {
    clients: crate::network::NetworkClients,
    upstream: String,
}

pub struct BufferedResponse {
    pub status: axum::http::StatusCode,
    pub headers: axum::http::HeaderMap,
    pub body: Bytes,
}

impl BufferedResponse {
    pub fn into_response(self) -> Response<Body> {
        let body = self.body.clone();
        self.with_body(body)
    }

    pub fn with_body(mut self, body: Bytes) -> Response<Body> {
        self.headers.insert(
            header::CONTENT_LENGTH,
            body.len()
                .to_string()
                .parse()
                .expect("body length is always a valid header value"),
        );
        let mut response = Response::new(Body::from(body));
        *response.status_mut() = self.status;
        *response.headers_mut() = self.headers;
        response
    }
}

impl CursorProxy {
    pub fn cursor(clients: crate::network::NetworkClients) -> Self {
        Self {
            clients,
            upstream: CURSOR_UPSTREAM.into(),
        }
    }

    /// Relays calls from Cursor's HTTP/2 agent connection.
    pub fn agent(clients: crate::network::NetworkClients) -> Self {
        Self {
            clients,
            upstream: AGENT_UPSTREAM.into(),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_upstream(
        clients: crate::network::NetworkClients,
        upstream: impl Into<String>,
    ) -> Self {
        Self {
            clients,
            upstream: upstream.into(),
        }
    }

    /// The MITM proxy rewrites every Cursor host to the local backend and
    /// forwards the original URL in a header, so the destination host - not
    /// the router that received the request - decides the HTTP version.
    async fn client_for(&self, url: &str) -> Result<reqwest::Client> {
        let host = reqwest::Url::parse(url)
            .ok()
            .and_then(|url| url.host_str().map(str::to_owned));
        if host.as_deref().is_some_and(is_agent_host) {
            self.clients.cursor_agent_client().await
        } else {
            self.clients.cursor_client().await
        }
    }

    pub(crate) fn network(&self) -> &crate::network::NetworkClients {
        &self.clients
    }
}

/// Cursor's agent backends only answer over HTTP/2; every other Cursor host
/// also accepts HTTP/1.1.
fn is_agent_host(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    matches!(
        host.as_str(),
        "agent.api5.cursor.sh" | "agentn.api5.cursor.sh"
    )
}

pub async fn forward(
    Extension(proxy): Extension<CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    forward_request(&proxy, request, None).await
}

pub(crate) async fn forward_to_service(
    proxy: &CursorProxy,
    request: Request<Body>,
    service_url: &str,
) -> Result<Response<Body>> {
    forward_request(proxy, request, Some(service_url)).await
}

async fn read_small_body(body: Body) -> std::result::Result<Bytes, crate::Error> {
    axum::body::to_bytes(body, 64 * 1024)
        .await
        .map_err(|error| crate::Error::Protocol(format!("cannot read the request body: {error}")))
}

fn response_headers_of(upstream: &reqwest::Response) -> axum::http::HeaderMap {
    let mut headers = axum::http::HeaderMap::new();
    if let Some(content_type) = upstream.headers().get(reqwest::header::CONTENT_TYPE) {
        if let Ok(value) = axum::http::HeaderValue::from_bytes(content_type.as_bytes()) {
            headers.insert(header::CONTENT_TYPE, value);
        }
    }
    headers
}

/// Answers the client's OAuth refresh with a local token session. The stored
/// local refresh token cannot pass upstream validation, and an `invalid_grant`
/// response makes Cursor show the login wall.
fn local_oauth_token_response() -> Result<Response<Body>> {
    let token = crate::local_app::local_cursor_token()?;
    let body = serde_json::json!({
        "access_token": token,
        "token_type": "Bearer",
        "expires_in": 3_153_600,
        "scope": "openid profile email",
    });
    let mut response = Response::new(Body::from(body.to_string()));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("application/json"),
    );
    Ok(response)
}

/// Whether this refresh-token grant body carries the local session's token.
/// Cursor 3.33 sends the grant as JSON (`{"grant_type":"refresh_token",...}`);
/// older clients and some surfaces still post it form-encoded.
fn is_local_refresh_grant(body: &Bytes) -> bool {
    let Ok(text) = std::str::from_utf8(body) else {
        return false;
    };
    let trimmed = text.trim_start();
    if trimmed.starts_with('{') {
        return serde_json::from_str::<serde_json::Value>(trimmed)
            .ok()
            .and_then(|grant| {
                grant
                    .get("refresh_token")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            })
            .is_some_and(|token| crate::local_app::request_uses_local_token(&token));
    }
    for pair in text.split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        if key != "refresh_token" {
            continue;
        }
        let decoded = value
            .replace("%2B", "+")
            .replace("%2F", "/")
            .replace("%3D", "=");
        return crate::local_app::request_uses_local_token(&decoded);
    }
    false
}

fn local_account_fallback(path: &str, headers: &axum::http::HeaderMap) -> Response<Body> {
    let request_content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    tracing::debug!(path, "local account request answered locally");
    let (content_type, body) = if request_content_type.contains("json") {
        (
            axum::http::HeaderValue::from_static("application/json"),
            Body::from("{}"),
        )
    } else if path.starts_with("/aiserver.") || path.starts_with("/agent.") {
        (
            axum::http::HeaderValue::from_static("application/proto"),
            Body::empty(),
        )
    } else {
        (
            axum::http::HeaderValue::from_static("text/plain"),
            Body::empty(),
        )
    };
    let mut response = Response::new(body);
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, content_type);
    response
}

async fn forward_request(
    proxy: &CursorProxy,
    request: Request<Body>,
    service_url: Option<&str>,
) -> Result<Response<Body>> {
    let started = Instant::now();
    let (parts, body) = request.into_parts();
    let path = parts
        .uri
        .path_and_query()
        .map_or("/", |value| value.as_str())
        .to_owned();
    let url = match service_url {
        Some(service_url) => format!("{}{}", service_url.trim_end_matches('/'), path),
        None => upstream_url(&parts.headers, &proxy.upstream, &path)?,
    };

    // The local account has no upstream identity: forwarding an unhandled
    // call with its token makes the real backend answer 401, and Cursor signs
    // the local session out seconds after boot when that happens. Answer such
    // calls with an empty default response instead of leaving the machine.
    if crate::local_app::request_uses_local_cursor_token(&parts.headers) {
        return Ok(local_account_fallback(&path, &parts.headers));
    }

    // The client refreshes its session on startup with the stored refresh
    // token. The local refresh token cannot pass upstream validation, and an
    // `invalid_grant` response makes Cursor show the login wall. Official
    // (authorization-code) grants still forward for real logins.
    let body = if path == "/oauth/token" || path == "/oauth2/token" {
        let buffered = read_small_body(body).await?;
        if is_local_refresh_grant(&buffered) {
            tracing::debug!(path, "answered the local session refresh locally");
            return local_oauth_token_response();
        }
        Body::from(buffered)
    } else {
        body
    };

    let mut headers = parts.headers;
    headers.remove(UPSTREAM_URL_HEADER);
    headers.remove(header::HOST);
    remove_hop_by_hop_headers(&mut headers);

    let client = proxy.client_for(&url).await?;
    let upstream = client
        .request(parts.method.clone(), url)
        .headers(headers)
        .body(reqwest::Body::wrap_stream(body.into_data_stream()))
        .send()
        .await;

    let upstream = match upstream {
        Ok(response) => response,
        Err(error) => {
            tracing::error!(
                method = %parts.method,
                path,
                elapsed_ms = started.elapsed().as_millis(),
                error = ?error,
                "Cursor upstream request failed"
            );
            return Err(error.into());
        }
    };

    let status = upstream.status();
    // While the local account is the active session, an upstream 401 is about
    // the synthetic token, not the user: Cursor treats one as "session
    // revoked" and signs out a second after boot. Answer with the same empty
    // default instead of forwarding it.
    if status == StatusCode::UNAUTHORIZED && crate::local_app::local_session_active() {
        tracing::debug!(
            path,
            "upstream 401 swallowed while the local account is active"
        );
        return Ok(local_account_fallback(
            &path,
            &response_headers_of(&upstream),
        ));
    }
    let mut response_headers = upstream.headers().clone();
    remove_hop_by_hop_headers(&mut response_headers);
    let mut response = Response::new(Body::from_stream(upstream.bytes_stream()));
    *response.status_mut() = status;
    *response.headers_mut() = response_headers;

    tracing::info!(
        method = %parts.method,
        path,
        %status,
        elapsed_ms = started.elapsed().as_millis(),
        "forwarded Cursor backend request"
    );
    Ok(response)
}

pub async fn forward_buffered(
    proxy: &CursorProxy,
    request: Request<Body>,
) -> Result<BufferedResponse> {
    let (parts, body) = request.into_parts();
    let path = parts
        .uri
        .path_and_query()
        .map_or("/", |value| value.as_str());
    let url = upstream_url(&parts.headers, &proxy.upstream, path)?;
    let mut headers = parts.headers;
    headers.remove(UPSTREAM_URL_HEADER);
    headers.remove(header::HOST);
    remove_hop_by_hop_headers(&mut headers);
    headers.insert(
        "connect-accept-encoding",
        axum::http::HeaderValue::from_static("identity"),
    );
    headers.insert(
        header::ACCEPT_ENCODING,
        axum::http::HeaderValue::from_static("identity"),
    );
    let body = to_bytes(body, usize::MAX)
        .await
        .map_err(|error| crate::Error::Protocol(format!("cannot read request body: {error}")))?;
    let upstream = proxy
        .client_for(&url)
        .await?
        .request(parts.method, url)
        .headers(headers)
        .body(body)
        .send()
        .await?;
    let status = upstream.status();
    let mut headers = upstream.headers().clone();
    remove_hop_by_hop_headers(&mut headers);
    let body = upstream.bytes().await?;
    Ok(BufferedResponse {
        status,
        headers,
        body,
    })
}

fn upstream_url(headers: &axum::http::HeaderMap, fallback: &str, path: &str) -> Result<String> {
    let Some(value) = headers.get(UPSTREAM_URL_HEADER) else {
        return Ok(format!("{fallback}{path}"));
    };
    let value = value
        .to_str()
        .map_err(|error| crate::Error::Protocol(format!("invalid upstream URL header: {error}")))?;
    let url = reqwest::Url::parse(value)
        .map_err(|error| crate::Error::Protocol(format!("invalid upstream URL: {error}")))?;
    let host = url.host_str().unwrap_or_default();
    if url.scheme() != "https" || !crate::local_app::proxy_host_allowed(host) {
        return Err(crate::Error::Protocol(
            "upstream URL must target a Cursor HTTPS host".into(),
        ));
    }
    Ok(url.into())
}

fn remove_hop_by_hop_headers(headers: &mut axum::http::HeaderMap) {
    let connection_headers = headers
        .get(header::CONNECTION)
        .and_then(|value| value.to_str().ok())
        .map(|value| {
            value
                .split(',')
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    for name in connection_headers {
        headers.remove(name);
    }
    for name in [
        header::CONNECTION,
        header::PROXY_AUTHENTICATE,
        header::PROXY_AUTHORIZATION,
        header::TE,
        header::TRAILER,
        header::TRANSFER_ENCODING,
        header::UPGRADE,
    ] {
        headers.remove(name);
    }
    headers.remove("keep-alive");
}

#[cfg(test)]
mod tests {
    use super::is_agent_host;

    #[test]
    fn agent_hosts_are_the_only_ones_needing_http2() {
        for host in [
            "agent.api5.cursor.sh",
            "agentn.api5.cursor.sh",
            "AGENTN.API5.CURSOR.SH.",
        ] {
            assert!(is_agent_host(host), "{host}");
        }
        for host in [
            "api2.cursor.sh",
            "api3.cursor.sh",
            "api5.cursor.sh",
            "example.com",
            "",
        ] {
            assert!(!is_agent_host(host), "{host}");
        }
    }
}

#[cfg(test)]
mod local_account_fallback_tests {
    use super::*;
    use axum::body::to_bytes;
    use axum::http::HeaderValue;

    fn headers(content_type: &str) -> axum::http::HeaderMap {
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_str(content_type).unwrap(),
        );
        headers
    }

    #[test]
    fn only_the_local_refresh_token_is_answered_locally() {
        let local = crate::local_app::local_cursor_token().unwrap();
        let grant = |token: &str| {
            Bytes::from(format!(
                "grant_type=refresh_token&refresh_token={}&client_id=cursor-client",
                token
            ))
        };
        assert!(is_local_refresh_grant(&grant(&local)));
        assert!(is_local_refresh_grant(&grant(&local.replace('+', "%2B"))));
        assert!(!is_local_refresh_grant(&grant("official-refresh-token")));
        assert!(!is_local_refresh_grant(&Bytes::from(
            "grant_type=authorization_code&code=abc"
        )));
        assert!(!is_local_refresh_grant(&Bytes::from("garbage")));
    }

    #[test]
    fn the_json_refresh_grant_from_cursor_3_33_is_answered_locally() {
        let local = crate::local_app::local_cursor_token().unwrap();
        let grant = |token: &str| {
            Bytes::from(
                serde_json::json!({
                    "grant_type": "refresh_token",
                    "client_id": "cursor-client",
                    "refresh_token": token,
                })
                .to_string(),
            )
        };
        assert!(is_local_refresh_grant(&grant(&local)));
        assert!(!is_local_refresh_grant(&grant("official-refresh-token")));
        assert!(!is_local_refresh_grant(&Bytes::from(
            r#"{"grant_type":"authorization_code","code":"abc"}"#
        )));
        assert!(!is_local_refresh_grant(&Bytes::from("{\"broken")));
    }

    #[tokio::test]
    async fn the_local_oauth_response_carries_a_usable_session() {
        let response = local_oauth_token_response().unwrap();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["token_type"], "Bearer");
        let token = value["access_token"].as_str().unwrap();
        assert_eq!(token, crate::local_app::local_cursor_token().unwrap());
        assert!(value["expires_in"].as_u64().unwrap() > 0);
    }

    #[tokio::test]
    async fn grpc_paths_answer_with_an_empty_proto_body() {
        let response = local_account_fallback(
            "/aiserver.v1.DashboardService/GetMe",
            &headers("application/proto"),
        );
        assert_eq!(response.status(), 200);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "application/proto"
        );
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert!(body.is_empty());
    }

    #[tokio::test]
    async fn json_paths_answer_with_an_empty_object() {
        let response = local_account_fallback("/auth/logout", &headers("application/json"));
        assert_eq!(response.status(), 200);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert_eq!(&body[..], b"{}");
    }
}
