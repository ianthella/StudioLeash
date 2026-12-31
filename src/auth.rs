use std::fmt;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::State;
use axum::http::{header, Request, Response, StatusCode};
use axum::middleware::Next;
use thiserror::Error;

/// A bearer token generated at launch. The inner value is never logged.
pub struct BearerToken(String);

impl BearerToken {
    pub fn generate() -> Result<Self, AuthError> {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).map_err(|err| AuthError::Generation(err.to_string()))?;
        let mut hex = String::with_capacity(bytes.len() * 2);
        for byte in bytes {
            hex.push_str(&format!("{byte:02x}"));
        }
        Ok(Self(hex))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for BearerToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("BearerToken(***)")
    }
}

#[derive(Debug, Error)]
pub enum AuthError {
    #[error("could not generate bearer token: {0}")]
    Generation(String),
}

/// True when the Authorization header is `Bearer <expected>`.
/// The scheme is case-insensitive. The token is compared in constant time.
pub fn token_matches(authorization: Option<&str>, expected: &str) -> bool {
    let Some(authorization) = authorization else {
        return false;
    };
    let Some(token) = authorization
        .split_once(' ')
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("Bearer"))
        .map(|(_, token)| token.trim())
    else {
        return false;
    };
    constant_time_eq(token.as_bytes(), expected.as_bytes())
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff: u8 = if a.len() == b.len() { 0 } else { 1 };
    let len = a.len().max(b.len());
    for i in 0..len {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        diff |= x ^ y;
    }
    diff == 0
}

pub async fn require_bearer(
    State(token): State<Arc<BearerToken>>,
    request: Request<Body>,
    next: Next,
) -> Response<Body> {
    let authorization = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    if token_matches(authorization, token.as_str()) {
        return next.run(request).await;
    }
    let mut response = Response::new(Body::from("Unauthorized\n"));
    *response.status_mut() = StatusCode::UNAUTHORIZED;
    response.headers_mut().insert(
        header::WWW_AUTHENTICATE,
        header::HeaderValue::from_static("Bearer"),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_only_the_exact_token() {
        assert!(token_matches(Some("Bearer abc123"), "abc123"));
        assert!(token_matches(Some("bearer abc123"), "abc123"));
        assert!(token_matches(Some("BEARER  abc123"), "abc123"));
        assert!(!token_matches(Some("Bearer abc124"), "abc123"));
        assert!(!token_matches(Some("Bearer abc1234"), "abc123"));
        assert!(!token_matches(Some("Basic abc123"), "abc123"));
        assert!(!token_matches(Some("abc123"), "abc123"));
        assert!(!token_matches(None, "abc123"));
    }

    #[test]
    fn constant_time_eq_cases() {
        assert!(constant_time_eq(b"", b""));
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"abcd"));
        assert!(!constant_time_eq(b"abcd", b"abc"));
    }

    #[test]
    fn generated_tokens_look_random() {
        let first = BearerToken::generate().expect("generate");
        let second = BearerToken::generate().expect("generate");
        assert_eq!(first.as_str().len(), 64);
        assert!(first.as_str().chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(first.as_str(), second.as_str());
        assert!(!format!("{first:?}").contains(first.as_str()));
    }
}
