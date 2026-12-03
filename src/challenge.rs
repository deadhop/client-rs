//! Spam checks: the challenge a busy service sends, the work on its token, and
//! the answers.
//!
//! While the service sees invoice spam, `create_invoice` from a key without a pass
//! fails with [`ErrorCode::Capacity`] and a [`Challenge`]. Anything that does not
//! match the protocol exactly is ignored: the error stays a plain `capacity`, so an
//! older or newer service never breaks the client.

use std::future::Future;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use bitcoin_hashes::{sha256, HashEngine};
use serde::Serialize;
use serde_json::{json, Map, Value};

use crate::error::{Error, ErrorCode};
use crate::models::{int, Checked, Invalid};
use crate::pow::MAX_POW_BITS;

/// Largest challenge accepted, as JSON.
pub const MAX_CHALLENGE_BYTES: usize = 16 * 1024;
/// Bytes a challenge token decodes to.
pub const TOKEN_BYTES: usize = 108;
/// Steps in a full turn of an `upright` puzzle.
pub const TURN_STEPS: i64 = 24;
/// How many times [`Deadhop::create_invoice`](crate::Deadhop::create_invoice) answers
/// a challenge before it gives up with the last one.
pub const CHALLENGE_RETRIES: usize = 2;

/// Largest integer JavaScript (and so the reference client) counts exactly.
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

/// What a puzzle asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PuzzleKind {
    /// Type the characters in the picture.
    Characters,
    /// Turn the picture upright.
    Upright,
    /// Pick the two tiles that differ from the others.
    Odd,
    /// Count the shapes in the picture.
    Count,
}

impl PuzzleKind {
    const ALL: [PuzzleKind; 4] = [
        PuzzleKind::Characters,
        PuzzleKind::Upright,
        PuzzleKind::Odd,
        PuzzleKind::Count,
    ];

    /// The name the service uses.
    pub fn as_str(self) -> &'static str {
        match self {
            PuzzleKind::Characters => "characters",
            PuzzleKind::Upright => "upright",
            PuzzleKind::Odd => "odd",
            PuzzleKind::Count => "count",
        }
    }

    fn input(self) -> PuzzleInput {
        match self {
            PuzzleKind::Characters => PuzzleInput::Text,
            PuzzleKind::Upright => PuzzleInput::Turn,
            PuzzleKind::Odd => PuzzleInput::Choose,
            PuzzleKind::Count => PuzzleInput::Number,
        }
    }
}

impl FromStr for PuzzleKind {
    type Err = UnknownPuzzleKind;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        PuzzleKind::ALL
            .into_iter()
            .find(|k| k.as_str() == s)
            .ok_or(UnknownPuzzleKind)
    }
}

/// The string is not one of the four puzzle kinds.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown puzzle kind")]
pub struct UnknownPuzzleKind;

/// What a `count` puzzle counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PuzzleShape {
    /// Circles.
    Circle,
    /// Squares.
    Square,
    /// Triangles.
    Triangle,
}

impl PuzzleShape {
    const ALL: [PuzzleShape; 3] = [
        PuzzleShape::Circle,
        PuzzleShape::Square,
        PuzzleShape::Triangle,
    ];

    /// The name the service uses.
    pub fn as_str(self) -> &'static str {
        match self {
            PuzzleShape::Circle => "circle",
            PuzzleShape::Square => "square",
            PuzzleShape::Triangle => "triangle",
        }
    }
}

/// How a puzzle is answered: typed text, turning the picture, choosing tiles, or a number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PuzzleInput {
    /// Typed text (`characters`).
    Text,
    /// Turns of `360 / steps` degrees (`upright`).
    Turn,
    /// Tile numbers (`odd`).
    Choose,
    /// A number (`count`).
    Number,
}

/// A greyscale picture: 2 bits a pixel (0 background, 1 noise, 2 secondary ink,
/// 3 ink), 4 pixels a byte, row-major with no row padding, first pixel in the high
/// bits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Bitmap {
    /// Width in pixels, 16 to 320.
    pub w: u16,
    /// Height in pixels, 16 to 320.
    pub h: u16,
    /// Bits a pixel: always 2.
    pub depth: u8,
    /// Standard base64 (padded) of exactly `ceil(w·h/4)` bytes.
    pub px: String,
}

impl Bitmap {
    /// The grey level (0 to 3) of every pixel, row by row.
    pub fn levels(&self) -> Vec<u8> {
        let bytes = decode_base64(&self.px, false).unwrap_or_default();
        let size = usize::from(self.w) * usize::from(self.h);
        (0..size)
            .map(|i| {
                bytes
                    .get(i >> 2)
                    .map_or(0, |b| (b >> (6 - 2 * (i & 3))) & 3)
            })
            .collect()
    }
}

/// How far one step of an `upright` puzzle turns the picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Turn {
    /// Steps in a full turn: always 24.
    pub steps: u8,
}

/// The puzzle of a challenge. The service sends no prose: word it from `kind` and `of`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Puzzle {
    /// What it asks.
    pub kind: PuzzleKind,
    /// `count` only: what to count.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub of: Option<PuzzleShape>,
    /// Work needed together with an answer (0 to 28 bits).
    pub work_bits: u8,
    /// How it is answered (always the one that goes with `kind`).
    pub input: PuzzleInput,
    /// `characters`: how many to type (5), when sent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub length: Option<u8>,
    /// `upright`: one turn is `360 / steps` degrees, when sent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn: Option<Turn>,
    /// `odd`: how many tiles to pick (2), when sent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub choose: Option<u8>,
    /// `characters`, `upright` and `count`: the picture.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<Bitmap>,
    /// `odd`: exactly 12 tiles; empty for the other kinds.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tiles: Vec<Bitmap>,
}

/// A spam check, from [`Error::challenge`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Challenge {
    /// Protocol version: always 1.
    pub v: u8,
    /// base64url of 108 bytes; the work is on these bytes. Valid for this key only,
    /// and spent by its first answer.
    pub token: String,
    /// Unix time the challenge expires.
    pub expires_at: u64,
    /// Work for the work route (16 to 28 bits); `None` when the route is off.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work_bits: Option<u8>,
    /// How long a passed check lets this key create invoices unchecked...
    pub pass_secs: u64,
    /// ...and for how many (whichever ends first).
    pub pass_invoices: u64,
    /// True right after a wrong or spent answer.
    pub retry: bool,
    /// `None` when puzzles are off; never `None` together with `work_bits`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub puzzle: Option<Puzzle>,
}

impl Challenge {
    /// Check a challenge exactly as every deadhop client does: `None` for anything
    /// that is not one (unknown fields, a version other than 1, a malformed token or
    /// picture, more than [`MAX_CHALLENGE_BYTES`] as JSON).
    pub fn parse(raw: &Value) -> Option<Challenge> {
        // Size first, as JSON text (counted in UTF-16 units, as JavaScript does).
        let json = serde_json::to_string(raw).ok()?;
        if json.encode_utf16().count() > MAX_CHALLENGE_BYTES {
            return None;
        }
        challenge(raw).ok()
    }
}

/// How a challenge is answered: `create_invoice`'s `challenge` argument.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChallengeAnswer {
    /// The challenge's token, as sent.
    pub token: String,
    /// 1 to 16 lowercase hex characters (a big-endian u64): the work on the token.
    pub nonce: String,
    /// The puzzle's answer (see [`normalise_answer`]); `None` on the work route.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
}

impl ChallengeAnswer {
    /// An answer by the work route: `nonce` is `challenge.work_bits` of work on the token.
    pub fn work(token: impl Into<String>, nonce: impl Into<String>) -> Self {
        ChallengeAnswer {
            token: token.into(),
            nonce: nonce.into(),
            answer: None,
        }
    }

    /// An answer to the puzzle, with `puzzle.work_bits` of work on the token.
    pub fn puzzle(
        token: impl Into<String>,
        nonce: impl Into<String>,
        answer: impl Into<String>,
    ) -> Self {
        ChallengeAnswer {
            token: token.into(),
            nonce: nonce.into(),
            answer: Some(answer.into()),
        }
    }

    pub(crate) fn to_value(&self) -> Value {
        let mut v = json!({"token": self.token, "nonce": self.nonce});
        if let Some(answer) = &self.answer {
            v["answer"] = json!(answer);
        }
        v
    }
}

// ─── Strict parsing ──────────────────────────────────────────────────────────

/// Only these keys, and each of `required` present. An optional key that is
/// present must hold a valid value (never `null`).
fn fields<'a>(
    raw: &'a Value,
    required: &[&str],
    optional: &[&str],
) -> Checked<&'a Map<String, Value>> {
    let obj = raw.as_object().ok_or(Invalid)?;
    if !required.iter().all(|k| obj.contains_key(*k))
        || !obj
            .keys()
            .all(|k| required.contains(&k.as_str()) || optional.contains(&k.as_str()))
    {
        return Err(Invalid);
    }
    Ok(obj)
}

fn exactly(v: &Value, want: u64) -> Checked<u8> {
    Ok(int(v, want, Some(want))? as u8)
}

fn literal(v: &Value, want: &str) -> Checked<()> {
    (v.as_str() == Some(want)).then_some(()).ok_or(Invalid)
}

fn safe(v: &Value) -> Checked<u64> {
    int(v, 0, Some(MAX_SAFE_INTEGER))
}

fn bitmap(raw: &Value) -> Checked<Bitmap> {
    let r = fields(raw, &["w", "h", "depth", "px"], &[])?;
    let w = int(&r["w"], 16, Some(320))? as u16;
    let h = int(&r["h"], 16, Some(320))? as u16;
    let depth = exactly(&r["depth"], 2)?;
    let px = r["px"].as_str().ok_or(Invalid)?;
    let bytes = decode_base64(px, false).ok_or(Invalid)?;
    if bytes.len() != (usize::from(w) * usize::from(h)).div_ceil(4) {
        return Err(Invalid);
    }
    Ok(Bitmap {
        w,
        h,
        depth,
        px: px.to_string(),
    })
}

fn puzzle(raw: &Value) -> Checked<Puzzle> {
    let kind: PuzzleKind = raw
        .get("kind")
        .and_then(Value::as_str)
        .and_then(|k| k.parse().ok())
        .ok_or(Invalid)?;
    let (required, optional): (&[&str], &[&str]) = match kind {
        PuzzleKind::Characters => (&["kind", "work_bits", "input", "image"], &["length"]),
        PuzzleKind::Upright => (&["kind", "work_bits", "input", "image"], &["turn"]),
        PuzzleKind::Odd => (&["kind", "work_bits", "input", "tiles"], &["choose"]),
        PuzzleKind::Count => (&["kind", "of", "work_bits", "input", "image"], &[]),
    };
    let r = fields(raw, required, optional)?;
    let input = kind.input();
    literal(
        &r["input"],
        match input {
            PuzzleInput::Text => "text",
            PuzzleInput::Turn => "turn",
            PuzzleInput::Choose => "choose",
            PuzzleInput::Number => "number",
        },
    )?;
    let of = match r.get("of") {
        None => None,
        Some(v) => {
            let s = v.as_str().ok_or(Invalid)?;
            Some(
                PuzzleShape::ALL
                    .into_iter()
                    .find(|x| x.as_str() == s)
                    .ok_or(Invalid)?,
            )
        }
    };
    let turn = match r.get("turn") {
        None => None,
        Some(t) => {
            let t = fields(t, &["steps"], &[])?;
            Some(Turn {
                steps: exactly(&t["steps"], TURN_STEPS as u64)?,
            })
        }
    };
    let tiles = match r.get("tiles") {
        None => Vec::new(),
        Some(t) => {
            let t = t.as_array().ok_or(Invalid)?;
            if t.len() != 12 {
                return Err(Invalid);
            }
            t.iter().map(bitmap).collect::<Checked<_>>()?
        }
    };
    Ok(Puzzle {
        kind,
        of,
        work_bits: int(&r["work_bits"], 0, Some(u64::from(MAX_POW_BITS)))? as u8,
        input,
        length: r.get("length").map(|v| exactly(v, 5)).transpose()?,
        turn,
        choose: r.get("choose").map(|v| exactly(v, 2)).transpose()?,
        image: r.get("image").map(bitmap).transpose()?,
        tiles,
    })
}

fn challenge(raw: &Value) -> Checked<Challenge> {
    let r = fields(
        raw,
        &[
            "v",
            "token",
            "expires_at",
            "pass_secs",
            "pass_invoices",
            "retry",
        ],
        &["work_bits", "puzzle"],
    )?;
    let token = r["token"].as_str().ok_or(Invalid)?;
    if token.len() > 256 || decode_base64(token, true).map(|b| b.len()) != Some(TOKEN_BYTES) {
        return Err(Invalid);
    }
    let c = Challenge {
        v: exactly(&r["v"], 1)?,
        token: token.to_string(),
        expires_at: safe(&r["expires_at"])?,
        work_bits: r
            .get("work_bits")
            .map(|v| int(v, 16, Some(28)).map(|b| b as u8))
            .transpose()?,
        pass_secs: safe(&r["pass_secs"])?,
        pass_invoices: safe(&r["pass_invoices"])?,
        retry: r["retry"].as_bool().ok_or(Invalid)?,
        puzzle: r.get("puzzle").map(puzzle).transpose()?,
    };
    if c.work_bits.is_none() && c.puzzle.is_none() {
        return Err(Invalid);
    }
    Ok(c)
}

const STANDARD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const URL_SAFE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Decode `text`: standard base64 with padding, or (`url`) base64url without
/// padding. `None` when it is anything else. Trailing bits are not checked, as in
/// the reference client.
fn decode_base64(text: &str, url: bool) -> Option<Vec<u8>> {
    let mut body = text.as_bytes();
    if !url {
        if !body.len().is_multiple_of(4) {
            return None;
        }
        body = body
            .strip_suffix(b"==")
            .or_else(|| body.strip_suffix(b"="))
            .unwrap_or(body);
    }
    if body.len() % 4 == 1 {
        return None;
    }
    let alphabet = if url { URL_SAFE } else { STANDARD };
    let mut out = Vec::with_capacity(body.len() * 3 / 4);
    let (mut buffer, mut held) = (0u32, 0u32);
    for &c in body {
        let value = alphabet.iter().position(|&a| a == c)? as u32;
        buffer = ((buffer << 6) | value) & 0xff_ffff;
        held += 6;
        if held >= 8 {
            held -= 8;
            out.push((buffer >> held) as u8);
        }
    }
    Some(out)
}

// ─── The work ────────────────────────────────────────────────────────────────

fn zero_bits(hash: &[u8]) -> u32 {
    let mut bits = 0;
    for &b in hash {
        bits += b.leading_zeros();
        if b != 0 {
            break;
        }
    }
    bits
}

fn token_bytes(token: &str) -> Option<Vec<u8>> {
    decode_base64(token, true).filter(|b| b.len() == TOKEN_BYTES)
}

fn work_with(base: &sha256::HashEngine, nonce: u64) -> u32 {
    let mut e = base.clone();
    e.input(&nonce.to_be_bytes());
    zero_bits(sha256::Hash::from_engine(e).as_byte_array())
}

fn engine(token: &[u8]) -> sha256::HashEngine {
    let mut e = sha256::HashEngine::default();
    e.input(token);
    e
}

/// Leading zero bits of SHA-256(token bytes ‖ nonce as 8 big-endian bytes): how much
/// work `nonce` is on `token`, as the service checks it.
///
/// `None` when the token is not base64url of 108 bytes, or the nonce not 1 to 16
/// lowercase hex characters.
pub fn challenge_work_bits(token: &str, nonce: &str) -> Option<u32> {
    let bytes = token_bytes(token)?;
    if nonce.is_empty()
        || nonce.len() > 16
        || !nonce
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    let n = u64::from_str_radix(nonce, 16).ok()?;
    Some(work_with(&engine(&bytes), n))
}

fn failed(detail: &str) -> Error {
    Error::with_detail(ErrorCode::PowFailed, detail)
}

/// Sets the flag when dropped: the workers see it and stop.
struct StopOnDrop(Arc<AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Hashes between looks at the stop flag.
const SLICE: u64 = 4096;

#[cfg(test)]
pub(crate) static RUNNING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn worker(
    base: sha256::HashEngine,
    bits: u32,
    start: u64,
    step: u64,
    stop: &AtomicBool,
) -> Option<u64> {
    let mut n = start;
    let mut count = 0u64;
    loop {
        if work_with(&base, n) >= bits {
            return Some(n);
        }
        count += 1;
        if count.is_multiple_of(SLICE) && stop.load(Ordering::Relaxed) {
            return None;
        }
        n = n.checked_add(step)?;
    }
}

/// Find a nonce that makes SHA-256(token bytes ‖ nonce as 8 big-endian bytes)
/// start with `bits` zero bits, as the service checks it, and return it in
/// lowercase hex, as [`ChallengeAnswer::nonce`] takes it.
///
/// Works on every core, on threads of its own. Dropping the future stops them.
/// Fails with [`ErrorCode::PowFailed`] for more than [`MAX_POW_BITS`] bits or a
/// token that is not base64url of 108 bytes.
pub fn solve_work(
    token: &str,
    bits: u8,
) -> impl Future<Output = Result<String, Error>> + Send + 'static {
    let prepared = if bits > MAX_POW_BITS {
        Err(failed(&format!(
            "The service asks for {bits} bits of work; this client stops at {MAX_POW_BITS}."
        )))
    } else {
        token_bytes(token).ok_or_else(|| failed("The challenge token is malformed."))
    };
    async move {
        let base = engine(&prepared?);
        if bits == 0 {
            // Every nonce will do: answer the first, as a miner counting from 0 would.
            return Ok("0".to_owned());
        }
        let bits = u32::from(bits);
        let stop = Arc::new(AtomicBool::new(false));
        let _stop_on_drop = StopOnDrop(stop.clone());
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(64)) as u64;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        for i in 0..threads {
            let (base, stop, tx) = (base.clone(), stop.clone(), tx.clone());
            let spawned = std::thread::Builder::new()
                .name("deadhop-work".into())
                .spawn(move || {
                    #[cfg(test)]
                    RUNNING.fetch_add(1, Ordering::SeqCst);
                    if let Some(n) = worker(base, bits, i, threads, &stop) {
                        stop.store(true, Ordering::Relaxed);
                        let _ = tx.send(n);
                    }
                    #[cfg(test)]
                    RUNNING.fetch_sub(1, Ordering::SeqCst);
                });
            if spawned.is_err() && i == 0 {
                return Err(failed("could not start a thread for the work"));
            }
        }
        drop(tx);
        let n = rx
            .recv()
            .await
            .ok_or_else(|| failed("no nonce gives that much work"))?;
        // Never send work the service would refuse.
        if work_with(&base, n) < bits {
            return Err(failed("The work does not check out."));
        }
        Ok(format!("{n:x}"))
    }
}

// ─── Answers ─────────────────────────────────────────────────────────────────

/// Whitespace as JavaScript's `\s` and `trim()` see it.
fn js_space(c: char) -> bool {
    (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}'
}

/// At most 16 UTF-16 units, as JavaScript's `slice(0, 16)`, without splitting a character.
fn clip16(text: &str) -> String {
    let mut units = 0;
    text.chars()
        .take_while(|c| {
            units += c.len_utf16();
            units <= 16
        })
        .collect()
}

/// A run of ASCII digits, without leading zeros (`0` for all zeros).
fn plain_number(digits: &str) -> &str {
    let t = digits.trim_start_matches('0');
    if t.is_empty() {
        "0"
    } else {
        t
    }
}

/// An answer as the service compares it: `characters` without whitespace and in
/// capitals; `upright` as steps 0 to 23; `count` as a plain number; `odd` as the tile
/// numbers (from 0), ascending, without repeats: `2,10`. At most 16 characters.
pub fn normalise_answer(kind: PuzzleKind, raw: &str) -> String {
    let text = raw.trim_matches(js_space);
    let out = match kind {
        PuzzleKind::Characters => raw
            .chars()
            .filter(|c| !js_space(*c))
            .collect::<String>()
            .to_uppercase(),
        PuzzleKind::Odd => {
            let mut tiles: Vec<&str> = text
                .split(|c: char| js_space(c) || c == ',')
                .filter(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit()))
                .map(plain_number)
                .collect();
            // Numeric order: shorter (without leading zeros) is smaller.
            tiles.sort_by(|a, b| a.len().cmp(&b.len()).then_with(|| a.cmp(b)));
            tiles.dedup();
            tiles.join(",")
        }
        PuzzleKind::Upright | PuzzleKind::Count => {
            let (negative, digits) = match text.strip_prefix('-') {
                Some(rest) => (true, rest),
                None => (false, text),
            };
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                text.to_string()
            } else if kind == PuzzleKind::Upright {
                let m = digits
                    .bytes()
                    .fold(0i64, |m, d| (m * 10 + i64::from(d - b'0')) % TURN_STEPS);
                let m = if negative {
                    (TURN_STEPS - m) % TURN_STEPS
                } else {
                    m
                };
                m.to_string()
            } else {
                let n = plain_number(digits);
                if negative && n != "0" {
                    format!("-{n}")
                } else {
                    n.to_string()
                }
            }
        }
    };
    clip16(&out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "CzBVep_E6Q4zWH2ix-wRNluApcrvFDleg6jN8hc8YYar0PUaP2SJrtP4HUJnjLHW-yBFao-02f4jSG2St9wBJktwlbrfBClOc5i94gcsUXabwOUKL1R5nsPoDTJXfKHG6xA1Wn-kye4TOF2C";

    #[tokio::test(flavor = "multi_thread")]
    async fn dropping_the_work_stops_every_thread() {
        let work = solve_work(TOKEN, 28);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(300), work)
                .await
                .is_err(),
            "28 bits cannot be done that fast"
        );
        for _ in 0..200 {
            if RUNNING.load(Ordering::SeqCst) == 0 {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("the work threads did not stop");
    }

    #[tokio::test]
    async fn solves_and_refuses() {
        let nonce = solve_work(TOKEN, 12).await.unwrap();
        assert!(challenge_work_bits(TOKEN, &nonce).unwrap() >= 12);
        assert_eq!(solve_work(TOKEN, 0).await.unwrap(), "0");
        let e = solve_work(TOKEN, 29).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::PowFailed);
        assert!(e.message.contains("29 bits"), "{}", e.message);
        let e = solve_work("AAAA", 8).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::PowFailed);
    }

    #[test]
    fn base64_is_strict() {
        assert_eq!(decode_base64("AAAA", false), Some(vec![0, 0, 0]));
        assert_eq!(decode_base64("AA==", false), Some(vec![0]));
        assert_eq!(decode_base64("AA", false), None);
        assert_eq!(decode_base64("A===", false), None);
        assert_eq!(decode_base64("AA", true), Some(vec![0]));
        assert_eq!(decode_base64("A", true), None);
        assert_eq!(decode_base64("AA==", true), None);
        assert_eq!(decode_base64("+/", true), None);
        assert_eq!(decode_base64("-_", false), None);
        // Trailing bits are not checked, as in the reference client.
        assert_eq!(decode_base64("AB", true), Some(vec![0]));
    }

    #[test]
    fn nulls_and_lookalikes_are_refused() {
        let ok = json!({"v": 1, "token": TOKEN, "expires_at": 1, "work_bits": 16, "pass_secs": 0, "pass_invoices": 0, "retry": false});
        assert!(Challenge::parse(&ok).is_some());
        for (k, v) in [
            ("puzzle", Value::Null),
            ("work_bits", Value::Null),
            ("v", json!(true)),
            ("retry", json!(1)),
            ("v", json!("1")),
            ("expires_at", json!(-1)),
            ("expires_at", json!(9_007_199_254_740_992u64)),
        ] {
            let mut c = ok.clone();
            c[k] = v;
            assert!(Challenge::parse(&c).is_none(), "{k}");
        }
        let mut c = ok.clone();
        c.as_object_mut().unwrap().remove("retry");
        assert!(Challenge::parse(&c).is_none());
        let mut c = ok.clone();
        c["work_bits"] = json!(16.0);
        assert_eq!(Challenge::parse(&c).unwrap().work_bits, Some(16));
    }

    #[test]
    fn answers() {
        assert_eq!(normalise_answer(PuzzleKind::Odd, "10 2,2 x 02"), "2,10");
        assert_eq!(normalise_answer(PuzzleKind::Count, "-0"), "0");
        assert_eq!(normalise_answer(PuzzleKind::Count, "-007"), "-7");
        assert_eq!(normalise_answer(PuzzleKind::Count, " seven "), "seven");
        assert_eq!(normalise_answer(PuzzleKind::Upright, "-25"), "23");
        assert_eq!(normalise_answer(PuzzleKind::Upright, "-"), "-");
        assert_eq!(
            normalise_answer(PuzzleKind::Characters, &"ab".repeat(10)),
            "ABABABABABABABAB"
        );
        assert_eq!("odd".parse::<PuzzleKind>(), Ok(PuzzleKind::Odd));
        assert!("x".parse::<PuzzleKind>().is_err());
    }

    #[test]
    fn bitmap_levels() {
        let b = Bitmap {
            w: 16,
            h: 16,
            depth: 2,
            px: format!("5A{}", "A".repeat(86)),
        };
        let levels = b.levels();
        assert_eq!(levels.len(), 256);
        assert_eq!(&levels[..4], &[3, 2, 1, 0]);
    }
}
