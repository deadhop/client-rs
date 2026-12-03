//! Strict validation of everything that crosses a trust boundary.
//!
//! Every answer from the service is checked before any of it reaches the caller:
//! unexpected or missing fields, out-of-range numbers and a payment URI that does
//! not pay exactly the address and amount shown are all refused.

use std::fmt;

use serde::Serialize;
use serde_json::{Map, Value};

use crate::error::{Error, ErrorCode};

/// Most satoshis that can ever exist: 21 million bitcoin.
pub const MAX_MONEY_SAT: u64 = 21_000_000 * 100_000_000;

/// Where an invoice is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InvoiceStatus {
    /// Waiting for a payment.
    Pending,
    /// The full amount was seen, not yet with enough confirmations.
    Detected,
    /// The full amount has the required confirmations.
    Confirmed,
    /// The invoice ran out of time. The service may still see a late payment and
    /// confirm it afterwards.
    Expired,
}

impl InvoiceStatus {
    const ALL: [InvoiceStatus; 4] = [
        InvoiceStatus::Pending,
        InvoiceStatus::Detected,
        InvoiceStatus::Confirmed,
        InvoiceStatus::Expired,
    ];

    /// The name the service uses.
    pub fn as_str(self) -> &'static str {
        match self {
            InvoiceStatus::Pending => "pending",
            InvoiceStatus::Detected => "detected",
            InvoiceStatus::Confirmed => "confirmed",
            InvoiceStatus::Expired => "expired",
        }
    }
}

impl fmt::Display for InvoiceStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Bitcoin network the service runs on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Network {
    /// Mainnet.
    Bitcoin,
    /// Testnet3.
    Testnet,
    /// Testnet4.
    Testnet4,
    /// Signet.
    Signet,
    /// Regtest.
    Regtest,
}

impl Network {
    const ALL: [Network; 5] = [
        Network::Bitcoin,
        Network::Testnet,
        Network::Testnet4,
        Network::Signet,
        Network::Regtest,
    ];

    /// The name the service uses.
    pub fn as_str(self) -> &'static str {
        match self {
            Network::Bitcoin => "bitcoin",
            Network::Testnet => "testnet",
            Network::Testnet4 => "testnet4",
            Network::Signet => "signet",
            Network::Regtest => "regtest",
        }
    }
}

impl fmt::Display for Network {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// An invoice as the service reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Invoice {
    /// 32 lowercase hex characters. Anyone who has the id can look the invoice up.
    pub id: String,
    /// Native segwit address that receives the payment (fresh per invoice).
    pub address: String,
    /// Amount asked for, in satoshis.
    pub amount_sat: u64,
    /// Written by whoever created the invoice, possibly a stranger: show it as plain text.
    pub memo: String,
    /// Where the invoice is in its life.
    pub status: InvoiceStatus,
    /// Paid to the address so far, confirmed or not.
    pub received_sat: u64,
    /// Paid with at least `confirmations_required` confirmations.
    pub confirmed_sat: u64,
    /// Unix time the invoice was created.
    pub created_at: u64,
    /// Unix time the invoice expires.
    pub expires_at: u64,
    /// Unix time the invoice was settled, if it was.
    pub settled_at: Option<u64>,
    /// `bitcoin:` payment URI for exactly `address` and `amount_sat`.
    pub bip21: String,
    /// Confirmations a payment needs to count (1 to 144).
    pub confirmations_required: u32,
}

/// What the service tells every caller about itself and its limits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ServiceInfo {
    /// The service's name.
    pub name: String,
    /// The service's version.
    pub version: String,
    /// Bitcoin network it runs on.
    pub network: Network,
    /// Whether callers that are not operators may create invoices (with proof of work).
    pub public_invoicing: bool,
    /// Proof of work asked of this caller for each new invoice (0 for operators).
    pub pow_bits: u8,
    /// How far a request's timestamp may be from the service's clock, in seconds.
    pub pow_window_secs: u64,
    /// Fewest confirmations an invoice may require.
    pub min_confirmations: u32,
    /// Invoice lifetime when none is given, in seconds.
    pub default_expiry_secs: u64,
    /// Longest invoice lifetime, in seconds.
    pub max_expiry_secs: u64,
    /// Smallest invoice amount, in satoshis.
    pub min_amount_sat: u64,
    /// Largest invoice amount, in satoshis.
    pub max_amount_sat: u64,
    /// Whether the signing key is one of the service's operators.
    pub is_admin: bool,
}

pub(crate) struct Invalid;

pub(crate) type Checked<T> = Result<T, Invalid>;

/// JSON numbers: whole floats count as integers (as in JavaScript); booleans never do.
pub(crate) fn int(v: &Value, lo: u64, hi: Option<u64>) -> Checked<u64> {
    let Value::Number(n) = v else {
        return Err(Invalid);
    };
    let x = if let Some(u) = n.as_u64() {
        u
    } else if n.is_i64() {
        return Err(Invalid); // negative
    } else {
        let f = n.as_f64().ok_or(Invalid)?;
        // 2^64 is exactly representable; anything at or above it does not fit.
        if !f.is_finite() || f.fract() != 0.0 || f < 0.0 || f >= 18_446_744_073_709_551_616.0 {
            return Err(Invalid);
        }
        f as u64
    };
    if x < lo || hi.is_some_and(|h| x > h) {
        return Err(Invalid);
    }
    Ok(x)
}

fn sats(v: &Value) -> Checked<u64> {
    int(v, 0, Some(MAX_MONEY_SAT))
}

/// Counted in code points, as the service counts them.
fn text(v: &Value, max_chars: usize) -> Checked<String> {
    match v {
        Value::String(s) if s.chars().count() <= max_chars => Ok(s.clone()),
        _ => Err(Invalid),
    }
}

fn boolean(v: &Value) -> Checked<bool> {
    v.as_bool().ok_or(Invalid)
}

fn one_of<T: Copy>(v: &Value, all: &[T], name: fn(T) -> &'static str) -> Checked<T> {
    let s = v.as_str().ok_or(Invalid)?;
    all.iter().copied().find(|x| name(*x) == s).ok_or(Invalid)
}

fn exact<'a>(raw: &'a Value, fields: &[&str]) -> Checked<&'a Map<String, Value>> {
    let obj = raw.as_object().ok_or(Invalid)?;
    if obj.len() != fields.len() || !fields.iter().all(|f| obj.contains_key(*f)) {
        return Err(Invalid);
    }
    Ok(obj)
}

fn is_invoice_id(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// `(bc1|tb1|bcrt1)[02-9ac-hj-np-z]{20,87}`: native segwit only; the charset also
/// rules out anything that could break a URI.
fn is_address(s: &str) -> bool {
    const CHARSET: &[u8] = b"023456789acdefghjklmnpqrstuvwxyz";
    ["bc1", "tb1", "bcrt1"].iter().any(|prefix| {
        s.strip_prefix(prefix).is_some_and(|rest| {
            (20..=87).contains(&rest.len()) && rest.bytes().all(|b| CHARSET.contains(&b))
        })
    })
}

fn matching(v: &Value, check: fn(&str) -> bool) -> Checked<String> {
    match v.as_str() {
        Some(s) if check(s) => Ok(s.to_string()),
        _ => Err(Invalid),
    }
}

/// Whether the payment URI pays exactly the address and amount shown next to it.
pub fn uri_matches(address: &str, amount_sat: u64, bip21: &str) -> bool {
    let (whole, frac) = (amount_sat / 100_000_000, amount_sat % 100_000_000);
    bip21 == format!("bitcoin:{address}?amount={whole}.{frac:08}")
}

const INVOICE_FIELDS: [&str; 12] = [
    "id",
    "address",
    "amount_sat",
    "memo",
    "status",
    "received_sat",
    "confirmed_sat",
    "created_at",
    "expires_at",
    "settled_at",
    "bip21",
    "confirmations_required",
];

const INFO_FIELDS: [&str; 12] = [
    "name",
    "version",
    "network",
    "public_invoicing",
    "pow_bits",
    "pow_window_secs",
    "min_confirmations",
    "default_expiry_secs",
    "max_expiry_secs",
    "min_amount_sat",
    "max_amount_sat",
    "is_admin",
];

fn invoice(raw: &Value) -> Checked<Invoice> {
    let r = exact(raw, &INVOICE_FIELDS)?;
    let settled = &r["settled_at"];
    Ok(Invoice {
        id: matching(&r["id"], is_invoice_id)?,
        address: matching(&r["address"], is_address)?,
        amount_sat: sats(&r["amount_sat"])?,
        memo: text(&r["memo"], 200)?,
        status: one_of(&r["status"], &InvoiceStatus::ALL, InvoiceStatus::as_str)?,
        received_sat: sats(&r["received_sat"])?,
        confirmed_sat: sats(&r["confirmed_sat"])?,
        created_at: int(&r["created_at"], 0, None)?,
        expires_at: int(&r["expires_at"], 0, None)?,
        settled_at: if settled.is_null() {
            None
        } else {
            Some(int(settled, 0, None)?)
        },
        bip21: text(&r["bip21"], 200)?,
        confirmations_required: int(&r["confirmations_required"], 1, Some(144))? as u32,
    })
}

/// Validate an invoice from the service.
///
/// Fails with [`ErrorCode::BadResponse`] on any unexpected or missing field, value
/// out of range, or a `bip21` URI that does not pay exactly `address` and `amount_sat`.
pub fn parse_invoice(raw: &Value) -> Result<Invoice, Error> {
    let inv = invoice(raw).map_err(|_| Error::new(ErrorCode::BadResponse))?;
    if !uri_matches(&inv.address, inv.amount_sat, &inv.bip21) {
        return Err(Error::new(ErrorCode::BadResponse));
    }
    Ok(inv)
}

fn info(raw: &Value) -> Checked<ServiceInfo> {
    let r = exact(raw, &INFO_FIELDS)?;
    Ok(ServiceInfo {
        name: text(&r["name"], 100)?,
        version: text(&r["version"], 40)?,
        network: one_of(&r["network"], &Network::ALL, Network::as_str)?,
        public_invoicing: boolean(&r["public_invoicing"])?,
        pow_bits: int(&r["pow_bits"], 0, Some(64))? as u8,
        pow_window_secs: int(&r["pow_window_secs"], 1, None)?,
        min_confirmations: int(&r["min_confirmations"], 1, Some(144))? as u32,
        default_expiry_secs: int(&r["default_expiry_secs"], 60, None)?,
        max_expiry_secs: int(&r["max_expiry_secs"], 60, None)?,
        min_amount_sat: sats(&r["min_amount_sat"])?,
        max_amount_sat: sats(&r["max_amount_sat"])?,
        is_admin: boolean(&r["is_admin"])?,
    })
}

/// Validate the service's description of itself.
///
/// Fails with [`ErrorCode::BadResponse`] on any unexpected or missing field or value
/// out of range.
pub fn parse_info(raw: &Value) -> Result<ServiceInfo, Error> {
    info(raw).map_err(|_| Error::new(ErrorCode::BadResponse))
}
