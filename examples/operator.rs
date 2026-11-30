//! An operator creates an invoice without proof of work and calls an operator tool.
//!
//! ```sh
//! DEADHOP_SERVER=npub1… DEADHOP_RELAY=wss://relay.example.com DEADHOP_NSEC=nsec1… \
//!     cargo run --example operator
//! ```

use deadhop_client::{CreateInvoice, Deadhop, Options};
use serde_json::json;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let server = std::env::var("DEADHOP_SERVER")?;
    let relay = std::env::var("DEADHOP_RELAY")?;
    let nsec = std::env::var("DEADHOP_NSEC")?;
    let deadhop = Deadhop::new(Options::new(server, [relay]).secret_key(nsec))?;

    let info = deadhop.info().await?;
    if !info.is_admin {
        return Err("this key is not one of the service's operators".into());
    }

    let invoice = deadhop
        .create_invoice(
            CreateInvoice::new(25_000)
                .memo("Invoice 2026-001")
                .expiry_secs(86_400),
        )
        .await?;
    println!("{} → {}", invoice.id, invoice.bip21);

    // Operator tools return their structured content as JSON, unvalidated.
    let invoices = deadhop.call_tool("list_invoices", json!({})).await?;
    println!("{invoices:#}");

    deadhop.close().await;
    Ok(())
}
