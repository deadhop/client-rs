//! The client: one lazily opened connection to one deadhop service.

use std::fmt;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::{BoxFuture, FutureExt, Shared};
use nostr::prelude::{Keys, PublicKey};
use serde_json::{json, Map, Value};
use tokio::time::Instant;

use crate::challenge::{solve_work, Challenge, ChallengeAnswer, CHALLENGE_RETRIES};
use crate::config::{parse_config, parse_secret, ConfigError, ServiceConfig};
use crate::error::{Error, ErrorCode};
use crate::models::{parse_info, parse_invoice, Invoice, InvoiceStatus, ServiceInfo};
use crate::pow::{check_bits, MAX_POW_BITS};
use crate::transport::Transport;

/// This crate's version, sent to the service as `clientInfo.version`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// How long connecting waits for the service to answer before giving up.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a call waits for its answer.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(60);
/// MCP protocol version sent in `initialize`.
pub const PROTOCOL_VERSION: &str = "2025-03-26";

/// Answers a spam check for [`Deadhop::create_invoice`]: see [`Options::on_challenge`].
pub type ChallengeHook = Arc<
    dyn Fn(Challenge) -> BoxFuture<'static, Result<Option<ChallengeAnswer>, Error>> + Send + Sync,
>;

/// How to reach a service and who signs. Start with [`Options::new`].
#[derive(Clone)]
pub struct Options {
    /// The service's public key: hex, `npub` or `nprofile`.
    pub server_pubkey: String,
    /// 1 to 8 `wss://` (or `ws://`) relays the service listens on.
    pub relays: Vec<String>,
    /// Who signs requests, as an `nsec` or hex. `None` uses a throwaway key: a guest,
    /// who must do proof of work to create invoices. An operator key creates invoices
    /// without proof of work.
    pub secret_key: Option<String>,
    /// How long connecting may take (default 20 s).
    pub connect_timeout: Duration,
    /// How long each call waits for its answer (default 60 s).
    pub call_timeout: Duration,
    /// Most proof of work this client will do, in bits (default 28).
    pub max_pow_bits: u8,
    /// Name sent to the service as `clientInfo.name` (default `deadhop-client-rs`).
    pub client_name: String,
    /// Answers spam checks instead of the automatic work route (default: none).
    pub on_challenge: Option<ChallengeHook>,
}

impl Options {
    /// Options for the service with this key on these relays, with every default.
    pub fn new<I, S>(server_pubkey: impl Into<String>, relays: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Options {
            server_pubkey: server_pubkey.into(),
            relays: relays.into_iter().map(Into::into).collect(),
            secret_key: None,
            connect_timeout: CONNECT_TIMEOUT,
            call_timeout: CALL_TIMEOUT,
            max_pow_bits: MAX_POW_BITS,
            client_name: "deadhop-client-rs".to_string(),
            on_challenge: None,
        }
    }

    /// Sign with this key (`nsec` or hex) instead of a throwaway one.
    pub fn secret_key(mut self, secret_key: impl Into<String>) -> Self {
        self.secret_key = Some(secret_key.into());
        self
    }

    /// Set how long connecting may take.
    pub fn connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = timeout;
        self
    }

    /// Set how long each call waits for its answer.
    pub fn call_timeout(mut self, timeout: Duration) -> Self {
        self.call_timeout = timeout;
        self
    }

    /// Set the most proof of work this client will do, in bits.
    pub fn max_pow_bits(mut self, bits: u8) -> Self {
        self.max_pow_bits = bits;
        self
    }

    /// Answer spam checks with `hook` instead of the automatic work route.
    ///
    /// While the service sees invoice spam, `create_invoice` may get a [`Challenge`]
    /// back. With a hook, the client calls it with the challenge and sends the request
    /// again with the [`ChallengeAnswer`] it returns (the work done with
    /// [`solve_work`], and the puzzle's answer if it took that route). Returning
    /// `Ok(None)` declines: the call then fails with [`ErrorCode::Capacity`] and the
    /// challenge ([`Error::challenge`]). An error from the hook is returned as it is.
    ///
    /// Without a hook, the client does the work route by itself when the challenge
    /// offers one within [`max_pow_bits`](Options::max_pow_bits).
    pub fn on_challenge<F, Fut>(mut self, hook: F) -> Self
    where
        F: Fn(Challenge) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Option<ChallengeAnswer>, Error>> + Send + 'static,
    {
        self.on_challenge = Some(Arc::new(move |c| hook(c).boxed()));
        self
    }

    /// Set the name sent to the service as `clientInfo.name`.
    pub fn client_name(mut self, name: impl Into<String>) -> Self {
        self.client_name = name.into();
        self
    }
}

impl fmt::Debug for Options {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Options")
            .field("server_pubkey", &self.server_pubkey)
            .field("relays", &self.relays)
            .field(
                "secret_key",
                &self.secret_key.as_ref().map(|_| "<redacted>"),
            )
            .field("connect_timeout", &self.connect_timeout)
            .field("call_timeout", &self.call_timeout)
            .field("max_pow_bits", &self.max_pow_bits)
            .field("client_name", &self.client_name)
            .field(
                "on_challenge",
                &self.on_challenge.as_ref().map(|_| "<hook>"),
            )
            .finish()
    }
}

/// What [`Deadhop::create_invoice`] asks for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CreateInvoice {
    /// Amount in satoshis.
    pub amount_sat: u64,
    /// Shown to whoever pays; up to 200 characters.
    pub memo: Option<String>,
    /// Lifetime in seconds (default and maximum are set by the service).
    pub expiry_secs: Option<u64>,
}

impl CreateInvoice {
    /// An invoice for `amount_sat` satoshis, with no memo and the default lifetime.
    pub fn new(amount_sat: u64) -> Self {
        CreateInvoice {
            amount_sat,
            ..Default::default()
        }
    }

    /// Add a memo.
    pub fn memo(mut self, memo: impl Into<String>) -> Self {
        self.memo = Some(memo.into());
        self
    }

    /// Set the lifetime in seconds.
    pub fn expiry_secs(mut self, secs: u64) -> Self {
        self.expiry_secs = Some(secs);
        self
    }
}

/// How [`Deadhop::wait_for_invoice`] polls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitOptions {
    /// Stop when the status is one of these (default: confirmed or expired).
    pub until: Vec<InvoiceStatus>,
    /// Time between lookups (default 5 s).
    pub interval: Duration,
    /// Give up with [`ErrorCode::Timeout`] after this long (default: never).
    pub timeout: Option<Duration>,
}

impl Default for WaitOptions {
    fn default() -> Self {
        WaitOptions {
            until: vec![InvoiceStatus::Confirmed, InvoiceStatus::Expired],
            interval: Duration::from_secs(5),
            timeout: None,
        }
    }
}

impl WaitOptions {
    /// Stop when the status is one of `statuses`.
    pub fn until(mut self, statuses: impl IntoIterator<Item = InvoiceStatus>) -> Self {
        self.until = statuses.into_iter().collect();
        self
    }

    /// Set the time between lookups.
    pub fn interval(mut self, interval: Duration) -> Self {
        self.interval = interval;
        self
    }

    /// Give up after this long.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }
}

struct Session {
    transport: Transport,
    info: ServiceInfo,
}

type Connecting = Shared<BoxFuture<'static, Result<Arc<Session>, Error>>>;

enum Slot {
    Empty,
    /// An attempt in progress, numbered so only that attempt settles the slot.
    Connecting(u64, Connecting),
    Ready(Arc<Session>),
}

struct Inner {
    config: ServiceConfig,
    keys: Keys,
    connect_timeout: Duration,
    call_timeout: Duration,
    max_pow_bits: u8,
    client_name: String,
    on_challenge: Option<ChallengeHook>,
    session: Mutex<Slot>,
    attempts: AtomicU64,
}

/// A deadhop service. Connects on first use; cheap to clone, share one per process.
///
/// Many calls may be in flight at once. Call [`close`](Deadhop::close) when done; the
/// next call opens the connections again.
#[derive(Clone)]
pub struct Deadhop {
    inner: Arc<Inner>,
}

impl fmt::Debug for Deadhop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Deadhop")
            .field("server_pubkey", &self.inner.config.server_pubkey)
            .field("relays", &self.inner.config.relays)
            .field("pubkey", &self.pubkey())
            .finish_non_exhaustive()
    }
}

fn slot(m: &Mutex<Slot>) -> std::sync::MutexGuard<'_, Slot> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Deadhop {
    /// Check the options and make a client. Nothing is connected yet.
    ///
    /// Fails if the server key, the relays or the secret key are unusable.
    pub fn new(options: Options) -> Result<Deadhop, ConfigError> {
        let config = parse_config(&options.server_pubkey, &options.relays)?;
        let keys = match &options.secret_key {
            None => Keys::generate(),
            Some(secret) => parse_secret(secret)?,
        };
        // A hex key that is not a point on the curve: nothing can be encrypted to it.
        PublicKey::from_hex(&config.server_pubkey)
            .and_then(|pk| pk.xonly())
            .map_err(|_| ConfigError::InvalidServerKey)?;
        Ok(Deadhop {
            inner: Arc::new(Inner {
                config,
                keys,
                connect_timeout: options.connect_timeout,
                call_timeout: options.call_timeout,
                max_pow_bits: options.max_pow_bits,
                client_name: options.client_name,
                on_challenge: options.on_challenge,
                session: Mutex::new(Slot::Empty),
                attempts: AtomicU64::new(0),
            }),
        })
    }

    /// Hex public key requests are signed with.
    pub fn pubkey(&self) -> String {
        self.inner.keys.public_key().to_hex()
    }

    /// Where this client reaches the service (key normalized to hex).
    pub fn config(&self) -> &ServiceConfig {
        &self.inner.config
    }

    async fn open(inner: Arc<Inner>) -> Result<Arc<Session>, Error> {
        let transport = Transport::new(inner.keys.clone(), &inner.config)?;
        let timeout = inner.connect_timeout;
        let handshake = async {
            // Half the budget for the relays, so an unreachable relay is reported as a
            // network error rather than the service's silence.
            transport
                .open(timeout.min(Duration::from_secs(20)) / 2)
                .await?;
            transport
                .request(
                    "initialize",
                    json!({
                        "protocolVersion": PROTOCOL_VERSION,
                        "capabilities": {},
                        "clientInfo": {"name": inner.client_name, "version": VERSION},
                    }),
                    timeout,
                    None,
                )
                .await?;
            transport.notify("notifications/initialized").await?;
            parse_info(&tool(&transport, "get_info", json!({}), timeout, None).await?)
        };
        let outcome = match tokio::time::timeout(timeout, handshake).await {
            Ok(outcome) => outcome,
            Err(_) => Err(Error::new(ErrorCode::Timeout)),
        };
        match outcome {
            Ok(info) => Ok(Arc::new(Session { transport, info })),
            Err(e) => {
                transport.close().await;
                Err(e)
            }
        }
    }

    async fn current(&self) -> Result<Arc<Session>, Error> {
        let (attempt, connecting) = {
            let mut guard = slot(&self.inner.session);
            match &*guard {
                Slot::Ready(session) => return Ok(session.clone()),
                Slot::Connecting(attempt, c) => (*attempt, c.clone()),
                Slot::Empty => {
                    let attempt = self.inner.attempts.fetch_add(1, Ordering::Relaxed);
                    let inner = self.inner.clone();
                    // Its own task: connecting goes on even if every caller gives up, and the
                    // task itself settles the slot, so a failure is never left behind.
                    let task = tokio::spawn(async move {
                        let outcome = Self::open(inner.clone()).await;
                        settle(&inner, attempt, &outcome);
                        outcome
                    });
                    let c = async move {
                        task.await.unwrap_or_else(|_| {
                            Err(Error::with_detail(
                                ErrorCode::Network,
                                "connect task failed",
                            ))
                        })
                    }
                    .boxed()
                    .shared();
                    *guard = Slot::Connecting(attempt, c.clone());
                    (attempt, c)
                }
            }
        };
        let outcome = connecting.await;
        // Normally already done by the task; this covers a task that panicked.
        settle(&self.inner, attempt, &outcome);
        outcome
    }

    /// The service's name, network, limits and the proof of work it asks of this key.
    pub async fn info(&self) -> Result<ServiceInfo, Error> {
        Ok(self.current().await?.info.clone())
    }

    /// Create an invoice. A guest key mines the proof of work the service asks for first.
    ///
    /// Fails with [`ErrorCode::PowFailed`] before sending anything if the service asks
    /// for more work than [`Options::max_pow_bits`].
    ///
    /// When the service answers with a spam check, the request is sent again with its
    /// answer: from [`Options::on_challenge`] when set, else by the work route when the
    /// check offers one within [`Options::max_pow_bits`]. Otherwise, or after
    /// [`CHALLENGE_RETRIES`] answers, it fails with [`ErrorCode::Capacity`] and the
    /// check in [`Error::challenge`]. Dropping the future stops any work.
    pub async fn create_invoice(&self, request: CreateInvoice) -> Result<Invoice, Error> {
        let session = self.current().await?;
        let mut args = Map::new();
        args.insert("amount_sat".into(), json!(request.amount_sat));
        if let Some(memo) = request.memo {
            args.insert("memo".into(), json!(memo));
        }
        if let Some(expiry) = request.expiry_secs {
            args.insert("expiry_secs".into(), json!(expiry));
        }
        // Operators are exempt from proof of work.
        let bits = if session.info.is_admin {
            0
        } else {
            session.info.pow_bits
        };
        check_bits(bits, self.inner.max_pow_bits)?;
        let mut answered = 0;
        let raw = loop {
            let error = match tool(
                &session.transport,
                "create_invoice",
                Value::Object(args.clone()),
                self.inner.call_timeout,
                Some((bits, self.inner.max_pow_bits)),
            )
            .await
            {
                Ok(raw) => break raw,
                Err(e) => e,
            };
            let Some(challenge) = error.challenge().filter(|_| answered < CHALLENGE_RETRIES) else {
                return Err(error);
            };
            let answer = match &self.inner.on_challenge {
                Some(hook) => match hook(challenge.clone()).await? {
                    Some(answer) => answer,
                    None => return Err(error),
                },
                None => match challenge.work_bits {
                    Some(work) if work <= self.inner.max_pow_bits => ChallengeAnswer::work(
                        challenge.token.clone(),
                        solve_work(&challenge.token, work).await?,
                    ),
                    _ => return Err(error),
                },
            };
            answered += 1;
            // A fresh request, with its own proof of work, carrying the answer.
            args.insert("challenge".into(), answer.to_value());
        };
        let invoice = parse_invoice(&raw)?;
        // Never report an answer about another amount as this invoice.
        if invoice.amount_sat != request.amount_sat {
            return Err(Error::new(ErrorCode::BadResponse));
        }
        Ok(invoice)
    }

    /// Look an invoice up by id. Works for any key: the id is the capability.
    pub async fn get_invoice(&self, id: &str) -> Result<Invoice, Error> {
        let session = self.current().await?;
        let raw = tool(
            &session.transport,
            "get_invoice",
            json!({"id": id}),
            self.inner.call_timeout,
            None,
        )
        .await?;
        let invoice = parse_invoice(&raw)?;
        if invoice.id != id {
            return Err(Error::new(ErrorCode::BadResponse));
        }
        Ok(invoice)
    }

    /// Poll an invoice until its status is one of `options.until`, and return it.
    ///
    /// An expired invoice can still be paid late and confirmed, so `expired` stops the
    /// wait only when `until` names it (as the default does). Fails with
    /// [`ErrorCode::Timeout`] once the next lookup would come after `options.timeout`.
    pub async fn wait_for_invoice(&self, id: &str, options: WaitOptions) -> Result<Invoice, Error> {
        let deadline = options.timeout.map(|t| Instant::now() + t);
        loop {
            let invoice = self.get_invoice(id).await?;
            if options.until.contains(&invoice.status) {
                return Ok(invoice);
            }
            if deadline.is_some_and(|d| Instant::now() + options.interval > d) {
                return Err(Error::new(ErrorCode::Timeout));
            }
            tokio::time::sleep(options.interval).await;
        }
    }

    /// Call any tool and return its `structuredContent` unvalidated (for operator tools).
    ///
    /// `Value::Null` when the result has none.
    pub async fn call_tool(&self, name: &str, arguments: Value) -> Result<Value, Error> {
        let session = self.current().await?;
        tool(
            &session.transport,
            name,
            arguments,
            self.inner.call_timeout,
            None,
        )
        .await
    }

    /// Close the relay connections. The next call opens them again.
    ///
    /// Waits for a connection attempt in progress, then closes it. Calls still waiting
    /// for an answer fail with [`ErrorCode::Network`].
    pub async fn close(&self) {
        let taken = std::mem::replace(&mut *slot(&self.inner.session), Slot::Empty);
        let session = match taken {
            Slot::Empty => return,
            Slot::Ready(session) => session,
            Slot::Connecting(_, c) => match c.await {
                Ok(session) => session,
                Err(_) => return,
            },
        };
        session.transport.close().await;
    }
}

/// Record how connect attempt `attempt` ended, unless the slot has moved on (closed).
/// A failed attempt is not remembered: the next call tries again.
fn settle(inner: &Inner, attempt: u64, outcome: &Result<Arc<Session>, Error>) {
    let mut guard = slot(&inner.session);
    if matches!(&*guard, Slot::Connecting(a, _) if *a == attempt) {
        *guard = match outcome {
            Ok(session) => Slot::Ready(session.clone()),
            Err(_) => Slot::Empty,
        };
    }
}

/// Call a tool and return its `structuredContent`.
async fn tool(
    transport: &Transport,
    name: &str,
    arguments: Value,
    timeout: Duration,
    pow: Option<(u8, u8)>,
) -> Result<Value, Error> {
    let result = transport
        .request(
            "tools/call",
            json!({"name": name, "arguments": arguments}),
            timeout,
            pow,
        )
        .await?;
    let Value::Object(mut result) = result else {
        return Err(Error::new(ErrorCode::BadResponse));
    };
    // Schema violations come back as a tool-level error result.
    if result.get("isError") == Some(&Value::Bool(true)) {
        return Err(Error::new(ErrorCode::InvalidParams));
    }
    Ok(result.remove("structuredContent").unwrap_or(Value::Null))
}
