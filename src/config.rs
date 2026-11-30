//! Where to reach a service, and who signs: parsed and checked up front.

use nostr::prelude::{FromBech32, Keys, PublicKey, SecretKey};

/// The service config or the secret key is unusable.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConfigError {
    /// The server key or the relay list is invalid.
    #[error("Invalid deadhop service config: it needs \"server_pubkey\" (hex or npub) and \"relays\" (ws:// or wss:// URLs).")]
    InvalidConfig,
    /// The server key has the right form but is not a point on the curve, so nothing
    /// can be encrypted to it.
    #[error("Invalid deadhop service config: the server key is not a valid public key.")]
    InvalidServerKey,
    /// The secret key is neither an `nsec` nor 64 hex characters.
    #[error("Enter an nsec or a 64-character hex secret key")]
    InvalidSecretKey,
}

/// Where to reach a deadhop service: its public key and the relays it listens on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceConfig {
    /// Lowercase hex public key.
    pub server_pubkey: String,
    /// `wss://` (or `ws://`) relays shared with the service, 1 to 8.
    pub relays: Vec<String>,
}

fn is_hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Accept a hex key, `npub` or `nprofile` (with or without `nostr:`); return lowercase hex.
///
/// Returns `None` for anything else, including an `nsec`.
pub fn normalize_pubkey(value: &str) -> Option<String> {
    let v = value.trim();
    let v = v.strip_prefix("nostr:").unwrap_or(v);
    if is_hex64(v) {
        return Some(v.to_ascii_lowercase());
    }
    if v.starts_with("npub1") || v.starts_with("nprofile1") {
        return PublicKey::from_bech32(v).ok().map(|pk| pk.to_hex());
    }
    None
}

/// `wss?://\S+`: a websocket scheme, then at least one character and no whitespace.
fn is_relay_url(url: &str) -> bool {
    let rest = url
        .strip_prefix("wss://")
        .or_else(|| url.strip_prefix("ws://"));
    matches!(rest, Some(r) if !r.is_empty() && !r.chars().any(char::is_whitespace))
}

/// Validate where to reach the service.
///
/// `server_pubkey` is hex, `npub` or `nprofile`; `relays` are 1 to 8 `ws://` or
/// `wss://` URLs.
pub fn parse_config<S: AsRef<str>>(
    server_pubkey: &str,
    relays: &[S],
) -> Result<ServiceConfig, ConfigError> {
    let hex = normalize_pubkey(server_pubkey).ok_or(ConfigError::InvalidConfig)?;
    if !(1..=8).contains(&relays.len()) || !relays.iter().all(|r| is_relay_url(r.as_ref())) {
        return Err(ConfigError::InvalidConfig);
    }
    Ok(ServiceConfig {
        server_pubkey: hex,
        relays: relays.iter().map(|r| r.as_ref().to_string()).collect(),
    })
}

/// Parse an `nsec` or 64-character hex secret key.
pub(crate) fn parse_secret(value: &str) -> Result<Keys, ConfigError> {
    let v = value.trim();
    let parsed = if is_hex64(v) {
        SecretKey::from_hex(&v.to_ascii_lowercase()).ok()
    } else if v.starts_with("nsec1") {
        SecretKey::from_bech32(v).ok()
    } else {
        None
    };
    parsed.map(Keys::new).ok_or(ConfigError::InvalidSecretKey)
}
