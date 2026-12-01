//! ContextVM (MCP over Nostr) for one caller: just enough to call tools.
//!
//! A request is a JSON-RPC message in a kind 25910 event signed by the caller and
//! addressed to the service (a `p` tag). That event is encrypted with NIP-44 to
//! the service by a throwaway key and sent in a kind 21059 gift wrap, which relays
//! forward without storing. The reply comes back the same way. It is accepted only
//! when the event inside decrypts, carries a valid signature by the service's key,
//! and names the request's event id in an `e` tag. Anyone can publish a wrap
//! addressed to us, so without these checks a stranger could answer for the service.
//!
//! A relay may ask the client to authenticate (NIP-42) before it delivers anything
//! addressed to the client's key. The client answers each challenge once per
//! connection, signed by its own key, and never waits for one: relays that do not
//! ask see exactly the same traffic as before.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use futures_util::stream::FuturesUnordered;
use futures_util::{SinkExt, StreamExt};
use nostr::nips::nip44;
use nostr::prelude::{
    Event, EventBuilder, EventId, FinalizeEvent, FinalizeUnsignedEvent, Keys, Kind, PublicKey, Tag,
    Timestamp, UnsignedEvent,
};
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::Connector;

use crate::config::ServiceConfig;
use crate::error::{clip, Error, ErrorCode};

/// ContextVM request and response event kind.
pub(crate) const CTXVM_KIND: u16 = 25910;
const GIFT_WRAP_KIND: u16 = 1059;
const EPHEMERAL_GIFT_WRAP_KIND: u16 = 21059;
/// NIP-42 client authentication event kind.
const AUTH_KIND: u16 = 22242;
const MAX_MESSAGE: usize = 1024 * 1024;
const SEEN_LIMIT: usize = 4096;
const PUBLISH_TIMEOUT: Duration = Duration::from_secs(10);
const SUBSCRIPTION: &str = "deadhop";

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn network(detail: &str) -> Error {
    Error::with_detail(ErrorCode::Network, detail)
}

/// TLS with the Mozilla roots and the ring provider, chosen here so that no
/// process-wide default provider is needed (or can be ambiguous).
fn tls() -> Connector {
    static CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    let config = CONFIG.get_or_init(|| {
        let roots = rustls::RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("ring supports the default TLS versions")
            .with_root_certificates(roots)
            .with_no_client_auth();
        Arc::new(config)
    });
    Connector::Rustls(config.clone())
}

/// What the relay connections share: who we are and the requests waiting for replies.
struct Shared {
    keys: Keys,
    server: PublicKey,
    /// Inner request event id (hex) → where its reply goes.
    pending: Mutex<HashMap<String, oneshot::Sender<String>>>,
    /// Wrap ids already accepted, oldest first.
    seen: Mutex<(HashSet<EventId>, VecDeque<EventId>)>,
}

impl Shared {
    /// Handle an event from a relay. Anything that is not a valid reply is dropped.
    fn receive(&self, raw: Value) {
        let Ok(wrap) = serde_json::from_value::<Event>(raw) else {
            return;
        };
        let kind = wrap.kind.as_u16();
        if kind != GIFT_WRAP_KIND && kind != EPHEMERAL_GIFT_WRAP_KIND {
            return;
        }
        if lock(&self.seen).0.contains(&wrap.id) {
            return;
        }
        // Deserializing does not check anything: verify id and signature explicitly.
        if wrap.verify().is_err() {
            return;
        }
        let Ok(plain) = nip44::decrypt(self.keys.secret_key(), &wrap.pubkey, &wrap.content) else {
            return;
        };
        let Ok(inner) = Event::from_json(plain) else {
            return;
        };
        // The wrap is signed by a throwaway key: the inner event is what proves who answered.
        if inner.verify().is_err() {
            return;
        }
        if inner.pubkey != self.server {
            return;
        }
        if inner.kind.as_u16() != CTXVM_KIND {
            return;
        }
        {
            let mut seen = lock(&self.seen);
            let (set, order) = &mut *seen;
            if !set.insert(wrap.id) {
                return;
            }
            order.push_back(wrap.id);
            if order.len() > SEEN_LIMIT {
                if let Some(old) = order.pop_front() {
                    set.remove(&old);
                }
            }
        }
        // Only the first `e` tag counts: it must name a request still waiting.
        let Some(e) = inner
            .tags
            .iter()
            .map(Tag::as_slice)
            .find(|t| t.len() >= 2 && t[0] == "e")
        else {
            return;
        };
        let waiting = lock(&self.pending).remove(&e[1]);
        if let Some(reply) = waiting {
            let _ = reply.send(inner.content);
        }
    }
}

type Acks = Arc<Mutex<HashMap<String, oneshot::Sender<(bool, String)>>>>;

/// One open connection: a task that reads and writes the socket.
struct Conn {
    outbox: mpsc::UnboundedSender<Message>,
    acks: Acks,
    task: JoinHandle<()>,
}

/// One relay: publishes events and feeds what arrives to [`Shared::receive`].
struct Relay {
    url: String,
    conn: Mutex<Option<Conn>>,
    /// Held while reconnecting, so concurrent sends open one connection, not one each.
    reconnect: tokio::sync::Mutex<()>,
}

impl Relay {
    fn is_open(&self) -> bool {
        lock(&self.conn)
            .as_ref()
            .is_some_and(|c| !c.task.is_finished())
    }

    async fn open(&self, shared: Arc<Shared>, req: String, timeout: Duration) -> Result<(), ()> {
        let mut config = WebSocketConfig::default();
        config.max_message_size = Some(2 * MAX_MESSAGE);
        config.max_frame_size = Some(2 * MAX_MESSAGE);
        let connect = tokio_tungstenite::connect_async_tls_with_config(
            self.url.as_str(),
            Some(config),
            false,
            Some(tls()),
        );
        let (mut ws, _) = tokio::time::timeout(timeout, connect)
            .await
            .map_err(|_| ())?
            .map_err(|_| ())?;
        tokio::time::timeout(timeout, ws.send(Message::text(req.clone())))
            .await
            .map_err(|_| ())?
            .map_err(|_| ())?;
        let (outbox, mut rx) = mpsc::unbounded_channel::<Message>();
        let acks: Acks = Arc::default();
        let task_acks = acks.clone();
        let mut auth = Auth::new(self.url.clone(), req);
        let task = tokio::spawn(async move {
            'conn: loop {
                tokio::select! {
                    incoming = ws.next() => match incoming {
                        Some(Ok(Message::Text(text))) => {
                            for reply in handle(&shared, &task_acks, &mut auth, text.as_str()) {
                                if ws.send(reply).await.is_err() {
                                    break 'conn;
                                }
                            }
                        }
                        Some(Ok(_)) => {}
                        Some(Err(_)) | None => break,
                    },
                    outgoing = rx.recv() => match outgoing {
                        Some(msg) => {
                            if ws.send(msg).await.is_err() {
                                break;
                            }
                        }
                        None => {
                            let _ = tokio::time::timeout(Duration::from_secs(2), ws.close(None)).await;
                            break;
                        }
                    },
                }
            }
            // Refuse new sends first, so no acknowledgement can be left waiting.
            rx.close();
            for (_, ack) in lock(&task_acks).drain() {
                let _ = ack.send((false, "connection closed".into()));
            }
        });
        *lock(&self.conn) = Some(Conn { outbox, acks, task });
        Ok(())
    }

    /// Send an event; `(accepted, relay's message)`.
    async fn publish(&self, event_json: &str, event_id: &str) -> (bool, String) {
        let (tx, rx) = oneshot::channel();
        {
            let guard = lock(&self.conn);
            let Some(conn) = guard.as_ref().filter(|c| !c.task.is_finished()) else {
                return (false, "not connected".into());
            };
            lock(&conn.acks).insert(event_id.to_string(), tx);
            if conn
                .outbox
                .send(Message::text(format!("[\"EVENT\",{event_json}]")))
                .is_err()
            {
                lock(&conn.acks).remove(event_id);
                return (false, "connection closed".into());
            }
        }
        rx.await
            .unwrap_or_else(|_| (false, "connection closed".into()))
    }

    async fn close(&self) {
        let conn = lock(&self.conn).take();
        if let Some(Conn { outbox, task, .. }) = conn {
            drop(outbox); // the task closes the socket and ends
            let abort = task.abort_handle();
            if tokio::time::timeout(Duration::from_secs(3), task)
                .await
                .is_err()
            {
                abort.abort();
            }
        }
    }
}

/// NIP-42 state of one connection; a reconnect starts with a fresh one.
struct Auth {
    /// The relay URL as configured: the relay checks it against its own.
    url: String,
    /// Our subscription, sent again once if the relay closes it for want of AUTH.
    req: String,
    /// The latest challenge and whether we answered it.
    challenge: Option<(String, bool)>,
    resubscribed: bool,
}

impl Auth {
    fn new(url: String, req: String) -> Self {
        Auth {
            url,
            req,
            challenge: None,
            resubscribed: false,
        }
    }

    /// The answer to the latest challenge, unless it was already answered.
    fn answer(&mut self, keys: &Keys) -> Option<Message> {
        let (challenge, answered) = self.challenge.as_mut()?;
        if *answered {
            return None;
        }
        let tags = [
            Tag::parse(["relay", self.url.as_str()]).ok()?,
            Tag::parse(["challenge", challenge.as_str()]).ok()?,
        ];
        let event = EventBuilder::new(Kind::from_u16(AUTH_KIND), "")
            .tags(tags)
            .finalize(keys)
            .ok()?;
        *answered = true;
        Some(Message::text(format!("[\"AUTH\",{}]", event.as_json())))
    }

    /// The relay closed our subscription until we authenticate: answer the
    /// challenge if we have not yet, then ask again, once per connection.
    fn resubscribe(&mut self, keys: &Keys) -> Vec<Message> {
        if self.resubscribed || self.challenge.is_none() {
            return Vec::new();
        }
        self.resubscribed = true;
        let mut out: Vec<Message> = self.answer(keys).into_iter().collect();
        out.push(Message::text(self.req.clone()));
        out
    }
}

/// One message from a relay; returns what to send back.
fn handle(shared: &Shared, acks: &Acks, auth: &mut Auth, text: &str) -> Vec<Message> {
    let Ok(Value::Array(mut msg)) = serde_json::from_str::<Value>(text) else {
        return Vec::new();
    };
    match msg.first().and_then(Value::as_str) {
        Some("EVENT") if msg.len() >= 3 => shared.receive(msg.swap_remove(2)),
        Some("AUTH") if msg.len() >= 2 => {
            let Some(challenge) = msg[1].as_str() else {
                return Vec::new();
            };
            if auth.challenge.as_ref().is_none_or(|(c, _)| c != challenge) {
                auth.challenge = Some((challenge.to_string(), false));
            }
            return auth.answer(&shared.keys).into_iter().collect();
        }
        Some("CLOSED") if msg.len() >= 3 => {
            let ours = msg[1].as_str() == Some(SUBSCRIPTION);
            let why = msg[2].as_str().unwrap_or_default();
            if ours && why.starts_with("auth-required:") {
                return auth.resubscribe(&shared.keys);
            }
        }
        Some("OK") if msg.len() >= 4 => {
            let Some(id) = msg[1].as_str() else {
                return Vec::new();
            };
            let waiting = lock(acks).remove(id);
            if let Some(ack) = waiting {
                let why = match &msg[3] {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                let _ = ack.send((msg[2] == Value::Bool(true), why));
            }
        }
        _ => {}
    }
    Vec::new()
}

/// Removes a pending request however its wait ends (reply, timeout or cancellation).
struct PendingGuard<'a> {
    shared: &'a Shared,
    id: String,
}

impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        lock(&self.shared.pending).remove(&self.id);
    }
}

/// An encrypted request/reply channel to one service over its relays.
pub(crate) struct Transport {
    shared: Arc<Shared>,
    relays: Arc<Vec<Relay>>,
    next_id: AtomicU64,
    /// Reconnects closed relays in the background while another relay is open.
    redial: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for Transport {
    fn drop(&mut self) {
        if let Some(task) = lock(&self.redial).take() {
            task.abort();
        }
    }
}

impl Transport {
    pub(crate) fn new(keys: Keys, config: &ServiceConfig) -> Result<Self, Error> {
        let server = PublicKey::from_hex(&config.server_pubkey)
            .map_err(|_| Error::new(ErrorCode::Network))?;
        Ok(Transport {
            shared: Arc::new(Shared {
                keys,
                server,
                pending: Mutex::default(),
                seen: Mutex::default(),
            }),
            relays: config
                .relays
                .iter()
                .map(|url| Relay {
                    url: url.clone(),
                    conn: Mutex::new(None),
                    reconnect: tokio::sync::Mutex::new(()),
                })
                .collect::<Vec<_>>()
                .into(),
            next_id: AtomicU64::new(0),
            redial: Mutex::new(None),
        })
    }

    /// Connect to every relay that answers in time. Fails if none does.
    pub(crate) async fn open(&self, timeout: Duration) -> Result<(), Error> {
        connect_closed(&self.shared, &self.relays, timeout).await;
        if !self.relays.iter().any(Relay::is_open) {
            return Err(network("no relay could be reached"));
        }
        Ok(())
    }

    /// Reconnect closed relays. While another relay is open, do it in the background
    /// (one redial at a time), so one unreachable relay does not slow every call down.
    async fn ensure_relays(&self) {
        if self.relays.iter().all(Relay::is_open) {
            return;
        }
        if self.relays.iter().any(Relay::is_open) {
            let mut redial = lock(&self.redial);
            if redial.as_ref().is_none_or(JoinHandle::is_finished) {
                let (shared, relays) = (self.shared.clone(), self.relays.clone());
                *redial = Some(tokio::spawn(async move {
                    connect_closed(&shared, &relays, PUBLISH_TIMEOUT).await;
                }));
            }
            return;
        }
        connect_closed(&self.shared, &self.relays, PUBLISH_TIMEOUT).await;
    }

    pub(crate) async fn close(&self) {
        let redial = lock(&self.redial).take();
        if let Some(task) = redial {
            task.abort();
            let _ = task.await;
        }
        let closing: FuturesUnordered<_> = self.relays.iter().map(Relay::close).collect();
        closing.collect::<()>().await;
        // Dropping the senders fails every waiting request with "connection closed".
        lock(&self.shared.pending).clear();
    }

    fn unsigned(&self, message: &Value) -> UnsignedEvent {
        EventBuilder::new(Kind::from_u16(CTXVM_KIND), message.to_string())
            .tag(Tag::public_key(self.shared.server))
            .finalize_unsigned(self.shared.keys.public_key())
    }

    async fn send(&self, inner: &Event) -> Result<(), Error> {
        let eph = Keys::generate();
        let sealed = nip44::encrypt(
            eph.secret_key(),
            &self.shared.server,
            inner.as_json(),
            nip44::Version::V2,
        )
        .map_err(|_| network("could not encrypt the request"))?;
        let wrap = EventBuilder::new(Kind::from_u16(EPHEMERAL_GIFT_WRAP_KIND), sealed)
            .tag(Tag::public_key(self.shared.server))
            .finalize(&eph)
            .map_err(|_| network("could not sign the request"))?;
        self.ensure_relays().await;
        let open: Vec<&Relay> = self.relays.iter().filter(|r| r.is_open()).collect();
        if open.is_empty() {
            return Err(network("no relay could be reached"));
        }
        let (wrap_json, wrap_id) = (wrap.as_json(), wrap.id.to_hex());
        // Done as soon as one relay accepts it.
        let mut attempts: FuturesUnordered<_> = open
            .iter()
            .map(|r| r.publish(&wrap_json, &wrap_id))
            .collect();
        let mut refusals = Vec::new();
        let outcome = tokio::time::timeout(PUBLISH_TIMEOUT, async {
            while let Some((ok, why)) = attempts.next().await {
                if ok {
                    return true;
                }
                refusals.push(why);
            }
            false
        })
        .await;
        match outcome {
            Ok(true) => Ok(()),
            Err(_) => Err(network("no relay accepted the request")),
            Ok(false) => {
                let joined = clip(&refusals.join("; "));
                Err(network(if joined.is_empty() {
                    "no relay accepted the request"
                } else {
                    &joined
                }))
            }
        }
    }

    /// Send a JSON-RPC notification (no reply).
    pub(crate) async fn notify(&self, method: &str) -> Result<(), Error> {
        let message = json!({"jsonrpc": "2.0", "method": method});
        let inner = self
            .unsigned(&message)
            .finalize(&self.shared.keys)
            .map_err(|_| network("could not sign the request"))?;
        self.send(&inner).await
    }

    /// Send a JSON-RPC request and return its `result`.
    ///
    /// With `pow` = `(bits, max_bits)` and `bits > 0`, the request event carries
    /// that much proof of work.
    pub(crate) async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
        pow: Option<(u8, u8)>,
    ) -> Result<Value, Error> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let mut unsigned = self.unsigned(&message);
        if let Some((bits, max_bits)) = pow.filter(|(bits, _)| *bits > 0) {
            unsigned = crate::pow::mine(unsigned, bits, max_bits).await?;
        }
        let inner = unsigned
            .finalize(&self.shared.keys)
            .map_err(|_| Error::with_detail(ErrorCode::PowFailed, "could not sign the request"))?;
        let request_id = inner.id.to_hex();
        let (tx, rx) = oneshot::channel();
        lock(&self.shared.pending).insert(request_id.clone(), tx);
        let _guard = PendingGuard {
            shared: &self.shared,
            id: request_id,
        };
        self.send(&inner).await?;
        let content = match tokio::time::timeout(timeout, rx).await {
            Err(_) => return Err(Error::new(ErrorCode::Timeout)),
            Ok(Err(_)) => return Err(network("connection closed")),
            Ok(Ok(content)) => content,
        };
        let Ok(Value::Object(mut message)) = serde_json::from_str::<Value>(&content) else {
            return Err(Error::new(ErrorCode::BadResponse));
        };
        if let Some(error) = message.get("error") {
            return Err(Error::from_rpc_error(error));
        }
        message
            .remove("result")
            .ok_or_else(|| Error::new(ErrorCode::BadResponse))
    }
}

/// Connect every closed relay that answers within `timeout`.
async fn connect_closed(shared: &Arc<Shared>, relays: &[Relay], timeout: Duration) {
    // A little before now: a relay applies `since` to live events too.
    let since = Timestamp::now().as_secs().saturating_sub(60);
    let req = json!([
            "REQ",
            SUBSCRIPTION,
            {"kinds": [GIFT_WRAP_KIND, EPHEMERAL_GIFT_WRAP_KIND], "#p": [shared.keys.public_key().to_hex()], "since": since}
        ])
        .to_string();
    let attempts: FuturesUnordered<_> = relays
        .iter()
        .filter(|r| !r.is_open())
        .map(|r| {
            let (shared, req) = (shared.clone(), req.clone());
            async move {
                let _one_at_a_time = r.reconnect.lock().await;
                if r.is_open() {
                    return; // another send reconnected it meanwhile
                }
                r.close().await;
                let _ = r.open(shared, req, timeout).await;
            }
        })
        .collect();
    attempts.collect::<()>().await;
}
