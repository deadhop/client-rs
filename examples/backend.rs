//! The README's backend example: create an invoice with an operator key, check it
//! before shipping, wait for a payment, and handle a refused request.
//!
//! ```sh
//! DEADHOP_SERVER_PUBKEY=npub1… DEADHOP_RELAYS=wss://relay.example.com DEADHOP_BACKEND_NSEC=nsec1… \
//!     cargo run --example backend
//! ```

use std::time::Duration;

use deadhop_client::{CreateInvoice, Deadhop, ErrorCode, InvoiceStatus, Options, WaitOptions};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let deadhop = Deadhop::new(
        Options::new(
            std::env::var("DEADHOP_SERVER_PUBKEY")?, // hex, npub or nprofile
            std::env::var("DEADHOP_RELAYS")?
                .split(',')
                .map(str::to_owned),
        )
        .secret_key(std::env::var("DEADHOP_BACKEND_NSEC")?), // an operator key: no proof of work
    )?;

    let invoice = deadhop
        .create_invoice(CreateInvoice::new(21_000).memo("Order 42"))
        .await?;
    println!("{}", invoice.bip21); // bitcoin:bcrt1q…?amount=0.00021000

    // …later, before you ship:
    let paid = deadhop.get_invoice(&invoice.id).await?;
    if paid.status == InvoiceStatus::Confirmed && paid.amount_sat == 21_000 {
        println!("ship it");
    }

    // Or wait for the payment (a short wait here; hours in a real shop).
    let id = invoice.id.clone();
    let waited = deadhop
        .wait_for_invoice(
            &id,
            WaitOptions::default()
                .until([InvoiceStatus::Confirmed])
                .interval(Duration::from_secs(1))
                .timeout(Duration::from_secs(3)),
        )
        .await;
    println!("after waiting: {:?}", waited.map(|i| i.status));

    // A refused request says why.
    match deadhop.create_invoice(CreateInvoice::new(500)).await {
        Err(e) if e.code == ErrorCode::InvalidParams => {
            println!("{e}"); // The service rejected the request as invalid. (amount_sat must be between …)
        }
        other => {
            other?;
        }
    }

    deadhop.close().await;
    Ok(())
}
