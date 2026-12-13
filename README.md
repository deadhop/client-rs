<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="https://deadhop.run/docs/mark-fog.svg">
  <img alt="deadhop mark" src="https://deadhop.run/docs/mark.svg" width="72">
</picture>

# deadhop-client for Rust

Create bitcoin invoices on a [deadhop](https://deadhop.run) service and check that they are paid,
from your Rust backend.

[![crates.io](https://img.shields.io/crates/v/deadhop-client?style=for-the-badge)](https://crates.io/crates/deadhop-client)
[![docs.rs](https://img.shields.io/docsrs/deadhop-client?style=for-the-badge)](https://docs.rs/deadhop-client)
[![CI](https://img.shields.io/github/actions/workflow/status/deadhop/client-rs/ci.yml?branch=main&style=for-the-badge&label=ci)](https://github.com/deadhop/client-rs/actions/workflows/ci.yml)
[![Rust](https://img.shields.io/badge/rust-1.88%2B-5fc6b9?style=for-the-badge)](Cargo.toml)
[![License](https://img.shields.io/github/license/deadhop/client-rs?style=for-the-badge)](LICENSE)

</div>

> **Beta.** deadhop and this client are beta software, and there could be bugs. They have only been tested with
> small amounts: start small, with sums you can afford to lose. Known problems are in the
> [open issues](https://github.com/deadhop/client-rs/issues); please report anything else you find.

A deadhop service has no web address. Your code reaches it through Nostr relays, with nothing
but the service's public key and a relay it listens on. This crate handles that connection,
the proof of work a public invoice needs, and checking every answer before you see it. It is
the Rust sibling of [`@deadhop/client`](https://github.com/deadhop/js/tree/main/packages/client)
and has no UI. Show the invoice with the JavaScript components, or on your own page.

```sh
cargo add deadhop-client
cargo add tokio --features rt-multi-thread,macros
```

It needs Rust 1.88 or later and runs on Tokio. The Nostr cryptography comes from
[`nostr`](https://crates.io/crates/nostr) (rust-nostr, the same library the deadhop service
uses), and TLS from rustls with the ring provider. There is no OpenSSL, and no `unsafe` in this
crate.

## Create an invoice and check it is paid

```rust,no_run
use deadhop_client::{CreateInvoice, Deadhop, InvoiceStatus, Options};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let deadhop = Deadhop::new(
        Options::new(
            std::env::var("DEADHOP_SERVER_PUBKEY")?, // hex, npub or nprofile
            std::env::var("DEADHOP_RELAYS")?.split(',').map(str::to_owned),
        )
        .secret_key(std::env::var("DEADHOP_BACKEND_NSEC")?), // an operator key: no proof of work
    )?;

    let invoice = deadhop.create_invoice(CreateInvoice::new(21_000).memo("Order 42")).await?;
    println!("{}", invoice.bip21); // bitcoin:bcrt1q…?amount=0.00021000

    // …later, before you ship:
    let paid = deadhop.get_invoice(&invoice.id).await?;
    if paid.status == InvoiceStatus::Confirmed && paid.amount_sat == 21_000 {
        println!("ship it");
    }
    deadhop.close().await;
    Ok(())
}
```

Create one `Deadhop` per process. It is `Clone + Send + Sync` (clones share one connection), so
hand it to every task that needs it. It connects on first use, keeps one connection, and tries
again on the next call after a failure.

### Who signs

Leave out `secret_key` and the client makes a throwaway key, which makes it a guest. A guest can
create invoices only if the service allows public invoicing, and it first mines the work the
service asks for, off the async runtime. Set an `nsec` (or hex) whose public key is in the
service's operators (`DEADHOP_ADMINS`) to skip the work. An operator key can also manage the
service, so keep it in your server's secrets. See
[Give your backend a key](https://deadhop.run/docs/integrate-backend.html#give-your-backend-a-key).

## Check before you fulfil

`Detected` means the payment has been seen. It is not final yet, and an unconfirmed payment can
still disappear, so wait for `Confirmed`. An `Expired` invoice can still become `Confirmed`,
because the service keeps watching for late payments. When someone else created the invoice,
check the amount too.

There are no webhooks. Poll `get_invoice`, or wait in a task:

```rust,ignore
let invoice = deadhop
    .wait_for_invoice(
        &id,
        WaitOptions::default()
            .until([InvoiceStatus::Confirmed])
            .interval(Duration::from_secs(10))
            .timeout(Duration::from_secs(3600)),
    )
    .await?;
```

## Errors

Every failure is a `deadhop_client::Error` with a stable `code` and a message fit to show to
people.

```rust,ignore
use deadhop_client::ErrorCode;

match deadhop.create_invoice(CreateInvoice::new(500)).await {
    Err(e) if e.code == ErrorCode::InvalidParams => {
        println!("{e}"); // The service rejected the request as invalid. (amount_sat must be between …)
    }
    other => { other?; }
}
```

| Code | Meaning |
| --- | --- |
| `Unauthorized` | This key may not do that (is it in `DEADHOP_ADMINS`?) |
| `InvalidParams` | The request was refused as invalid (amount out of range, bad id) |
| `NotFound` | No such invoice |
| `RateLimited`, `Capacity`, `Paused` | Try again later, or the operator stopped invoicing. A `Capacity` error may carry a spam check (`e.challenge()`): see *Spam checks* |
| `PowRejected`, `PowFailed` | The proof of work was refused (check the clock), or the service asks for more than `max_pow_bits` |
| `Timeout`, `Network` | The service did not answer on these relays |
| `BadResponse` | The answer failed validation and was discarded |
| `Internal` | The service had an internal error |

`ErrorCode::as_str()` gives the same snake_case names the other deadhop clients use.
`deadhop.info().await?` returns the service's limits (`min_amount_sat`, `max_amount_sat`,
`max_expiry_secs`, …) and how much proof of work it asks of your key.

## Spam checks

While a service sees invoice spam, it may answer `create_invoice` with a spam check instead of
an invoice. The check comes as a `Capacity` error that carries a `Challenge`. It offers a work
route (`work_bits` of SHA-256 work on the challenge's token, 16 to 28 bits), a picture puzzle for
people, or both. Passing it lets your key create a few invoices unchecked for a while (`pass_invoices`,
`pass_secs`).

By default the client takes the work route by itself. When the check offers it within
`max_pow_bits`, the client does the work on every core and sends the request again with the answer.
Otherwise the call fails with `ErrorCode::Capacity` and the check in `e.challenge()`.

To decide yourself (show the puzzle to a person, or refuse), set a hook. It gets the check and
returns an answer, or `None` to decline (the call then fails with the check attached):

```rust,ignore
use deadhop_client::{solve_work, ChallengeAnswer, Options};

let options = Options::new(server_pubkey, relays).on_challenge(|check| async move {
    let Some(bits) = check.work_bits else { return Ok(None) }; // a puzzle only: decline
    let nonce = solve_work(&check.token, bits).await?;
    Ok(Some(ChallengeAnswer::work(check.token, nonce)))
});
```

A puzzle answer is `ChallengeAnswer::puzzle(token, nonce, answer)`, with `puzzle.work_bits` of
work and the answer passed through `normalise_answer(kind, raw)`. Each call answers at most two
checks in a row, and dropping its future stops the work. An operator key is never checked.

## API

| Name | What it is |
| --- | --- |
| `Deadhop::new(Options::new(server_pubkey, relays))` | One service. `Options` also takes `secret_key`, `connect_timeout` (20 s), `call_timeout` (60 s), `max_pow_bits` (28), `on_challenge` (a spam-check hook). Fails with `ConfigError` for an unusable key or relay list |
| `info()` | `ServiceInfo`: name, network, limits, `pow_bits`, `is_admin` |
| `create_invoice(CreateInvoice::new(sats).memo(..).expiry_secs(..))` | A new `Invoice` |
| `get_invoice(id)` | The invoice now. Any key can read any invoice: the id is the capability |
| `wait_for_invoice(id, WaitOptions)` | Polls until the status is in `until` (default `Confirmed` or `Expired`) |
| `call_tool(name, json!({..}))` | Any other tool, such as the operator tools, as unvalidated JSON |
| `close()` | Closes the relay connections; the next call opens them again |
| `Error::challenge()` | The spam check of a `Capacity` error, if any: `Challenge`, `Puzzle`, `Bitmap` |
| `solve_work(token, bits)` | The work on a check's token, on every core; dropping the future stops it |
| `ChallengeAnswer`, `normalise_answer(kind, raw)`, `challenge_work_bits(token, nonce)` | Answering a check by hand |
| `parse_invoice`, `parse_info`, `parse_config`, `normalize_pubkey`, `uri_matches`, `Challenge::parse` | The checks behind the client, for your own use |

The runnable examples are `cargo run --example backend` (the code above), `guest` and `operator`. Each
file lists the variables it reads.

## What is checked

The client refuses an answer before you see it when it is not the service's or not what you
asked for.

It checks who answered. Anyone can publish an event to your key on a relay. Replies arrive
encrypted (NIP-44) in a gift wrap signed by a throwaway key, so the wrap proves nothing. The
client reads a reply only when the event inside is signed by the service's key and names your
request, and it ignores everything else.

It lets a relay limit who reads your replies. A relay may ask the client to authenticate (NIP-42)
and then deliver replies only to the key they are addressed to. The client answers with its own
key and never waits for the challenge, so relays that do not ask work as before.

It checks what the answer says. Invoices, service info and spam checks must have exactly the
expected fields, in range. The `bip21` URI must pay exactly the invoice's address and amount, and
an answer must be about the invoice id or amount you asked for.

The JavaScript client follows the same rules, and both are tested against one set of cases
(`tests/vectors.json`, generated from `@deadhop/client` by `tests/gen-vectors.mjs`).

## Develop

You need Rust 1.88+ and [`just`](https://github.com/casey/just).

```sh
just check      # rustfmt, clippy -D warnings, tests, docs, cargo publish --dry-run
just e2e        # against a running service: see below
```

The unit tests run against an in-process relay and service, including forged and tampered
replies. The end-to-end tests create, pay and confirm a real regtest invoice. They need the
regtest stack from [deadhop/stack](https://github.com/deadhop/stack) (`just up`, `just server`
there), then:

```sh
export DEADHOP_E2E_SERVER=<the service's hex key> DEADHOP_E2E_RELAY=ws://127.0.0.1:7777
export DEADHOP_E2E_PAY=<path to deadhop/stack>/scripts/dev-pay.sh       # optional: pays and confirms
export DEADHOP_E2E_OPERATOR_NSEC=<an operator nsec>                     # optional: the operator path
just e2e
```

```
.
├── .github/workflows/  ci.yml (every push and pull request), publish.yml (tags)
├── examples/           backend.rs, guest.rs, operator.rs
├── src/
│   ├── client.rs       Deadhop, Options, the calls
│   ├── transport.rs    relays, gift wraps, matching replies to requests
│   ├── models.rs       Invoice, ServiceInfo and their strict parsing
│   ├── pow.rs          NIP-13 proof of work
│   ├── config.rs, error.rs
│   └── lib.rs
├── tests/              the in-process relay and service, the shared vectors, e2e.rs
├── Cargo.toml
├── justfile
└── RELEASING.md        versions, tags, and the crates.io setup
```

Releases go to crates.io from a `vX.Y.Z` tag, with trusted publishing after a first publish by
hand. [RELEASING.md](RELEASING.md) has the steps.

## Contributing

Issues and pull requests are welcome here. CI runs the same checks as `just check` on every pull
request, plus the tests on Rust 1.88. Doc changes go to [deadhop/site](https://github.com/deadhop/site).

## License

[MIT](LICENSE).
