//! HTTP transport authentication: a shared bearer token plus `Origin`
//! validation, applied as an axum middleware layer over the `/mcp` and
//! `/upload` routes.
//!
//! Auth is optional and disabled by default; the middleware is always attached
//! to the protected routes so that `Origin` validation (DNS-rebinding defence)
//! runs even when the bearer check is off. Health and readiness routes are left
//! unauthenticated for liveness probes.

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use rand::RngCore;
use secrecy::{ExposeSecret, SecretString};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::mcp::AppState;

/// Resolved authentication state held by [`AppState`]. Cheap to clone.
#[derive(Clone, Default)]
pub struct AuthState {
    /// Optional additive OAuth authority; the legacy token remains accepted.
    pub oauth: Option<Arc<crate::oauth::OAuthState>>,
    /// When true, a valid bearer token is required on protected routes.
    pub enabled: bool,
    /// The expected bearer token, resolved at startup. `None` when auth is off.
    pub token: Option<SecretString>,
    /// Browser `Origin` values permitted to reach the protected routes.
    pub allowed_origins: Arc<Vec<String>>,
}

impl AuthState {
    /// Build a disabled auth state with no token and no origin allow-list.
    pub fn disabled() -> Self {
        Self::default()
    }
}

/// Generate a fresh 256-bit bearer token, rendered as 64 lowercase hex chars.
pub fn generate_token() -> String {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    let mut out = String::with_capacity(64);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Server-only proof of the source authorization, never a reusable bearer.
/// The upload grant cannot survive revocation or expiry of this session.
#[derive(Clone, Debug)]
pub(crate) enum UploadAuthorization {
    OAuth([u8; 32]),
    Control(String),
    Legacy([u8; 32]),
    Local,
}

impl UploadAuthorization {
    pub(crate) fn principal(&self, state: &AppState) -> Option<deep_obsidian_control::Principal> {
        match self {
            Self::OAuth(digest) => state.auth.oauth.as_ref()?.principal_by_digest(digest),
            Self::Control(digest) => state
                .control
                .as_ref()?
                .session_by_digest(digest)
                .ok()
                .flatten(),
            Self::Legacy(_) | Self::Local => None,
        }
    }

    pub(crate) fn valid_for_classic(&self, state: &AppState) -> bool {
        if state.multiuser_enabled() {
            return false;
        }
        match self {
            Self::Local => !state.auth.enabled,
            Self::Legacy(digest) => {
                state.auth.enabled
                    && state.auth.token.as_ref().is_some_and(|token| {
                        let current: [u8; 32] =
                            Sha256::digest(token.expose_secret().as_bytes()).into();
                        bool::from(digest.ct_eq(&current))
                    })
            }
            Self::OAuth(digest) => state
                .auth
                .oauth
                .as_ref()
                .is_some_and(|oauth| oauth.accepts_by_digest(digest)),
            Self::Control(_) => false,
        }
    }

    pub(crate) fn matches(&self, state: &AppState, user_id: &str, version: u64) -> bool {
        self.principal(state)
            .is_some_and(|p| p.user_id == user_id && p.credential_version == version)
    }
}

/// Axum middleware enforcing `Origin` validation (always) and bearer auth (when
/// enabled). Returns `403` for a disallowed origin and `401` (with a
/// bearer challenge) for a missing or invalid token. OAuth mode adds resource
/// metadata discovery; legacy-only challenges remain unchanged.
pub async fn require_auth(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Response {
    let multiuser = match state
        .control
        .as_ref()
        .map(|control| control.enabled())
        .transpose()
    {
        Ok(value) => value.unwrap_or(false),
        Err(_) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                "authentication unavailable",
            )
                .into_response()
        }
    };
    if multiuser {
        if let Some(rejection) = validate_origin(request.headers(), state.auth.as_ref()) {
            return rejection;
        }
        let token = request
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(extract_bearer);
        let authorized = token.and_then(|token| {
            let digest: [u8; 32] = Sha256::digest(token.as_bytes()).into();
            let oauth = UploadAuthorization::OAuth(digest);
            if let Some(principal) = oauth.principal(&state) {
                return Some((principal, oauth));
            }
            let control =
                UploadAuthorization::Control(digest.iter().map(|b| format!("{b:02x}")).collect());
            control.principal(&state).map(|p| (p, control))
        });
        let Some((principal, source)) = authorized else {
            return unauthorized(state.auth.as_ref());
        };
        request.extensions_mut().insert(principal);
        request.extensions_mut().insert(source);
    } else {
        if let Some(rejection) = authorize(request.headers(), state.auth.as_ref()) {
            return rejection;
        }
        let source = if state.auth.enabled {
            let bearer = request
                .headers()
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .and_then(extract_bearer);
            let Some(bearer) = bearer else {
                return unauthorized(state.auth.as_ref());
            };
            let digest: [u8; 32] = Sha256::digest(bearer.as_bytes()).into();
            if state
                .auth
                .oauth
                .as_ref()
                .is_some_and(|oauth| oauth.accepts_by_digest(&digest))
            {
                UploadAuthorization::OAuth(digest)
            } else {
                UploadAuthorization::Legacy(digest)
            }
        } else {
            UploadAuthorization::Local
        };
        request.extensions_mut().insert(source);
    }
    next.run(request).await
}

/// Validate an upload-only bearer for the fixed PUT /upload route. MCP auth
/// never consults UploadStore, and ordinary user bearers cannot select a grant.
pub(crate) fn authorize_upload_grant(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<(String, Option<deep_obsidian_control::Principal>), Response> {
    if let Some(rejection) = validate_origin(headers, state.auth.as_ref()) {
        return Err(rejection);
    }
    let grant = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(extract_bearer)
        .and_then(|token| token.strip_prefix("upload_"));
    let authorized = grant.and_then(|secret| {
        let owner = state.uploads.grant_owner(secret)?;
        let principal = match owner {
            Some((user_id, version)) if state.multiuser_enabled() => Some(
                state
                    .control
                    .as_ref()?
                    .principal(&user_id, version)
                    .ok()??,
            ),
            None if !state.multiuser_enabled() => None,
            _ => return None,
        };
        Some((secret.to_owned(), principal))
    });
    authorized.ok_or_else(|| unauthorized(state.auth.as_ref()))
}

fn unauthorized(auth: &AuthState) -> Response {
    let mut response =
        (StatusCode::UNAUTHORIZED, "missing or invalid bearer token").into_response();
    response.headers_mut().insert(header::WWW_AUTHENTICATE, auth.oauth.as_ref().map_or_else(
        || HeaderValue::from_static("Bearer"),
        |oauth| HeaderValue::from_str(&format!("Bearer resource_metadata=\"{}/.well-known/oauth-protected-resource\", scope=\"obsidian\"", oauth.issuer())).expect("validated issuer"),
    ));
    response
}

fn validate_origin(headers: &HeaderMap, auth: &AuthState) -> Option<Response> {
    if let Some(origin) = headers.get(header::ORIGIN) {
        let origin = origin.to_str().unwrap_or_default();
        if !auth
            .allowed_origins
            .iter()
            .any(|candidate| candidate == origin)
        {
            return Some((StatusCode::FORBIDDEN, "origin not allowed").into_response());
        }
    }
    None
}

/// Pure authorization decision over request headers. Returns `Some(response)`
/// with the rejection to send, or `None` when the request is allowed.
///
/// `Origin` is validated regardless of whether the bearer check is enabled
/// (DNS-rebinding defence): a browser always sends `Origin`, while non-browser
/// MCP clients (Claude Code, curl) omit it and pass through.
fn authorize(headers: &HeaderMap, auth: &AuthState) -> Option<Response> {
    if let Some(rejection) = validate_origin(headers, auth) {
        return Some(rejection);
    }

    let oauth_matches = auth.oauth.as_ref().is_some_and(|oauth| {
        headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(extract_bearer)
            .is_some_and(|token| oauth.accepts(token))
    });
    if auth.enabled && !bearer_matches(headers, auth.token.as_ref()) && !oauth_matches {
        return Some(unauthorized(auth));
    }

    None
}

/// Constant-time comparison of the presented bearer token against the expected
/// value. Returns false if either is absent or they differ.
fn bearer_matches(headers: &HeaderMap, expected: Option<&SecretString>) -> bool {
    let Some(expected) = expected else {
        return false;
    };
    let Some(presented) = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(extract_bearer)
    else {
        return false;
    };
    presented
        .as_bytes()
        .ct_eq(expected.expose_secret().as_bytes())
        .into()
}

/// Extract the token from an `Authorization: Bearer <token>` header value,
/// case-insensitively on the scheme.
fn extract_bearer(header_value: &str) -> Option<&str> {
    let header_value = header_value.trim();
    let (scheme, token) = header_value.split_once(' ')?;
    if scheme.eq_ignore_ascii_case("bearer") {
        let token = token.trim();
        if token.is_empty() {
            None
        } else {
            Some(token)
        }
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_bearer_parses_scheme_case_insensitively() {
        assert_eq!(extract_bearer("Bearer abc"), Some("abc"));
        assert_eq!(extract_bearer("bearer abc"), Some("abc"));
        assert_eq!(extract_bearer("BEARER   abc  "), Some("abc"));
        assert_eq!(extract_bearer("Basic abc"), None);
        assert_eq!(extract_bearer("Bearer "), None);
        assert_eq!(extract_bearer("abc"), None);
    }

    #[test]
    fn generate_token_is_64_hex_chars() {
        let token = generate_token();
        assert_eq!(token.len(), 64);
        assert!(token.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(generate_token(), generate_token());
    }

    fn enabled_auth(token: &str) -> AuthState {
        AuthState {
            enabled: true,
            oauth: None,
            token: Some(SecretString::new(token.to_string())),
            allowed_origins: Arc::new(Vec::new()),
        }
    }

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(
                header::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                HeaderValue::from_str(value).unwrap(),
            );
        }
        map
    }

    #[test]
    fn disabled_auth_allows_unauthenticated_requests() {
        assert!(authorize(&headers(&[]), &AuthState::disabled()).is_none());
    }

    #[test]
    fn enabled_auth_rejects_missing_token_with_401_and_challenge() {
        let response = authorize(&headers(&[]), &enabled_auth("secret")).expect("rejection");
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            response
                .headers()
                .get(header::WWW_AUTHENTICATE)
                .and_then(|value| value.to_str().ok()),
            Some("Bearer")
        );
    }

    #[test]
    fn enabled_auth_rejects_wrong_token() {
        let response = authorize(
            &headers(&[("authorization", "Bearer wrong")]),
            &enabled_auth("secret"),
        )
        .expect("rejection");
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn enabled_auth_accepts_matching_token() {
        assert!(authorize(
            &headers(&[("authorization", "Bearer secret")]),
            &enabled_auth("secret"),
        )
        .is_none());
    }

    #[test]
    fn origin_without_allowlist_is_rejected_even_when_auth_disabled() {
        let response = authorize(
            &headers(&[("origin", "https://evil.example")]),
            &AuthState::disabled(),
        )
        .expect("rejection");
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[test]
    fn allowed_origin_passes_with_valid_token() {
        let auth = AuthState {
            enabled: true,
            oauth: None,
            token: Some(SecretString::new("secret".to_string())),
            allowed_origins: Arc::new(vec!["https://app.example".to_string()]),
        };
        assert!(authorize(
            &headers(&[
                ("origin", "https://app.example"),
                ("authorization", "Bearer secret"),
            ]),
            &auth,
        )
        .is_none());
    }

    #[test]
    fn absent_origin_is_allowed_for_non_browser_clients() {
        // No Origin header + valid token => allowed (Claude Code / curl path).
        assert!(authorize(
            &headers(&[("authorization", "Bearer secret")]),
            &enabled_auth("secret"),
        )
        .is_none());
    }
}
