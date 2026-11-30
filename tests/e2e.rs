//! End to end against a running deadhop service on regtest.
//!
//! Skipped unless `DEADHOP_E2E_SERVER` (the service's key) and `DEADHOP_E2E_RELAY`
//! are set. With `DEADHOP_E2E_PAY` (a command run as `<cmd> <address> <sats> 1`, such
//! as deadhop/stack's `scripts/dev-pay.sh`) it also pays an invoice and waits for it
//! to confirm. `DEADHOP_E2E_OPERATOR_NSEC` adds an operator, who mines no work.

use std::time::Duration;

use deadhop_client::{CreateInvoice, Deadhop, InvoiceStatus, Options, WaitOptions};

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

/// The service's key and relay, or `None` (with a note) when no service is configured.
fn service() -> Option<(String, String)> {
    match (env("DEADHOP_E2E_SERVER"), env("DEADHOP_E2E_RELAY")) {
        (Some(server), Some(relay)) => Some((server, relay)),
        _ => {
            eprintln!(
                "skipped: no deadhop service configured (DEADHOP_E2E_SERVER, DEADHOP_E2E_RELAY)"
            );
            None
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn guest_creates_pays_and_sees_it_confirmed() {
    let Some((server, relay)) = service() else {
        return;
    };
    let d = Deadhop::new(Options::new(server, [relay])).unwrap();
    let info = d.info().await.unwrap();
    assert!(!info.is_admin);
    let memo = "e2e: rust 🦀";
    let inv = d
        .create_invoice(CreateInvoice::new(21_000).memo(memo))
        .await
        .unwrap();
    assert_eq!(inv.status, InvoiceStatus::Pending);
    assert_eq!(inv.memo, memo);
    assert_eq!(d.get_invoice(&inv.id).await.unwrap().id, inv.id);
    let Some(pay) = env("DEADHOP_E2E_PAY") else {
        eprintln!("DEADHOP_E2E_PAY not set: created, not paid");
        d.close().await;
        return;
    };
    let mut words = pay.split_whitespace();
    let program = words.next().unwrap();
    let status = tokio::process::Command::new(program)
        .args(words)
        .args([inv.address.as_str(), "21000", "1"])
        .status()
        .await
        .unwrap();
    assert!(status.success(), "the pay command failed: {status}");
    let done = d
        .wait_for_invoice(
            &inv.id,
            WaitOptions::default()
                .interval(Duration::from_secs(1))
                .timeout(Duration::from_secs(120)),
        )
        .await
        .unwrap();
    assert_eq!(done.status, InvoiceStatus::Confirmed);
    assert_eq!(done.confirmed_sat, 21_000);
    d.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn operator_creates_without_work() {
    let Some((server, relay)) = service() else {
        return;
    };
    let Some(operator) = env("DEADHOP_E2E_OPERATOR_NSEC") else {
        eprintln!("skipped: DEADHOP_E2E_OPERATOR_NSEC not set");
        return;
    };
    let options = Options::new(server, [relay]).secret_key(operator);
    let d = Deadhop::new(options).expect("operator key is unusable");
    assert!(d.info().await.unwrap().is_admin);
    let inv = d.create_invoice(CreateInvoice::new(5_000)).await.unwrap();
    assert_eq!(inv.amount_sat, 5_000);
    d.close().await;
}
