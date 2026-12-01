//! A relay and a deadhop service in one process, for the transport tests.
//!
//! The relay is a real websocket server speaking NIP-01. The service unwraps each
//! request like the real one does and answers with whatever the test asks for.
//! It can also ask for NIP-42 authentication the way deadhop-relay does.

#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use deadhop_client::leading_zero_bits;
use futures_util::{SinkExt, StreamExt};
use nostr::nips::nip44;
use nostr::prelude::{Event, EventBuilder, FinalizeEvent, Keys, Kind, PublicKey, Tag};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;

pub const ADDRESS: &str = "bcrt1qw508d6qejxtdg4y5r3zarvary0c5xw7kygt080";
pub const INVOICE_ID: &str = "0123456789abcdef0123456789abcdef";

fn merged(mut base: Value, over: Value) -> Value {
    if let (Some(b), Value::Object(o)) = (base.as_object_mut(), over) {
        b.extend(o);
    }
    base
}

/// A valid invoice, with `over`'s fields replacing the defaults.
pub fn invoice(over: Value) -> Value {
    merged(
        json!({
            "id": INVOICE_ID,
            "address": ADDRESS,
            "amount_sat": 50000,
            "memo": "table 4",
            "status": "pending",
            "received_sat": 0,
            "confirmed_sat": 0,
            "created_at": 1700000000,
            "expires_at": 1700003600,
            "settled_at": null,
            "bip21": format!("bitcoin:{ADDRESS}?amount=0.00050000"),
            "confirmations_required": 1,
        }),
        over,
    )
}

/// A valid service description, with `over`'s fields replacing the defaults.
pub fn info(over: Value) -> Value {
    merged(
        json!({
            "name": "deadhop",
            "version": "0.1.0",
            "network": "regtest",
            "public_invoicing": true,
            "pow_bits": 8,
            "pow_window_secs": 600,
            "min_confirmations": 1,
            "default_expiry_secs": 3600,
            "max_expiry_secs": 86400,
            "min_amount_sat": 1000,
            "max_amount_sat": 100000000,
            "is_admin": false,
        }),
        over,
    )
}

pub fn tool_result(content: Value) -> Value {
    json!({"content": [], "structuredContent": content, "isError": false})
}

/// A JSON-RPC error the fake answers with instead of a result.
pub fn rpc_error(error: Value) -> Value {
    json!({"__error__": error})
}

pub type ToolFn = Arc<dyn Fn(&Value) -> Value + Send + Sync>;
pub type AnswerFn = Arc<dyn Fn(&State, &Value, &Event) -> Vec<String> + Send + Sync>;

#[derive(Clone)]
pub enum Tool {
    Fixed(Value),
    Dynamic(ToolFn),
}

type Sub = (String, Value, mpsc::UnboundedSender<String>);

/// How the relay treats NIP-42 authentication.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AuthMode {
    /// Never asks (most public relays).
    Off,
    /// Sends a challenge on connect and holds a subscription for `#p` until the
    /// connection authenticated as one of those keys.
    Hold,
    /// Like `Hold`, but closes the first subscription of each connection with
    /// `auth-required:` instead of holding it.
    CloseFirst,
    /// Closes every subscription with `auth-required:`.
    AlwaysClose,
}

pub struct State {
    pub keys: Keys,
    requests: Mutex<Vec<(Value, Event)>>,
    subs: Mutex<HashMap<usize, Sub>>,
    refuse: Mutex<Option<String>>,
    answer_with: Mutex<Option<AnswerFn>>,
    tools: Mutex<HashMap<String, Tool>>,
    /// Answer each request after a delay that depends on it, so replies come out of order.
    jitter: AtomicBool,
    next_conn: AtomicUsize,
    /// Every connection ends when this fires.
    hang_up: broadcast::Sender<()>,
    url: String,
    auth_mode: Mutex<AuthMode>,
    /// Challenges sent, AUTH events received (valid or not) and REQs received.
    challenges: Mutex<Vec<String>>,
    auths: Mutex<Vec<Event>>,
    reqs: AtomicUsize,
    /// Every event broadcast, so a subscription activated late still gets them.
    history: Mutex<Vec<Value>>,
}

pub struct FakeService {
    pub state: Arc<State>,
    pub pubkey: String,
    pub url: String,
    accept: JoinHandle<()>,
}

impl Drop for FakeService {
    fn drop(&mut self) {
        self.accept.abort();
    }
}

impl FakeService {
    pub async fn start() -> FakeService {
        Self::start_with(0, Keys::generate()).await
    }

    pub async fn start_with(port: u16, keys: Keys) -> FakeService {
        let mut tools = HashMap::new();
        tools.insert(
            "get_info".to_string(),
            Tool::Fixed(tool_result(info(json!({})))),
        );
        tools.insert(
            "create_invoice".to_string(),
            Tool::Fixed(tool_result(invoice(json!({})))),
        );
        let listener = TcpListener::bind(("127.0.0.1", port)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let url = format!("ws://127.0.0.1:{port}");
        let state = Arc::new(State {
            keys: keys.clone(),
            requests: Mutex::default(),
            subs: Mutex::default(),
            refuse: Mutex::default(),
            answer_with: Mutex::default(),
            tools: Mutex::new(tools),
            jitter: AtomicBool::new(false),
            next_conn: AtomicUsize::new(0),
            hang_up: broadcast::channel(1).0,
            url: url.clone(),
            auth_mode: Mutex::new(AuthMode::Off),
            challenges: Mutex::default(),
            auths: Mutex::default(),
            reqs: AtomicUsize::new(0),
            history: Mutex::default(),
        });
        let accept_state = state.clone();
        let accept = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(connection(accept_state.clone(), stream));
            }
        });
        FakeService {
            pubkey: keys.public_key().to_hex(),
            url,
            state,
            accept,
        }
    }

    pub fn keys(&self) -> &Keys {
        &self.state.keys
    }

    pub fn set_tool(&self, name: &str, body: Value) {
        self.state
            .tools
            .lock()
            .unwrap()
            .insert(name.into(), Tool::Fixed(body));
    }

    pub fn set_tool_fn(&self, name: &str, f: impl Fn(&Value) -> Value + Send + Sync + 'static) {
        self.state
            .tools
            .lock()
            .unwrap()
            .insert(name.into(), Tool::Dynamic(Arc::new(f)));
    }

    pub fn answer_with(
        &self,
        f: impl Fn(&State, &Value, &Event) -> Vec<String> + Send + Sync + 'static,
    ) {
        *self.state.answer_with.lock().unwrap() = Some(Arc::new(f));
    }

    /// Answer every request normally again.
    pub fn answer_normally(&self) {
        *self.state.answer_with.lock().unwrap() = None;
    }

    /// Drop every client connection (the relay restarts, as far as clients can tell).
    pub fn hang_up(&self) {
        let _ = self.state.hang_up.send(());
    }

    pub fn refuse(&self, why: &str) {
        *self.state.refuse.lock().unwrap() = Some(why.into());
    }

    /// How new connections treat NIP-42 authentication.
    pub fn auth(&self, mode: AuthMode) {
        *self.state.auth_mode.lock().unwrap() = mode;
    }

    pub fn challenges(&self) -> Vec<String> {
        self.state.challenges.lock().unwrap().clone()
    }

    pub fn auths(&self) -> Vec<Event> {
        self.state.auths.lock().unwrap().clone()
    }

    pub fn reqs(&self) -> usize {
        self.state.reqs.load(Ordering::SeqCst)
    }

    pub fn jitter(&self) {
        self.state.jitter.store(true, Ordering::SeqCst);
    }

    pub fn requests(&self) -> Vec<(Value, Event)> {
        self.state.requests.lock().unwrap().clone()
    }

    /// Names of the tools called so far, in order.
    pub fn tool_calls(&self) -> Vec<String> {
        self.requests()
            .iter()
            .filter(|(m, _)| m["method"] == "tools/call")
            .map(|(m, _)| m["params"]["name"].as_str().unwrap_or_default().to_string())
            .collect()
    }
}

pub fn work_of(event: &Event) -> u32 {
    leading_zero_bits(&event.id.to_hex())
}

pub fn tag_names(event: &Event) -> Vec<Vec<String>> {
    event.tags.iter().map(|t| t.as_slice().to_vec()).collect()
}

async fn connection(state: Arc<State>, stream: tokio::net::TcpStream) {
    let Ok(ws) = tokio_tungstenite::accept_async(stream).await else {
        return;
    };
    let conn = state.next_conn.fetch_add(1, Ordering::SeqCst);
    let mode = *state.auth_mode.lock().unwrap();
    let mut hang_up = state.hang_up.subscribe();
    let (mut sink, mut source) = ws.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let writer = tokio::spawn(async move {
        while let Some(text) = rx.recv().await {
            if sink.send(Message::text(text)).await.is_err() {
                break;
            }
        }
    });
    let challenge = format!("{conn}-{}", Keys::generate().public_key().to_hex());
    if mode != AuthMode::Off {
        state.challenges.lock().unwrap().push(challenge.clone());
        let _ = tx.send(json!(["AUTH", challenge]).to_string());
    }
    // The key this connection authenticated as, and a subscription waiting for it.
    let mut authed: Option<String> = None;
    let mut held: Option<(String, Value)> = None;
    let mut closed_one = false;
    loop {
        let msg = tokio::select! {
            msg = source.next() => match msg {
                Some(Ok(msg)) => msg,
                _ => break,
            },
            _ = hang_up.recv() => break,
        };
        let Message::Text(text) = msg else { continue };
        let msg: Value = serde_json::from_str(text.as_str()).unwrap();
        match msg[0].as_str() {
            Some("REQ") => {
                state.reqs.fetch_add(1, Ordering::SeqCst);
                let sub = msg[1].as_str().unwrap().to_string();
                let filter = msg[2].clone();
                let close = match mode {
                    AuthMode::Off | AuthMode::Hold => false,
                    AuthMode::CloseFirst => !std::mem::replace(&mut closed_one, true),
                    AuthMode::AlwaysClose => true,
                };
                if close {
                    let why = "auth-required: authenticate as the subscribed key";
                    let _ = tx.send(json!(["CLOSED", sub, why]).to_string());
                } else if mode == AuthMode::Off || allowed(&authed, &filter) {
                    // Asked again after a CLOSED: deliver what it missed meanwhile, as the
                    // service's reply can come before the client subscribes again.
                    state.activate(conn, sub, filter, &tx, closed_one);
                } else {
                    held = Some((sub, filter));
                }
            }
            Some("AUTH") => {
                let ev: Event = serde_json::from_value(msg[1].clone()).unwrap();
                state.auths.lock().unwrap().push(ev.clone());
                let tags = tag_names(&ev);
                let valid = mode != AuthMode::Off
                    && ev.verify().is_ok()
                    && ev.kind.as_u16() == 22242
                    && ev.content.is_empty()
                    && tags.contains(&vec!["relay".to_string(), state.url.clone()])
                    && tags.contains(&vec!["challenge".to_string(), challenge.clone()]);
                let why = if valid { "" } else { "invalid: bad auth" };
                let _ = tx.send(json!(["OK", ev.id.to_hex(), valid, why]).to_string());
                if valid {
                    authed = Some(ev.pubkey.to_hex());
                    if held.as_ref().is_some_and(|(_, f)| allowed(&authed, f)) {
                        let (sub, filter) = held.take().unwrap();
                        state.activate(conn, sub, filter, &tx, true);
                    }
                }
            }
            Some("EVENT") => {
                let ev = msg[1].clone();
                let refuse = state.refuse.lock().unwrap().clone();
                if let Some(why) = refuse {
                    let _ = tx.send(json!(["OK", ev["id"], false, why]).to_string());
                    continue;
                }
                let _ = tx.send(json!(["OK", ev["id"], true, ""]).to_string());
                if state.jitter.load(Ordering::SeqCst) {
                    let state = state.clone();
                    tokio::spawn(async move {
                        let delay =
                            u64::from_str_radix(&ev["id"].as_str().unwrap()[..2], 16).unwrap() % 64;
                        tokio::time::sleep(Duration::from_millis(delay)).await;
                        state.serve(ev);
                    });
                } else {
                    state.serve(ev);
                }
            }
            _ => {}
        }
    }
    state.subs.lock().unwrap().remove(&conn);
    writer.abort();
}

/// Whether a connection authenticated as `authed` may read `filter`.
fn allowed(authed: &Option<String>, filter: &Value) -> bool {
    let wanted = filter["#p"].as_array().cloned().unwrap_or_default();
    authed
        .as_ref()
        .is_some_and(|key| wanted.contains(&Value::String(key.clone())))
}

fn matches(filter: &Value, ev: &Value) -> bool {
    let kinds = filter["kinds"].as_array().cloned().unwrap_or_default();
    let wanted = filter["#p"].as_array().cloned().unwrap_or_default();
    let ps: Vec<Value> = ev["tags"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t[0] == "p")
        .map(|t| t[1].clone())
        .collect();
    kinds.contains(&ev["kind"]) && ps.iter().any(|p| wanted.contains(p))
}

impl State {
    /// Start delivering to a subscription. One that was held first gets what was
    /// broadcast meanwhile, as deadhop-relay delivers the events it held.
    fn activate(
        &self,
        conn: usize,
        sub: String,
        filter: Value,
        tx: &mpsc::UnboundedSender<String>,
        was_held: bool,
    ) {
        let mut subs = self.subs.lock().unwrap();
        for ev in self.history.lock().unwrap().iter() {
            if was_held && matches(&filter, ev) {
                let _ = tx.send(json!(["EVENT", sub, ev]).to_string());
            }
        }
        let _ = tx.send(json!(["EOSE", sub]).to_string());
        subs.insert(conn, (sub, filter, tx.clone()));
    }

    fn serve(&self, wrap_raw: Value) {
        let wrap: Event = serde_json::from_value(wrap_raw).unwrap();
        wrap.verify().expect("wrap signature");
        assert_eq!(wrap.kind.as_u16(), 21059);
        let plain = nip44::decrypt(self.keys.secret_key(), &wrap.pubkey, &wrap.content).unwrap();
        let inner = Event::from_json(plain).unwrap();
        inner.verify().expect("inner signature");
        assert_eq!(inner.kind.as_u16(), 25910);
        let me = self.keys.public_key().to_hex();
        assert!(tag_names(&inner).contains(&vec!["p".to_string(), me]));
        let message: Value = serde_json::from_str(&inner.content).unwrap();
        self.requests
            .lock()
            .unwrap()
            .push((message.clone(), inner.clone()));
        if message.get("id").is_none() {
            return;
        }
        let answer = self.answer_with.lock().unwrap().clone();
        let replies = match answer {
            Some(f) => f(self, &message, &inner),
            None => vec![self.reply_event(&inner, &self.result_for(&message), None, None, 21059)],
        };
        for reply in replies {
            self.broadcast(&reply);
        }
    }

    pub fn broadcast(&self, event_json: &str) {
        let ev: Value = serde_json::from_str(event_json).unwrap();
        let subs = self.subs.lock().unwrap();
        self.history.lock().unwrap().push(ev.clone());
        for (sub, filter, tx) in subs.values() {
            if matches(filter, &ev) {
                let _ = tx.send(json!(["EVENT", sub, ev]).to_string());
            }
        }
    }

    pub fn result_for(&self, message: &Value) -> Value {
        let body = if message["method"] == "initialize" {
            json!({
                "protocolVersion": "2025-03-26",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "fake", "version": "0"},
            })
        } else {
            let name = message["params"]["name"].as_str().unwrap();
            let tool = self.tools.lock().unwrap().get(name).cloned();
            match tool.unwrap_or_else(|| panic!("no tool {name}")) {
                Tool::Fixed(v) => v,
                Tool::Dynamic(f) => f(message),
            }
        };
        if let Some(error) = body.get("__error__") {
            return json!({"jsonrpc": "2.0", "id": message["id"], "error": error});
        }
        json!({"jsonrpc": "2.0", "id": message["id"], "result": body})
    }

    /// A reply wrapped like the service wraps one: inner kind 25910 signed by
    /// `signer` (the service by default) naming `e_tag` (the request by default).
    pub fn reply_event(
        &self,
        request: &Event,
        message: &Value,
        signer: Option<&Keys>,
        e_tag: Option<&str>,
        kind: u16,
    ) -> String {
        let signer = signer.unwrap_or(&self.keys);
        let request_id = request.id.to_hex();
        let inner = EventBuilder::new(Kind::from_u16(25910), message.to_string())
            .tag(Tag::public_key(request.pubkey))
            .tag(Tag::parse(["e", e_tag.unwrap_or(&request_id)]).unwrap())
            .finalize(signer)
            .unwrap();
        wrap(&inner.as_json(), request.pubkey, kind)
    }
}

/// Seal `inner_json` to `client` from a throwaway key, in a gift wrap of `kind`.
pub fn wrap(inner_json: &str, client: PublicKey, kind: u16) -> String {
    let eph = Keys::generate();
    let sealed = nip44::encrypt(eph.secret_key(), &client, inner_json, nip44::Version::V2).unwrap();
    EventBuilder::new(Kind::from_u16(kind), sealed)
        .tag(Tag::public_key(client))
        .finalize(&eph)
        .unwrap()
        .as_json()
}
