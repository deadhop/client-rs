//! Rust client for [deadhop](https://deadhop.run): create on-chain bitcoin invoices
//! over ContextVM (MCP JSON-RPC over Nostr) and follow them until paid.
//!
//! A deadhop service has no HTTP endpoint. Every request is a signed Nostr event,
//! encrypted to the service (NIP-44) inside a gift wrap and sent through relays the
//! service listens on. Replies are accepted only when signed by the service's key and
//! tied to the request they answer, and every answer is validated strictly before it
//! reaches you.
//!
//! ```no_run
//! use std::time::Duration;
//!
//! use deadhop_client::{CreateInvoice, Deadhop, Options, WaitOptions};
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let deadhop = Deadhop::new(Options::new(
//!     "npub1…",                       // the service's key: hex, npub or nprofile
//!     ["wss://relay.example.com"],    // relays it listens on
//! ))?;
//!
//! // A guest key mines the proof of work the service asks for.
//! let invoice = deadhop
//!     .create_invoice(CreateInvoice::new(5_000).memo("Order 42"))
//!     .await?;
//! println!("pay {} sat to {} ({})", invoice.amount_sat, invoice.address, invoice.bip21);
//!
//! let done = deadhop
//!     .wait_for_invoice(&invoice.id, WaitOptions::default().timeout(Duration::from_secs(3600)))
//!     .await?;
//! println!("invoice is {}", done.status);
//! deadhop.close().await;
//! # Ok(())
//! # }
//! ```
//!
//! While the service sees invoice spam, it may answer `create_invoice` with a spam
//! check ([`Challenge`]). The client does the work it asks for by itself, or hands
//! the check to your [`Options::on_challenge`] hook.
//!
//! Errors carry a stable [`ErrorCode`] and a message fit to show to people. An
//! operator key ([`Options::secret_key`]) creates invoices without proof of work and
//! may call operator tools with [`Deadhop::call_tool`].
//!
//! The client needs a Tokio runtime.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod challenge;
mod client;
mod config;
mod error;
mod models;
mod pow;
mod transport;

pub use challenge::{
    challenge_work_bits, normalise_answer, solve_work, Bitmap, Challenge, ChallengeAnswer, Puzzle,
    PuzzleInput, PuzzleKind, PuzzleShape, Turn, UnknownPuzzleKind, CHALLENGE_RETRIES,
    MAX_CHALLENGE_BYTES, TOKEN_BYTES, TURN_STEPS,
};
pub use client::{
    ChallengeHook, CreateInvoice, Deadhop, Options, WaitOptions, CALL_TIMEOUT, CONNECT_TIMEOUT,
    PROTOCOL_VERSION, VERSION,
};
pub use config::{normalize_pubkey, parse_config, ConfigError, ServiceConfig};
pub use error::{Error, ErrorCode, UnknownErrorCode};
pub use models::{
    parse_info, parse_invoice, uri_matches, Invoice, InvoiceStatus, Network, ServiceInfo,
    MAX_MONEY_SAT,
};
pub use pow::{leading_zero_bits, MAX_POW_BITS};
