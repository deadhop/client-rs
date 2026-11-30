//! A guest creates an invoice (mining the proof of work the service asks for) and
//! waits for it to be paid.
//!
//! ```sh
//! DEADHOP_SERVER=npub1… DEADHOP_RELAY=wss://relay.example.com cargo run --example guest
//! ```

use std::time::Duration;

use deadhop_client::{CreateInvoice, Deadhop, ErrorCode, Options, WaitOptions};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let server = std::env::var("DEADHOP_SERVER")?;
    let relay = std::env::var("DEADHOP_RELAY")?;
    let deadhop = Deadhop::new(Options::new(server, [relay]))?;

    let info = deadhop.info().await?;
    println!(
        "{} {} on {}: {} bits of work per invoice",
        info.name, info.version, info.network, info.pow_bits
    );

    let invoice = deadhop
        .create_invoice(CreateInvoice::new(5_000).memo("Order 42"))
        .await?;
    println!("pay {} sat to {}", invoice.amount_sat, invoice.address);
    println!("{}", invoice.bip21);

    let wait = WaitOptions::default()
        .interval(Duration::from_secs(5))
        .timeout(Duration::from_secs(3600));
    match deadhop.wait_for_invoice(&invoice.id, wait).await {
        Ok(done) => println!("invoice {} is {}", done.id, done.status),
        Err(e) if e.code == ErrorCode::Timeout => println!("still unpaid after an hour"),
        Err(e) => return Err(e.into()),
    }
    deadhop.close().await;
    Ok(())
}
