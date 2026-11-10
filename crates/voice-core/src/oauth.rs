//! OAuth 2.0 for MCP servers, the parts that don't touch the network: PKCE, the authorization
//! address and reading the address the browser was sent back to (the paste-back flow), the token
//! requests, the device grant (RFC 8628) and discovery (RFC 9728 protected-resource metadata, RFC
//! 8414 authorization-server metadata).
//!
//! Which flow: the device grant where the provider allows it (the device shows a code and a QR
//! code; the owner signs in on a phone). Google doesn't allow Calendar scopes there, so for Google
//! the owner signs in from the device's web page and pastes back the address the browser ends on
//! (`http://localhost/...?code=...`), which [`parse_redirect`] reads.

use serde_json::Value;
use sha2::{Digest, Sha256};

/// Where a provider takes requests.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Endpoints {
    pub authorization: Option<String>,
    pub token: String,
    pub device_authorization: Option<String>,
}

/// The PKCE challenge (S256) for `verifier` (43–128 characters of `A-Za-z0-9-._~`).
pub fn pkce_challenge(verifier: &str) -> String {
    base64url(&Sha256::digest(verifier.as_bytes()))
}

/// A PKCE verifier or `state` from random bytes.
pub fn random_token(bytes: &[u8]) -> String {
    base64url(bytes)
}

/// Base64url without padding.
pub fn base64url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = (u32::from(chunk[0]) << 16) | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8) | u32::from(*chunk.get(2).unwrap_or(&0));
        let chars = chunk.len() + 1;
        for i in 0..chars {
            out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}

/// `application/x-www-form-urlencoded` pairs.
pub fn form(pairs: &[(&str, &str)]) -> String {
    pairs.iter().map(|(k, v)| format!("{}={}", encode(k), encode(v))).collect::<Vec<_>>().join("&")
}

fn encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = |b: u8| (b as char).to_digit(16);
                if let (Some(high), Some(low)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                    out.push((high * 16 + low) as u8);
                    i += 3;
                    continue;
                }
                out.push(b'%');
            }
            b'+' => out.push(b' '),
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The address the owner opens to sign in (authorization code with PKCE).
pub fn authorize_url(endpoints: &Endpoints, client_id: &str, redirect_uri: &str, scopes: &[&str], state: &str, challenge: &str) -> Option<String> {
    let base = endpoints.authorization.as_ref()?;
    let separator = if base.contains('?') { '&' } else { '?' };
    let query = form(&[
        ("response_type", "code"),
        ("client_id", client_id),
        ("redirect_uri", redirect_uri),
        ("scope", &scopes.join(" ")),
        ("state", state),
        ("code_challenge", challenge),
        ("code_challenge_method", "S256"),
        // A refresh token, so the device stays signed in (Google wants both).
        ("access_type", "offline"),
        ("prompt", "consent"),
    ]);
    Some(format!("{base}{separator}{query}"))
}

/// The code in the address the browser ended on after signing in, checked against `state`.
pub fn parse_redirect(pasted: &str, state: &str) -> Result<String, String> {
    let query = pasted.trim().split_once('?').map_or(pasted.trim(), |(_, q)| q);
    let query = query.split('#').next().unwrap_or_default();
    let get = |key: &str| query.split('&').filter_map(|p| p.split_once('=')).find(|(k, _)| *k == key).map(|(_, v)| decode(v));
    if let Some(error) = get("error") {
        return Err(format!("the sign-in was refused: {error}"));
    }
    match (get("code"), get("state")) {
        (Some(code), Some(s)) if s == state && !code.is_empty() => Ok(code),
        (Some(_), _) => Err("that address belongs to a different sign-in; start again".into()),
        (None, _) => Err("that address has no sign-in code; paste the whole address from the browser".into()),
    }
}

/// The token request for a code (with the PKCE verifier).
pub fn code_request(code: &str, verifier: &str, client_id: &str, client_secret: Option<&str>, redirect_uri: &str) -> String {
    let mut pairs = vec![
        ("grant_type", "authorization_code"),
        ("code", code),
        ("code_verifier", verifier),
        ("client_id", client_id),
        ("redirect_uri", redirect_uri),
    ];
    if let Some(secret) = client_secret {
        pairs.push(("client_secret", secret));
    }
    form(&pairs)
}

/// The token request that renews an access token, narrowed to `scopes` when given.
pub fn refresh_request(refresh_token: &str, client_id: &str, client_secret: Option<&str>, scopes: &[&str]) -> String {
    let scope = scopes.join(" ");
    let mut pairs = vec![("grant_type", "refresh_token"), ("refresh_token", refresh_token), ("client_id", client_id)];
    if let Some(secret) = client_secret {
        pairs.push(("client_secret", secret));
    }
    if !scopes.is_empty() {
        pairs.push(("scope", &scope));
    }
    form(&pairs)
}

/// The device grant's first request.
pub fn device_request(client_id: &str, scopes: &[&str]) -> String {
    form(&[("client_id", client_id), ("scope", &scopes.join(" "))])
}

/// The device grant's polling request.
pub fn device_poll_request(device_code: &str, client_id: &str, client_secret: Option<&str>) -> String {
    let mut pairs = vec![("grant_type", "urn:ietf:params:oauth:grant-type:device_code"), ("device_code", device_code), ("client_id", client_id)];
    if let Some(secret) = client_secret {
        pairs.push(("client_secret", secret));
    }
    form(&pairs)
}

/// What the owner is shown to sign in on another device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceStart {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    /// With the code filled in (for a QR code), when the provider gives one.
    pub verification_uri_complete: Option<String>,
    /// Seconds between polls.
    pub interval: u64,
    pub expires_in: u64,
}

pub fn parse_device_start(body: &str) -> Result<DeviceStart, String> {
    let v: Value = serde_json::from_str(body).map_err(|e| format!("not JSON: {e}"))?;
    let text = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
    Ok(DeviceStart {
        device_code: text("device_code").ok_or("no device_code")?,
        user_code: text("user_code").ok_or("no user_code")?,
        verification_uri: text("verification_uri").or_else(|| text("verification_url")).ok_or("no verification_uri")?,
        verification_uri_complete: text("verification_uri_complete"),
        interval: v.get("interval").and_then(Value::as_u64).unwrap_or(5).clamp(1, 60),
        expires_in: v.get("expires_in").and_then(Value::as_u64).unwrap_or(600),
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: Option<String>,
    /// Seconds the access token lasts.
    pub expires_in: Option<u64>,
    pub scope: Option<String>,
}

/// A token endpoint's answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TokenAnswer {
    Granted(Tokens),
    /// Device grant: the owner hasn't finished yet.
    Pending,
    /// Device grant: poll less often.
    SlowDown,
    /// Refused, expired or revoked: sign in again.
    Refused(String),
}

pub fn parse_token_answer(body: &str) -> Result<TokenAnswer, String> {
    let v: Value = serde_json::from_str(body).map_err(|e| format!("not JSON: {e}"))?;
    if let Some(error) = v.get("error").and_then(Value::as_str) {
        return Ok(match error {
            "authorization_pending" => TokenAnswer::Pending,
            "slow_down" => TokenAnswer::SlowDown,
            _ => TokenAnswer::Refused(
                v.get("error_description").and_then(Value::as_str).map_or_else(|| error.to_owned(), |d| format!("{error}: {d}")),
            ),
        });
    }
    let access_token = v.get("access_token").and_then(Value::as_str).ok_or("no access_token")?.to_owned();
    Ok(TokenAnswer::Granted(Tokens {
        access_token,
        refresh_token: v.get("refresh_token").and_then(Value::as_str).map(str::to_owned),
        expires_in: v.get("expires_in").and_then(Value::as_u64),
        scope: v.get("scope").and_then(Value::as_str).map(str::to_owned),
    }))
}

/// Where a resource server's metadata lives (RFC 9728): `https://host/.well-known/oauth-protected-resource/path`.
pub fn protected_resource_url(resource: &str) -> Option<String> {
    let (scheme, rest) = resource.split_once("://")?;
    let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    Some(format!("{scheme}://{host}/.well-known/oauth-protected-resource{}", path.trim_end_matches('/')))
}

/// The resource metadata's first authorization server.
pub fn parse_protected_resource(body: &str) -> Result<String, String> {
    let v: Value = serde_json::from_str(body).map_err(|e| format!("not JSON: {e}"))?;
    v.get("authorization_servers")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| "the resource metadata names no authorization server".into())
}

/// Where an issuer's metadata lives (RFC 8414), and OpenID's for those that only have that.
pub fn metadata_urls(issuer: &str) -> Vec<String> {
    let issuer = issuer.trim_end_matches('/');
    let Some((scheme, rest)) = issuer.split_once("://") else { return Vec::new() };
    let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    vec![
        format!("{scheme}://{host}/.well-known/oauth-authorization-server{path}"),
        format!("{issuer}/.well-known/openid-configuration"),
    ]
}

pub fn parse_metadata(body: &str) -> Result<Endpoints, String> {
    let v: Value = serde_json::from_str(body).map_err(|e| format!("not JSON: {e}"))?;
    let text = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
    Ok(Endpoints {
        authorization: text("authorization_endpoint"),
        token: text("token_endpoint").ok_or("the metadata has no token endpoint")?,
        device_authorization: text("device_authorization_endpoint"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_matches_the_rfc_example() {
        // RFC 7636, appendix B.
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert_eq!(pkce_challenge(verifier), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
        assert_eq!(base64url(b"f"), "Zg");
        assert_eq!(base64url(b"fo"), "Zm8");
        assert_eq!(base64url(b"foo"), "Zm9v");
        assert_eq!(random_token(&[0xff; 4]), "_____w");
    }

    #[test]
    fn authorization_and_paste_back() {
        let endpoints = Endpoints { authorization: Some("https://accounts.example.com/o/auth".into()), token: "https://oauth.example.com/token".into(), device_authorization: None };
        let url = authorize_url(&endpoints, "cid", "http://localhost:8765", &["calendar.read", "openid"], "st", "ch").unwrap();
        assert!(url.starts_with("https://accounts.example.com/o/auth?response_type=code&client_id=cid&redirect_uri=http%3A%2F%2Flocalhost%3A8765&scope=calendar.read%20openid&state=st"));
        assert!(url.contains("code_challenge_method=S256"));
        assert_eq!(parse_redirect("http://localhost:8765/?state=st&code=4%2F0Ab&scope=x", "st").unwrap(), "4/0Ab");
        assert!(parse_redirect("http://localhost:8765/?state=other&code=x", "st").unwrap_err().contains("different"));
        assert!(parse_redirect("http://localhost:8765/?error=access_denied&state=st", "st").unwrap_err().contains("access_denied"));
        assert!(parse_redirect("hello", "st").is_err());
        // A "%" before something that isn't two hex digits stays as it is.
        assert_eq!(parse_redirect("http://localhost:8765/?state=st&code=a%a\u{e9}", "st").unwrap(), "a%a\u{e9}");
        let body = code_request("4/0Ab", "v", "cid", Some("sec"), "http://localhost:8765");
        assert_eq!(body, "grant_type=authorization_code&code=4%2F0Ab&code_verifier=v&client_id=cid&redirect_uri=http%3A%2F%2Flocalhost%3A8765&client_secret=sec");
        assert_eq!(refresh_request("r", "cid", None, &["a", "b"]), "grant_type=refresh_token&refresh_token=r&client_id=cid&scope=a%20b");
    }

    #[test]
    fn device_grant() {
        let start = parse_device_start(r#"{"device_code":"dc","user_code":"ABCD-EFGH","verification_uri":"https://example.com/device","interval":0,"expires_in":900}"#).unwrap();
        assert_eq!((start.user_code.as_str(), start.interval, start.verification_uri_complete), ("ABCD-EFGH", 1, None));
        assert_eq!(parse_token_answer(r#"{"error":"authorization_pending"}"#).unwrap(), TokenAnswer::Pending);
        assert_eq!(parse_token_answer(r#"{"error":"slow_down"}"#).unwrap(), TokenAnswer::SlowDown);
        assert_eq!(parse_token_answer(r#"{"error":"expired_token","error_description":"too late"}"#).unwrap(), TokenAnswer::Refused("expired_token: too late".into()));
        let TokenAnswer::Granted(tokens) = parse_token_answer(r#"{"access_token":"at","refresh_token":"rt","expires_in":3599,"token_type":"Bearer"}"#).unwrap() else { panic!() };
        assert_eq!((tokens.access_token.as_str(), tokens.refresh_token.as_deref(), tokens.expires_in), ("at", Some("rt"), Some(3599)));
        assert!(device_poll_request("dc", "cid", None).starts_with("grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code&device_code=dc"));
    }

    #[test]
    fn discovery() {
        assert_eq!(protected_resource_url("https://calendarmcp.googleapis.com/mcp/v1").unwrap(), "https://calendarmcp.googleapis.com/.well-known/oauth-protected-resource/mcp/v1");
        assert_eq!(parse_protected_resource(r#"{"resource":"x","authorization_servers":["https://accounts.google.com"]}"#).unwrap(), "https://accounts.google.com");
        assert_eq!(metadata_urls("https://login.example.com/tenant/v2.0")[0], "https://login.example.com/.well-known/oauth-authorization-server/tenant/v2.0");
        let e = parse_metadata(r#"{"authorization_endpoint":"https://a/auth","token_endpoint":"https://a/token","device_authorization_endpoint":"https://a/device"}"#).unwrap();
        assert_eq!(e.device_authorization.as_deref(), Some("https://a/device"));
        assert!(parse_metadata("{}").is_err());
    }
}
