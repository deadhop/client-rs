//! Every failure the client reports: an [`Error`] with a stable [`ErrorCode`].

use std::fmt;
use std::str::FromStr;

use serde_json::Value;

use crate::challenge::Challenge;

/// Why a call failed. The first eight come from the service itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorCode {
    /// The service refused the request's arguments.
    InvalidParams,
    /// The signing key may not do that.
    Unauthorized,
    /// No invoice has that id.
    NotFound,
    /// The service refused the proof of work (often a wrong clock).
    PowRejected,
    /// Too many requests from this key.
    RateLimited,
    /// The service is at capacity.
    Capacity,
    /// The operator stopped invoicing.
    Paused,
    /// The service failed internally.
    Internal,
    /// The service answered with something this client does not accept.
    BadResponse,
    /// The proof of work could not be computed here.
    PowFailed,
    /// No answer arrived in time.
    Timeout,
    /// No relay could be reached, or none accepted the request.
    Network,
}

impl ErrorCode {
    /// Every code, in the order the protocol lists them.
    pub const ALL: [ErrorCode; 12] = [
        ErrorCode::InvalidParams,
        ErrorCode::Unauthorized,
        ErrorCode::NotFound,
        ErrorCode::PowRejected,
        ErrorCode::RateLimited,
        ErrorCode::Capacity,
        ErrorCode::Paused,
        ErrorCode::Internal,
        ErrorCode::BadResponse,
        ErrorCode::PowFailed,
        ErrorCode::Timeout,
        ErrorCode::Network,
    ];

    /// The stable snake_case name, as every deadhop client spells it.
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::InvalidParams => "invalid_params",
            ErrorCode::Unauthorized => "unauthorized",
            ErrorCode::NotFound => "not_found",
            ErrorCode::PowRejected => "pow_rejected",
            ErrorCode::RateLimited => "rate_limited",
            ErrorCode::Capacity => "capacity",
            ErrorCode::Paused => "paused",
            ErrorCode::Internal => "internal",
            ErrorCode::BadResponse => "bad_response",
            ErrorCode::PowFailed => "pow_failed",
            ErrorCode::Timeout => "timeout",
            ErrorCode::Network => "network",
        }
    }

    /// Whether the service itself sends this code.
    pub fn is_from_service(self) -> bool {
        ErrorCode::ALL[..8].contains(&self)
    }

    /// The fixed text shown for this code.
    pub fn default_message(self) -> &'static str {
        match self {
            ErrorCode::InvalidParams => "The service rejected the request as invalid.",
            ErrorCode::Unauthorized => "This key is not allowed to do that.",
            ErrorCode::NotFound => "Invoice not found.",
            ErrorCode::PowRejected => {
                "Proof of work was rejected. Check that your clock is correct and try again."
            }
            ErrorCode::RateLimited => "Too many requests. Wait a minute and try again.",
            ErrorCode::Capacity => "The service is busy. Try again later.",
            ErrorCode::Paused => "Invoicing is stopped by the operator.",
            ErrorCode::Internal => "The service had an internal error.",
            ErrorCode::BadResponse => "The service sent a response this app does not understand.",
            ErrorCode::PowFailed => "Could not compute the proof of work.",
            ErrorCode::Network => "Could not reach the service.",
            ErrorCode::Timeout => {
                "The service did not answer. It may be offline, still starting, or not listening on these relays."
            }
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The string is not one of the twelve error codes.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown deadhop error code")]
pub struct UnknownErrorCode;

impl FromStr for ErrorCode {
    type Err = UnknownErrorCode;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        ErrorCode::ALL
            .into_iter()
            .find(|c| c.as_str() == s)
            .ok_or(UnknownErrorCode)
    }
}

/// A failed call, with a stable `code` and a message fit to show to people.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct Error {
    /// Why the call failed.
    pub code: ErrorCode,
    /// The code's fixed text, followed by a detail in parentheses when there is one.
    pub message: String,
    /// With [`ErrorCode::Capacity`] only: the spam check that lets the request through.
    challenge: Option<Box<Challenge>>,
}

impl Error {
    /// An error with the code's fixed message.
    pub fn new(code: ErrorCode) -> Self {
        Error {
            code,
            message: code.default_message().to_string(),
            challenge: None,
        }
    }

    /// An error with the code's fixed message and `detail` after it in parentheses
    /// (left out when empty).
    pub fn with_detail(code: ErrorCode, detail: impl AsRef<str>) -> Self {
        let detail = detail.as_ref();
        if detail.is_empty() {
            return Error::new(code);
        }
        Error {
            code,
            message: format!("{} ({detail})", code.default_message()),
            challenge: None,
        }
    }

    /// A [`ErrorCode::Capacity`] error that carries `challenge`.
    pub(crate) fn challenged(challenge: Challenge) -> Self {
        Error {
            challenge: Some(Box::new(challenge)),
            ..Error::new(ErrorCode::Capacity)
        }
    }

    /// The spam check the service asks for, with [`ErrorCode::Capacity`] only.
    ///
    /// `None` when the service is simply busy, or sent a check this client does not
    /// understand. [`Deadhop::create_invoice`](crate::Deadhop::create_invoice) answers
    /// it by itself when it can (see [`Options::on_challenge`](crate::Options::on_challenge)).
    pub fn challenge(&self) -> Option<&Challenge> {
        self.challenge.as_deref()
    }

    /// Map a JSON-RPC error object from the service to an [`Error`].
    ///
    /// Only the reason given for invalid parameters is shown; every other code keeps
    /// its fixed text, so nothing else the service says reaches the caller. Anything
    /// without a known `data.code` is a [`ErrorCode::Network`] error. A `capacity`
    /// error keeps `data.challenge` when it is a well-formed [`Challenge`].
    pub fn from_rpc_error(error: &Value) -> Self {
        let code = error
            .get("data")
            .filter(|d| d.is_object())
            .and_then(|d| d.get("code"))
            .and_then(Value::as_str);
        match code.and_then(|c| c.parse::<ErrorCode>().ok()) {
            Some(ErrorCode::InvalidParams) => match reason(error.get("message")) {
                Some(r) => Error::with_detail(ErrorCode::InvalidParams, r),
                None => Error::new(ErrorCode::InvalidParams),
            },
            // Anything but a well-formed check leaves a plain `capacity`.
            Some(ErrorCode::Capacity) => {
                match error["data"].get("challenge").and_then(Challenge::parse) {
                    Some(challenge) => Error::challenged(challenge),
                    None => Error::new(ErrorCode::Capacity),
                }
            }
            Some(c) if c.is_from_service() => Error::new(c),
            _ => Error::new(ErrorCode::Network),
        }
    }
}

/// Text cut to at most 300 characters (code points).
pub(crate) fn clip(text: &str) -> String {
    text.chars().take(300).collect()
}

fn strip_mcp_prefix(s: &str) -> &str {
    // ^MCP error -?\d+:\s*
    let Some(rest) = s.strip_prefix("MCP error ") else {
        return s;
    };
    let rest = rest.strip_prefix('-').unwrap_or(rest);
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return s;
    }
    match rest[digits..].strip_prefix(':') {
        Some(after) => after.trim_start(),
        None => s,
    }
}

/// Why the service refused a request, in its own words, without protocol prefixes.
fn reason(message: Option<&Value>) -> Option<String> {
    let message = message?.as_str()?;
    let r = strip_mcp_prefix(message);
    let r = match r.strip_prefix("invalid parameters:") {
        Some(after) => after.trim_start(),
        None => r,
    };
    let r = r.trim();
    (!r.is_empty()).then(|| clip(r))
}
