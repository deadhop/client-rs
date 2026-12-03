//! The client against an in-process relay and service.

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use common::{
    info, invoice, rpc_error, tag_names, tool_result, work_of, AuthMode, FakeService, INVOICE_ID,
};
use deadhop_client::{
    challenge_work_bits, normalise_answer, Challenge, ChallengeAnswer, ConfigError, CreateInvoice,
    Deadhop, Error, ErrorCode, InvoiceStatus, Options, PuzzleKind, WaitOptions,
};
use nostr::prelude::{EventBuilder, FinalizeEvent, Keys, Kind, Tag, ToBech32};
use serde_json::{json, Value};

fn options(s: &FakeService) -> Options {
    Options::new(s.pubkey.clone(), [s.url.clone()])
        .connect_timeout(Duration::from_secs(3))
        .call_timeout(Duration::from_secs(2))
}

fn client(s: &FakeService) -> Deadhop {
    Deadhop::new(options(s)).unwrap()
}

fn has_nonce(tags: &[Vec<String>]) -> bool {
    tags.iter().any(|t| t[0] == "nonce")
}

#[tokio::test]
async fn handshake_then_info() {
    let s = FakeService::start().await;
    let d = client(&s);
    assert_eq!(d.info().await.unwrap().pow_bits, 8);
    let requests = s.requests();
    let methods: Vec<&str> = requests
        .iter()
        .map(|(m, _)| m["method"].as_str().unwrap())
        .collect();
    assert_eq!(
        methods,
        ["initialize", "notifications/initialized", "tools/call"]
    );
    assert_eq!(requests[0].0["params"]["protocolVersion"], "2025-03-26");
    assert_eq!(
        requests[0].0["params"]["clientInfo"]["name"],
        "deadhop-client-rs"
    );
    assert_eq!(
        requests[2].0["params"],
        json!({"name": "get_info", "arguments": {}})
    );
    // Signed by the caller's key, never by the throwaway wrap key.
    assert!(requests
        .iter()
        .all(|(_, ev)| ev.pubkey.to_hex() == d.pubkey()));
    d.close().await;
}

#[tokio::test]
async fn guest_create_mines_the_work_asked_for() {
    let s = FakeService::start().await;
    let d = client(&s);
    let inv = d
        .create_invoice(CreateInvoice::new(50_000).memo("table 4"))
        .await
        .unwrap();
    assert_eq!(inv.id, INVOICE_ID);
    let (message, event) = s.requests().pop().unwrap();
    assert_eq!(
        message["params"],
        json!({"name": "create_invoice", "arguments": {"amount_sat": 50_000, "memo": "table 4"}})
    );
    assert!(work_of(&event) >= 8);
    assert!(tag_names(&event)
        .iter()
        .any(|t| t[0] == "nonce" && t[2] == "8"));
    // Only invoice creation costs work.
    s.set_tool("get_invoice", tool_result(invoice(json!({}))));
    d.get_invoice(&inv.id).await.unwrap();
    assert!(!has_nonce(&tag_names(&s.requests().pop().unwrap().1)));
    d.close().await;
}

#[tokio::test]
async fn expiry_is_sent_when_given() {
    let s = FakeService::start().await;
    let d = client(&s);
    d.create_invoice(CreateInvoice::new(50_000).expiry_secs(600))
        .await
        .unwrap();
    let (message, _) = s.requests().pop().unwrap();
    assert_eq!(
        message["params"]["arguments"],
        json!({"amount_sat": 50_000, "expiry_secs": 600})
    );
    d.close().await;
}

#[tokio::test]
async fn operators_do_not_mine() {
    let s = FakeService::start().await;
    s.set_tool(
        "get_info",
        tool_result(info(json!({"is_admin": true, "pow_bits": 20}))),
    );
    let d = Deadhop::new(options(&s).secret_key("01".repeat(32))).unwrap();
    d.create_invoice(CreateInvoice::new(50_000)).await.unwrap();
    let (_, event) = s.requests().pop().unwrap();
    assert!(!has_nonce(&tag_names(&event)));
    assert_eq!(
        d.pubkey(),
        Keys::parse(&"01".repeat(32)).unwrap().public_key().to_hex()
    );
    d.close().await;
}

#[tokio::test]
async fn too_much_work_is_refused_before_sending() {
    let s = FakeService::start().await;
    s.set_tool("get_info", tool_result(info(json!({"pow_bits": 30}))));
    let d = client(&s);
    let e = d
        .create_invoice(CreateInvoice::new(50_000))
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::PowFailed);
    assert!(e.message.contains("30 bits"), "{}", e.message);
    assert_eq!(
        e.message,
        "Could not compute the proof of work. (The service asks for 30 bits of proof of work; this client stops at 28.)"
    );
    assert_eq!(s.tool_calls(), ["get_info"]);
    d.close().await;
}

#[tokio::test]
async fn answers_about_something_else_are_refused() {
    let s = FakeService::start().await;
    let d = client(&s);
    let e = d
        .create_invoice(CreateInvoice::new(49_999))
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::BadResponse);
    s.set_tool("get_invoice", tool_result(invoice(json!({}))));
    let e = d.get_invoice(&"f".repeat(32)).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::BadResponse);
    d.close().await;
}

#[tokio::test]
async fn invalid_answers_are_refused() {
    let s = FakeService::start().await;
    s.set_tool("get_invoice", tool_result(invoice(json!({"evil": true}))));
    let d = client(&s);
    let e = d.get_invoice(INVOICE_ID).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::BadResponse);
    d.close().await;
}

#[tokio::test]
async fn service_errors_keep_their_code() {
    let s = FakeService::start().await;
    s.set_tool(
        "get_invoice",
        rpc_error(json!({"code": -32004, "message": "secret", "data": {"code": "not_found"}})),
    );
    s.set_tool(
        "create_invoice",
        rpc_error(json!({
            "code": -32602,
            "message": "invalid parameters: amount below minimum",
            "data": {"code": "invalid_params"},
        })),
    );
    let d = client(&s);
    let e = d.get_invoice(INVOICE_ID).await.unwrap_err();
    assert_eq!(
        (e.code, e.message.as_str()),
        (ErrorCode::NotFound, "Invoice not found.")
    );
    let e = d.create_invoice(CreateInvoice::new(1)).await.unwrap_err();
    assert_eq!(
        e.message,
        "The service rejected the request as invalid. (amount below minimum)"
    );
    d.close().await;
}

#[tokio::test]
async fn tool_level_errors_are_invalid_params() {
    let s = FakeService::start().await;
    s.set_tool(
        "get_invoice",
        json!({"content": [{"type": "text", "text": "x"}], "isError": true}),
    );
    let d = client(&s);
    let e = d.get_invoice(INVOICE_ID).await.unwrap_err();
    assert_eq!(e.code, ErrorCode::InvalidParams);
    d.close().await;
}

#[tokio::test]
async fn call_tool_returns_structured_content_unvalidated() {
    let s = FakeService::start().await;
    s.set_tool("list_invoices", tool_result(json!({"anything": [1, 2]})));
    let d = client(&s);
    let got = d
        .call_tool("list_invoices", json!({"limit": 2}))
        .await
        .unwrap();
    assert_eq!(got, json!({"anything": [1, 2]}));
    let (message, _) = s.requests().pop().unwrap();
    assert_eq!(
        message["params"],
        json!({"name": "list_invoices", "arguments": {"limit": 2}})
    );
    d.close().await;
}

/// Every reply from `make` is the only answer the client gets to a lookup.
async fn forged(
    s: &FakeService,
    make: impl Fn(&common::State, &Value, &nostr::prelude::Event) -> Vec<String> + Send + Sync + 'static,
) -> Error {
    s.set_tool("get_invoice", tool_result(invoice(json!({}))));
    let d = client(s);
    d.info().await.unwrap();
    s.answer_with(make);
    let e = d.get_invoice(INVOICE_ID).await.unwrap_err();
    d.close().await;
    e
}

#[tokio::test]
async fn a_reply_signed_by_someone_else_is_ignored() {
    let s = FakeService::start().await;
    let stranger = Keys::generate();
    let err = forged(&s, move |st, m, ev| {
        let msg = json!({"jsonrpc": "2.0", "id": m["id"], "result": tool_result(invoice(json!({"status": "confirmed"})))});
        vec![st.reply_event(ev, &msg, Some(&stranger), None, 21059)]
    })
    .await;
    assert_eq!(err.code, ErrorCode::Timeout);
}

#[tokio::test]
async fn a_tampered_reply_is_ignored() {
    let s = FakeService::start().await;
    let err = forged(&s, |st, m, ev| {
        // The service's signed reply with its body changed afterwards.
        let msg =
            json!({"jsonrpc": "2.0", "id": m["id"], "result": tool_result(invoice(json!({})))});
        let reply = EventBuilder::new(Kind::from_u16(25910), msg.to_string())
            .tag(Tag::public_key(ev.pubkey))
            .tag(Tag::parse(["e", &ev.id.to_hex()]).unwrap())
            .finalize(&st.keys)
            .unwrap();
        let mut inner: Value = serde_json::from_str(&reply.as_json()).unwrap();
        let content = inner["content"]
            .as_str()
            .unwrap()
            .replace("pending", "confirmed");
        inner["content"] = Value::String(content);
        vec![common::wrap(&inner.to_string(), ev.pubkey, 21059)]
    })
    .await;
    assert_eq!(err.code, ErrorCode::Timeout);
}

#[tokio::test]
async fn a_reply_to_another_request_is_ignored() {
    let s = FakeService::start().await;
    let other = "ab".repeat(32);
    let err = forged(&s, move |st, m, ev| {
        vec![st.reply_event(ev, &st.result_for(m), None, Some(&other), 21059)]
    })
    .await;
    assert_eq!(err.code, ErrorCode::Timeout);
}

#[tokio::test]
async fn a_reply_of_another_kind_is_ignored() {
    let s = FakeService::start().await;
    let err = forged(&s, |st, m, ev| {
        let msg = st.result_for(m);
        let inner = EventBuilder::new(Kind::from_u16(25911), msg.to_string())
            .tag(Tag::public_key(ev.pubkey))
            .tag(Tag::parse(["e", &ev.id.to_hex()]).unwrap())
            .finalize(&st.keys)
            .unwrap();
        vec![common::wrap(&inner.as_json(), ev.pubkey, 21059)]
    })
    .await;
    assert_eq!(err.code, ErrorCode::Timeout);
}

#[tokio::test]
async fn persistent_gift_wraps_are_accepted_too() {
    let s = FakeService::start().await;
    s.set_tool(
        "get_invoice",
        tool_result(invoice(json!({"status": "detected"}))),
    );
    let d = client(&s);
    d.info().await.unwrap();
    s.answer_with(|st, m, ev| vec![st.reply_event(ev, &st.result_for(m), None, None, 1059)]);
    assert_eq!(
        d.get_invoice(INVOICE_ID).await.unwrap().status,
        InvoiceStatus::Detected
    );
    d.close().await;
}

#[tokio::test]
async fn a_duplicate_reply_changes_nothing() {
    let s = FakeService::start().await;
    s.set_tool("get_invoice", tool_result(invoice(json!({}))));
    let d = client(&s);
    d.info().await.unwrap();
    s.answer_with(|st, m, ev| {
        let reply = st.reply_event(ev, &st.result_for(m), None, None, 21059);
        vec![reply.clone(), reply]
    });
    assert_eq!(
        d.get_invoice(INVOICE_ID).await.unwrap().status,
        InvoiceStatus::Pending
    );
    // The client still works after the duplicate arrived.
    assert_eq!(
        d.get_invoice(INVOICE_ID).await.unwrap().status,
        InvoiceStatus::Pending
    );
    d.close().await;
}

#[tokio::test]
async fn a_relay_refusal_is_a_network_error() {
    let s = FakeService::start().await;
    s.refuse("blocked: not on the whitelist");
    let d = client(&s);
    let e = d.info().await.unwrap_err();
    assert_eq!(e.code, ErrorCode::Network);
    assert!(e.message.contains("not on the whitelist"), "{}", e.message);
    d.close().await;
}

#[tokio::test]
async fn no_relay_is_a_network_error() {
    // Generous timeouts: Windows takes about 2 s to refuse a connection, and a refusal
    // slower than the connect timeout would be reported as a timeout instead.
    let s = FakeService::start().await;
    let d = Deadhop::new(
        Options::new(s.pubkey.clone(), ["ws://127.0.0.1:1"])
            .connect_timeout(Duration::from_secs(5)),
    )
    .unwrap();
    let e = d.info().await.unwrap_err();
    assert_eq!(e.code, ErrorCode::Network);
    assert_eq!(
        e.message,
        "Could not reach the service. (no relay could be reached)"
    );
    d.close().await;
}

#[tokio::test]
async fn a_failed_connect_is_not_remembered() {
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    // The service's key is fixed before it starts, so the client can be made first.
    let server_keys = Keys::generate();
    let d = Deadhop::new(
        Options::new(
            server_keys.public_key().to_hex(),
            [format!("ws://127.0.0.1:{port}")],
        )
        .connect_timeout(Duration::from_secs(5)),
    )
    .unwrap();
    assert_eq!(d.info().await.unwrap_err().code, ErrorCode::Network);
    // Same client: the failure must not stick.
    let s = FakeService::start_with(port, server_keys).await;
    assert_eq!(d.info().await.unwrap().name, "deadhop");
    d.close().await;
    drop(s);
}

#[tokio::test]
async fn silence_is_a_timeout() {
    let s = FakeService::start().await;
    s.answer_with(|_, _, _| vec![]);
    let d = Deadhop::new(options(&s).connect_timeout(Duration::from_millis(500))).unwrap();
    let e = d.info().await.unwrap_err();
    assert_eq!(e.code, ErrorCode::Timeout);
    d.close().await;
}

#[tokio::test]
async fn wait_for_invoice_polls_until_settled() {
    let s = FakeService::start().await;
    let statuses = ["pending", "detected", "confirmed"];
    let n = Arc::new(AtomicUsize::new(0));
    let counter = n.clone();
    s.set_tool_fn("get_invoice", move |_| {
        let i = counter.fetch_add(1, Ordering::SeqCst).min(2);
        tool_result(invoice(json!({"status": statuses[i]})))
    });
    let d = client(&s);
    let inv = d
        .wait_for_invoice(
            INVOICE_ID,
            WaitOptions::default().interval(Duration::from_millis(10)),
        )
        .await
        .unwrap();
    assert_eq!(inv.status, InvoiceStatus::Confirmed);
    assert_eq!(
        s.tool_calls()
            .iter()
            .filter(|n| *n == "get_invoice")
            .count(),
        3
    );
    d.close().await;
}

#[tokio::test]
async fn wait_for_invoice_stops_on_expired_by_default_and_times_out() {
    let s = FakeService::start().await;
    s.set_tool(
        "get_invoice",
        tool_result(invoice(json!({"status": "expired"}))),
    );
    let d = client(&s);
    let fast = WaitOptions::default().interval(Duration::from_millis(10));
    assert_eq!(
        d.wait_for_invoice(INVOICE_ID, fast.clone())
            .await
            .unwrap()
            .status,
        InvoiceStatus::Expired
    );
    s.set_tool("get_invoice", tool_result(invoice(json!({}))));
    let e = d
        .wait_for_invoice(
            INVOICE_ID,
            WaitOptions::default()
                .interval(Duration::from_millis(50))
                .timeout(Duration::from_millis(100)),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Timeout);
    d.close().await;
}

#[tokio::test]
async fn wait_for_invoice_keeps_polling_past_expired_when_not_asked_to_stop() {
    // An expired invoice can still be paid late, so `expired` is only a stop when `until` says so.
    let s = FakeService::start().await;
    let statuses = ["expired", "expired", "detected"];
    let n = Arc::new(AtomicUsize::new(0));
    let counter = n.clone();
    s.set_tool_fn("get_invoice", move |_| {
        let i = counter.fetch_add(1, Ordering::SeqCst).min(2);
        tool_result(invoice(json!({"status": statuses[i]})))
    });
    let d = client(&s);
    let detected = WaitOptions::default()
        .until([InvoiceStatus::Detected])
        .interval(Duration::from_millis(10));
    assert_eq!(
        d.wait_for_invoice(INVOICE_ID, detected.clone())
            .await
            .unwrap()
            .status,
        InvoiceStatus::Detected
    );
    assert_eq!(n.load(Ordering::SeqCst), 3);
    s.set_tool(
        "get_invoice",
        tool_result(invoice(json!({"status": "expired"}))),
    );
    let e = d
        .wait_for_invoice(INVOICE_ID, detected.timeout(Duration::from_millis(100)))
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Timeout);
    d.close().await;
}

#[tokio::test]
async fn close_and_reopen() {
    let s = FakeService::start().await;
    let d = client(&s);
    d.info().await.unwrap();
    d.close().await;
    d.close().await;
    assert_eq!(d.info().await.unwrap().name, "deadhop");
    d.close().await;
}

#[tokio::test]
async fn close_fails_calls_in_flight() {
    let s = FakeService::start().await;
    let d = client(&s);
    d.info().await.unwrap();
    s.answer_with(|_, _, _| vec![]);
    let waiting = tokio::spawn({
        let d = d.clone();
        async move { d.get_invoice(INVOICE_ID).await }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    d.close().await;
    let e = waiting.await.unwrap().unwrap_err();
    assert_eq!(e.code, ErrorCode::Network);
    assert_eq!(
        e.message,
        "Could not reach the service. (connection closed)"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_calls_in_flight_each_get_their_own_answer() {
    let s = FakeService::start().await;
    s.set_tool_fn("get_invoice", |m| {
        let id = m["params"]["arguments"]["id"].clone();
        tool_result(invoice(json!({"id": id})))
    });
    s.jitter(); // answers come back out of order
    let d = client(&s);
    d.info().await.unwrap();
    let calls: Vec<_> = (0..20)
        .map(|i| {
            let d = d.clone();
            tokio::spawn(async move {
                let id = format!("{i:032x}");
                let got = d.get_invoice(&id).await;
                (id, got)
            })
        })
        .collect();
    for call in calls {
        let (id, got) = call.await.unwrap();
        assert_eq!(got.unwrap().id, id);
    }
    assert_eq!(
        s.tool_calls()
            .iter()
            .filter(|n| *n == "get_invoice")
            .count(),
        20
    );
    d.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_calls_after_the_relay_dropped_us_reconnect_once() {
    let s = FakeService::start().await;
    s.set_tool_fn("get_invoice", |m| {
        let id = m["params"]["arguments"]["id"].clone();
        tool_result(invoice(json!({"id": id})))
    });
    let d = client(&s);
    d.info().await.unwrap();
    s.hang_up();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let calls: Vec<_> = (0..20)
        .map(|i| {
            let d = d.clone();
            tokio::spawn(async move { d.get_invoice(&format!("{i:032x}")).await })
        })
        .collect();
    for call in calls {
        call.await.unwrap().unwrap();
    }
    d.close().await;
}

#[tokio::test]
async fn a_connect_whose_caller_gave_up_is_not_remembered_either() {
    let s = FakeService::start().await;
    s.answer_with(|_, _, _| vec![]);
    let d = Deadhop::new(options(&s).connect_timeout(Duration::from_millis(300))).unwrap();
    // The caller stops waiting; the connect attempt goes on and fails on its own.
    assert!(tokio::time::timeout(Duration::from_millis(50), d.info())
        .await
        .is_err());
    tokio::time::sleep(Duration::from_millis(600)).await;
    s.answer_normally();
    assert_eq!(d.info().await.unwrap().name, "deadhop");
    d.close().await;
}

/// The one AUTH event a test expects, checked against what NIP-42 asks for.
fn assert_auth(s: &FakeService, d: &Deadhop, auth: &nostr::prelude::Event, challenge: &str) {
    auth.verify().unwrap();
    assert_eq!(auth.kind.as_u16(), 22242);
    assert_eq!(auth.content, "");
    assert_eq!(auth.pubkey.to_hex(), d.pubkey());
    assert_eq!(
        tag_names(auth),
        [
            vec!["relay".to_string(), s.url.clone()],
            vec!["challenge".to_string(), challenge.to_string()],
        ]
    );
}

#[tokio::test]
async fn a_relay_that_asks_for_auth_gets_it_from_the_session_key() {
    let s = FakeService::start().await;
    s.auth(AuthMode::Hold);
    let d = client(&s);
    assert_eq!(d.info().await.unwrap().name, "deadhop");
    let (challenges, auths) = (s.challenges(), s.auths());
    assert_eq!(challenges.len(), 1);
    assert_eq!(auths.len(), 1, "each challenge is answered once");
    assert_auth(&s, &d, &auths[0], &challenges[0]);
    assert_eq!(s.reqs(), 1);
    d.close().await;
}

#[tokio::test]
async fn a_relay_that_never_asks_gets_no_auth() {
    let s = FakeService::start().await;
    let d = client(&s);
    assert_eq!(d.info().await.unwrap().name, "deadhop");
    assert!(s.auths().is_empty());
    assert_eq!(s.reqs(), 1);
    d.close().await;
}

#[tokio::test]
async fn a_subscription_closed_for_auth_is_sent_again() {
    let s = FakeService::start().await;
    s.auth(AuthMode::CloseFirst);
    let d = client(&s);
    assert_eq!(d.info().await.unwrap().name, "deadhop");
    assert_eq!(s.reqs(), 2);
    let (challenges, auths) = (s.challenges(), s.auths());
    assert_eq!(auths.len(), 1);
    assert_auth(&s, &d, &auths[0], &challenges[0]);
    d.close().await;
}

#[tokio::test]
async fn a_subscription_closed_for_auth_again_is_not_retried_forever() {
    let s = FakeService::start().await;
    s.auth(AuthMode::AlwaysClose);
    let d = Deadhop::new(options(&s).call_timeout(Duration::from_millis(500))).unwrap();
    assert_eq!(d.info().await.unwrap_err().code, ErrorCode::Timeout);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(s.reqs(), 2);
    assert_eq!(s.auths().len(), 1);
    d.close().await;
}

#[tokio::test]
async fn a_new_connection_answers_its_new_challenge() {
    let s = FakeService::start().await;
    s.auth(AuthMode::Hold);
    s.set_tool("get_invoice", tool_result(invoice(json!({}))));
    let d = client(&s);
    d.info().await.unwrap();
    s.hang_up();
    tokio::time::sleep(Duration::from_millis(200)).await;
    d.get_invoice(INVOICE_ID).await.unwrap();
    let (challenges, auths) = (s.challenges(), s.auths());
    assert_eq!(challenges.len(), 2);
    assert_ne!(challenges[0], challenges[1]);
    assert_eq!(auths.len(), 2);
    assert_auth(&s, &d, &auths[0], &challenges[0]);
    assert_auth(&s, &d, &auths[1], &challenges[1]);
    d.close().await;
}

/// A "relay" that accepts TCP connections and never completes the websocket handshake.
async fn hanging_relay() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((socket, _)) = listener.accept().await {
            held.push(socket);
        }
    });
    url
}

#[tokio::test]
async fn an_unreachable_relay_does_not_slow_calls_down() {
    let s = FakeService::start().await;
    s.set_tool("get_invoice", tool_result(invoice(json!({}))));
    let d = Deadhop::new(
        Options::new(s.pubkey.clone(), [s.url.clone(), hanging_relay().await])
            .connect_timeout(Duration::from_secs(3))
            .call_timeout(Duration::from_secs(2)),
    )
    .unwrap();
    d.info().await.unwrap();
    let started = std::time::Instant::now();
    for _ in 0..3 {
        d.get_invoice(INVOICE_ID).await.unwrap();
    }
    let took = started.elapsed();
    assert!(took < Duration::from_secs(1), "three lookups took {took:?}");
    d.close().await;
}

#[tokio::test]
async fn an_unreachable_relay_alone_is_a_network_error() {
    let s = FakeService::start().await;
    let d = Deadhop::new(
        Options::new(s.pubkey.clone(), [hanging_relay().await])
            .connect_timeout(Duration::from_secs(2)),
    )
    .unwrap();
    assert_eq!(d.info().await.unwrap_err().code, ErrorCode::Network);
}

#[test]
fn bad_config_and_secret() {
    let e = Deadhop::new(Options::new("nope", ["wss://relay.example.com"])).unwrap_err();
    assert_eq!(e, ConfigError::InvalidConfig);
    assert!(e.to_string().starts_with("Invalid deadhop service config"));
    let e = Deadhop::new(
        Options::new("01".repeat(32), ["wss://relay.example.com"]).secret_key("npub1xyz"),
    )
    .unwrap_err();
    assert_eq!(
        e.to_string(),
        "Enter an nsec or a 64-character hex secret key"
    );
}

#[test]
fn a_server_key_off_the_curve_is_refused() {
    // Well formed, so parse_config accepts it (as the shared vectors say)...
    assert!(deadhop_client::parse_config(&"ff".repeat(32), &["wss://r.example.com"]).is_ok());
    // ...but no client can encrypt to it.
    let e = Deadhop::new(Options::new("ff".repeat(32), ["wss://r.example.com"])).unwrap_err();
    assert_eq!(e, ConfigError::InvalidServerKey);
    assert_eq!(
        e.to_string(),
        "Invalid deadhop service config: the server key is not a valid public key."
    );
}

#[test]
fn nsec_and_hex_secret_give_the_same_key() {
    let keys = Keys::generate();
    let a = Deadhop::new(
        Options::new("01".repeat(32), ["wss://r.example.com"])
            .secret_key(keys.secret_key().to_bech32().unwrap()),
    )
    .unwrap();
    let b = Deadhop::new(
        Options::new("01".repeat(32), ["wss://r.example.com"])
            .secret_key(keys.secret_key().to_secret_hex().to_uppercase()),
    )
    .unwrap();
    assert_eq!(a.pubkey(), b.pubkey());
    assert_eq!(a.pubkey(), keys.public_key().to_hex());
}

#[test]
fn debug_output_hides_the_secret_key() {
    let secret = "ab".repeat(32);
    let options = Options::new("01".repeat(32), ["wss://r.example.com"]).secret_key(secret.clone());
    let shown = format!("{options:?}");
    assert!(!shown.contains(&secret));
    assert!(shown.contains("<redacted>"));
}

#[test]
fn defaults() {
    let o = Options::new("k", ["wss://r"]);
    assert_eq!(o.connect_timeout, Duration::from_secs(20));
    assert_eq!(o.call_timeout, Duration::from_secs(60));
    assert_eq!(o.max_pow_bits, 28);
    assert_eq!(o.client_name, "deadhop-client-rs");
    assert!(o.secret_key.is_none());
    let w = WaitOptions::default();
    assert_eq!(w.until, [InvoiceStatus::Confirmed, InvoiceStatus::Expired]);
    assert_eq!(w.interval, Duration::from_secs(5));
    assert_eq!(w.timeout, None);
}

#[test]
fn deadhop_is_clone_send_sync() {
    fn check<T: Clone + Send + Sync + 'static>() {}
    check::<Deadhop>();
}

// ─── Spam checks ────────────────────────────────────────────────────────────

const TOKEN: &str = "CzBVep_E6Q4zWH2ix-wRNluApcrvFDleg6jN8hc8YYar0PUaP2SJrtP4HUJnjLHW-yBFao-02f4jSG2St9wBJktwlbrfBClOc5i94gcsUXabwOUKL1R5nsPoDTJXfKHG6xA1Wn-kye4TOF2C";

fn check(over: Value) -> Value {
    let mut c = json!({
        "v": 1, "token": TOKEN, "expires_at": 1_700_000_300, "work_bits": 16,
        "pass_secs": 600, "pass_invoices": 3, "retry": false,
    });
    for (k, v) in over.as_object().unwrap() {
        c[k] = v.clone();
    }
    c
}

fn checked(challenge: Value) -> Value {
    rpc_error(json!({
        "code": -32005,
        "message": "a check is needed: see data.challenge",
        "data": {"code": "capacity", "challenge": challenge},
    }))
}

/// Answers with a check until the request carries `challenge` with enough work.
fn service_with_check(s: &FakeService, challenge: Value) {
    s.set_tool_fn("create_invoice", move |message| {
        let answer = &message["params"]["arguments"]["challenge"];
        let bits = challenge["work_bits"].as_u64().unwrap_or(0);
        let ok = answer["token"] == challenge["token"]
            && answer["nonce"]
                .as_str()
                .and_then(|n| challenge_work_bits(TOKEN, n))
                .is_some_and(|b| u64::from(b) >= bits);
        if ok {
            tool_result(invoice(json!({})))
        } else {
            checked(challenge.clone())
        }
    });
}

fn create_calls(s: &FakeService) -> Vec<(Value, nostr::prelude::Event)> {
    s.requests()
        .into_iter()
        .filter(|(m, _)| m["params"]["name"] == "create_invoice")
        .collect()
}

#[tokio::test]
async fn a_check_is_passed_by_the_work_route() {
    let s = FakeService::start().await;
    service_with_check(&s, check(json!({})));
    let d = client(&s);
    let inv = d
        .create_invoice(CreateInvoice::new(50_000).memo("table 4"))
        .await
        .unwrap();
    assert_eq!(inv.id, INVOICE_ID);
    let calls = create_calls(&s);
    assert_eq!(calls.len(), 2);
    let args = &calls[1].0["params"]["arguments"];
    assert_eq!(args["amount_sat"], 50_000);
    assert_eq!(args["memo"], "table 4");
    assert_eq!(args["challenge"]["token"], TOKEN);
    assert!(args["challenge"].get("answer").is_none());
    let nonce = args["challenge"]["nonce"].as_str().unwrap();
    assert!(challenge_work_bits(TOKEN, nonce).unwrap() >= 16);
    // A fresh event, with the request's own proof of work.
    assert_ne!(calls[0].1.id, calls[1].1.id);
    assert!(work_of(&calls[1].1) >= 8);
    assert!(tag_names(&calls[1].1)
        .iter()
        .any(|t| t[0] == "nonce" && t[2] == "8"));
    d.close().await;
}

#[tokio::test]
async fn the_hook_answers_the_check() {
    let s = FakeService::start().await;
    s.set_tool_fn("create_invoice", |message| {
        if message["params"]["arguments"]["challenge"]["answer"] == "K7XMP" {
            tool_result(invoice(json!({})))
        } else {
            checked(check(json!({"work_bits": 28})))
        }
    });
    let seen = Arc::new(AtomicUsize::new(0));
    let counter = seen.clone();
    let d = Deadhop::new(options(&s).on_challenge(move |c: Challenge| {
        counter.fetch_add(1, Ordering::SeqCst);
        async move {
            assert_eq!(c.work_bits, Some(28));
            Ok(Some(ChallengeAnswer::puzzle(
                c.token,
                "0",
                normalise_answer(PuzzleKind::Characters, " k7 xmp "),
            )))
        }
    }))
    .unwrap();
    d.create_invoice(CreateInvoice::new(50_000)).await.unwrap();
    assert_eq!(seen.load(Ordering::SeqCst), 1);
    let calls = create_calls(&s);
    assert_eq!(
        calls[1].0["params"]["arguments"],
        json!({"amount_sat": 50_000, "challenge": {"token": TOKEN, "nonce": "0", "answer": "K7XMP"}})
    );
    d.close().await;
}

#[tokio::test]
async fn a_declined_check_is_a_capacity_error_with_the_check() {
    let s = FakeService::start().await;
    service_with_check(&s, check(json!({})));
    let d = Deadhop::new(options(&s).on_challenge(|_| async { Ok(None) })).unwrap();
    let e = d
        .create_invoice(CreateInvoice::new(50_000))
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Capacity);
    assert_eq!(e.challenge().unwrap().token, TOKEN);
    assert_eq!(create_calls(&s).len(), 1);
    // The hook's own error comes back as it is.
    let d =
        Deadhop::new(options(&s).on_challenge(|_| async { Err(Error::new(ErrorCode::Timeout)) }))
            .unwrap();
    let e = d
        .create_invoice(CreateInvoice::new(50_000))
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Timeout);
    assert!(e.challenge().is_none());
    d.close().await;
}

#[tokio::test]
async fn too_much_work_or_a_puzzle_only_check_is_left_to_the_caller() {
    let s = FakeService::start().await;
    service_with_check(&s, check(json!({})));
    let d = Deadhop::new(options(&s).max_pow_bits(15)).unwrap();
    s.set_tool("get_info", tool_result(info(json!({"pow_bits": 0}))));
    let e = d
        .create_invoice(CreateInvoice::new(50_000))
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Capacity);
    assert_eq!(e.challenge().unwrap().work_bits, Some(16));
    assert_eq!(create_calls(&s).len(), 1);
    d.close().await;
}

#[tokio::test]
async fn a_malformed_check_is_a_plain_capacity_error() {
    let s = FakeService::start().await;
    s.set_tool("create_invoice", checked(check(json!({"v": 2}))));
    let d = client(&s);
    let e = d
        .create_invoice(CreateInvoice::new(50_000))
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Capacity);
    assert_eq!(e.message, "The service is busy. Try again later.");
    assert!(e.challenge().is_none());
    assert_eq!(create_calls(&s).len(), 1);
    d.close().await;
}

#[tokio::test]
async fn checks_are_answered_twice_at_most() {
    let s = FakeService::start().await;
    // Every answer is "wrong": a new check each time.
    s.set_tool("create_invoice", checked(check(json!({"retry": true}))));
    let d = client(&s);
    let e = d
        .create_invoice(CreateInvoice::new(50_000))
        .await
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Capacity);
    assert!(e.challenge().unwrap().retry);
    assert_eq!(create_calls(&s).len(), 3);
    d.close().await;
}

#[tokio::test]
async fn dropping_the_call_stops_the_work() {
    let s = FakeService::start().await;
    s.set_tool("create_invoice", checked(check(json!({"work_bits": 28}))));
    let d = client(&s);
    let call = d.create_invoice(CreateInvoice::new(50_000));
    assert!(tokio::time::timeout(Duration::from_millis(500), call)
        .await
        .is_err());
    assert_eq!(create_calls(&s).len(), 1);
    d.close().await;
}

#[test]
fn options_debug_hides_the_hook() {
    let o = Options::new("x", ["wss://r.example"]).on_challenge(|_| async { Ok(None) });
    assert!(format!("{o:?}").contains("on_challenge: Some(\"<hook>\")"));
    assert!(o.clone().on_challenge.is_some());
}
