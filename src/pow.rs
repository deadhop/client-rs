//! NIP-13 proof of work, mined into the request event before it is signed.

use std::num::NonZeroU8;

use nostr::nips::nip13::SingleThreadPow;
use nostr::prelude::UnsignedEvent;

use crate::error::{Error, ErrorCode};

/// Most work the client attempts by default. Each bit doubles the time.
pub const MAX_POW_BITS: u8 = 28;

/// Number of leading zero bits of a hex string.
///
/// Counting stops at the first nonzero digit; a character that is not a hex digit
/// stops it too.
pub fn leading_zero_bits(hex: &str) -> u32 {
    let mut bits = 0;
    for ch in hex.chars() {
        match ch.to_digit(16) {
            Some(0) => bits += 4,
            Some(nibble) => return bits + nibble.leading_zeros() - 28,
            None => return bits,
        }
    }
    bits
}

/// Difficulty the event's `nonce` tag commits to, if any.
fn committed_bits(event: &UnsignedEvent) -> Option<u32> {
    event.tags.iter().find_map(|t| {
        let t = t.as_slice();
        if t.len() >= 3 && t[0] == "nonce" {
            Some(t[2].parse::<u32>().ok())
        } else {
            None
        }
    })?
}

fn failed(detail: &str) -> Error {
    Error::with_detail(ErrorCode::PowFailed, detail)
}

/// Refuse up front when the service asks for more work than this client does.
pub(crate) fn check_bits(bits: u8, max_bits: u8) -> Result<(), Error> {
    if bits > max_bits {
        return Err(failed(&format!(
            "The service asks for {bits} bits of proof of work; this client stops at {max_bits}."
        )));
    }
    Ok(())
}

/// Return `event` with a `nonce` tag that gives its id `bits` leading zero bits.
///
/// The work runs on its own thread, off the async runtime, and stops if the
/// returned future is dropped. `created_at` is left as it is.
pub(crate) async fn mine(
    event: UnsignedEvent,
    bits: u8,
    max_bits: u8,
) -> Result<UnsignedEvent, Error> {
    check_bits(bits, max_bits)?;
    let Some(target) = NonZeroU8::new(bits) else {
        return Ok(event);
    };
    let mined = match event.clone().mine_async(&SingleThreadPow, target).await {
        Ok(mined) => mined,
        Err(never) => match never {},
    };
    // Never sign (and send) an event the service would refuse.
    let id = mined.id.unwrap_or_else(|| mined.compute_id());
    let ok = mined.kind == event.kind
        && mined.content == event.content
        && mined.pubkey == event.pubkey
        && mined.created_at == event.created_at
        && mined.compute_id() == id
        && committed_bits(&mined).is_some_and(|c| c >= u32::from(bits))
        && leading_zero_bits(&id.to_hex()) >= u32::from(bits);
    if !ok {
        return Err(failed(
            "The miner returned an event without the required work.",
        ));
    }
    Ok(mined)
}
