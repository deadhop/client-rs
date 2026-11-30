// Generates vectors.json from @deadhop/client's own schemas, so the Rust, Go
// and Python clients are tested against exactly what the JS client accepts.
// Usage, from a deadhop/js checkout where packages/client is built (npm ci; npm run build -w packages/client):
//   node gen-vectors.mjs <deadhop/js>/packages/client/dist > vectors.json
import { pathToFileURL } from 'node:url';
import { createRequire } from 'node:module';
const dist = process.argv[2];
const s = await import(pathToFileURL(`${dist}/schemas.js`).href);
const api = await import(pathToFileURL(`${dist}/api.js`).href);
const pow = await import(pathToFileURL(`${dist}/pow.js`).href);
const require = createRequire(pathToFileURL(`${dist}/`).href);
const nip19m = await import(pathToFileURL(require.resolve('nostr-tools/nip19')).href); const nip19 = nip19m.npubEncode ? nip19m : (nip19m.default ?? nip19m.nip19);

const PUBKEY = '79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798';
const ADDRESS = 'bcrt1qw508d6qejxtdg4y5r3zarvary0c5xw7kygt080';
const invoice = (over = {}) => ({
  id: '0123456789abcdef0123456789abcdef', address: ADDRESS, amount_sat: 50000, memo: 'table 4',
  status: 'pending', received_sat: 0, confirmed_sat: 0, created_at: 1700000000, expires_at: 1700003600,
  settled_at: null, bip21: `bitcoin:${ADDRESS}?amount=0.00050000`, confirmations_required: 1, ...over,
});
const info = (over = {}) => ({
  name: 'deadhop', version: '0.1.0', network: 'regtest', public_invoicing: true, pow_bits: 4,
  pow_window_secs: 600, min_confirmations: 1, default_expiry_secs: 3600, max_expiry_secs: 86400,
  min_amount_sat: 1000, max_amount_sat: 100000000, is_admin: false, ...over,
});
const without = (o, k) => { const c = { ...o }; delete c[k]; return c; };
const big = 2_100_000_000_000_000;

const invoiceCases = {
  'valid': invoice(),
  'detected': invoice({ status: 'detected', received_sat: 50000 }),
  'confirmed, settled': invoice({ status: 'confirmed', received_sat: 50000, confirmed_sat: 50000, settled_at: 1700000600 }),
  'mainnet address': invoice({ address: 'bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4', bip21: 'bitcoin:bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4?amount=0.00050000' }),
  'whole bitcoins': invoice({ amount_sat: 150000000, bip21: `bitcoin:${ADDRESS}?amount=1.50000000` }),
  'max money': invoice({ amount_sat: big, bip21: `bitcoin:${ADDRESS}?amount=21000000.00000000` }),
  'over max money': invoice({ amount_sat: big + 1, bip21: `bitcoin:${ADDRESS}?amount=21000000.00000001` }),
  'memo of 200 emoji': invoice({ memo: '😀'.repeat(200) }),
  'memo of 201 characters': invoice({ memo: 'x'.repeat(201) }),
  'empty memo': invoice({ memo: '' }),
  'unknown field': { ...invoice(), evil: true },
  'missing field': without(invoice(), 'bip21'),
  'uppercase id': invoice({ id: '0123456789ABCDEF0123456789ABCDEF' }),
  'short id': invoice({ id: '0123' }),
  'legacy address': invoice({ address: '1BoatSLRHtKNngkdXEeobR76b6g8jsQxSA', bip21: 'bitcoin:1BoatSLRHtKNngkdXEeobR76b6g8jsQxSA?amount=0.00050000' }),
  'address with a query': invoice({ address: `${ADDRESS}?x=1` }),
  'bip21 for another address': invoice({ bip21: 'bitcoin:bcrt1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq?amount=0.00050000' }),
  'bip21 for another amount': invoice({ bip21: `bitcoin:${ADDRESS}?amount=0.00050001` }),
  'bip21 with a label': invoice({ bip21: `bitcoin:${ADDRESS}?amount=0.00050000&label=x` }),
  'unknown status': invoice({ status: 'paid' }),
  'negative amount': invoice({ amount_sat: -1 }),
  'fractional amount': invoice({ amount_sat: 1.5 }),
  'amount as a string': invoice({ amount_sat: '50000' }),
  'zero confirmations required': invoice({ confirmations_required: 0 }),
  '145 confirmations required': invoice({ confirmations_required: 145 }),
  'settled_at as a string': invoice({ settled_at: 'now' }),
  'not an object': [invoice()],
  'null': null,
};
const infoCases = {
  'valid': info(),
  'operator': info({ is_admin: true, pow_bits: 0 }),
  'mainnet': info({ network: 'bitcoin' }),
  'testnet4': info({ network: 'testnet4' }),
  'unknown network': info({ network: 'liquid' }),
  'unknown field': { ...info(), extra: 1 },
  'missing field': without(info(), 'is_admin'),
  'pow_bits 64': info({ pow_bits: 64 }),
  'pow_bits 65': info({ pow_bits: 65 }),
  'pow window 0': info({ pow_window_secs: 0 }),
  'default expiry 59': info({ default_expiry_secs: 59 }),
  'name of 101 characters': info({ name: 'n'.repeat(101) }),
  'version of 41 characters': info({ version: 'v'.repeat(41) }),
  'min confirmations 0': info({ min_confirmations: 0 }),
};
const npub = nip19.npubEncode(PUBKEY);
const nprofile = nip19.nprofileEncode({ pubkey: PUBKEY, relays: ['wss://relay.example.com'] });
const configCases = {
  'hex key': { serverPubkey: PUBKEY, relays: ['wss://relay.example.com'] },
  'uppercase hex key': { serverPubkey: PUBKEY.toUpperCase(), relays: ['wss://relay.example.com'] },
  'npub': { serverPubkey: npub, relays: ['wss://relay.example.com'] },
  'nostr: npub': { serverPubkey: `nostr:${npub}`, relays: ['ws://127.0.0.1:7777'] },
  'nprofile': { serverPubkey: nprofile, relays: ['wss://relay.example.com'] },
  'padded key': { serverPubkey: `  ${PUBKEY} `, relays: ['wss://relay.example.com'] },
  'nsec instead of a key': { serverPubkey: nip19.nsecEncode(new Uint8Array(32).fill(1)), relays: ['wss://relay.example.com'] },
  'short hex key': { serverPubkey: PUBKEY.slice(2), relays: ['wss://relay.example.com'] },
  'no relays': { serverPubkey: PUBKEY, relays: [] },
  'nine relays': { serverPubkey: PUBKEY, relays: Array.from({ length: 9 }, (_, i) => `wss://r${i}.example.com`) },
  'eight relays': { serverPubkey: PUBKEY, relays: Array.from({ length: 8 }, (_, i) => `wss://r${i}.example.com`) },
  'https relay': { serverPubkey: PUBKEY, relays: ['https://relay.example.com'] },
  'relay with a space': { serverPubkey: PUBKEY, relays: ['wss://relay.example .com'] },
  'bare ws scheme': { serverPubkey: PUBKEY, relays: ['wss://'] },
};
const errorCases = [
  { code: -32001, message: 'MCP error -32001: secret detail', data: { code: 'unauthorized' } },
  { code: -32602, message: "invalid parameters: relay 'ws://x.example' must use wss:// on mainnet", data: { code: 'invalid_params' } },
  { code: -32602, message: 'MCP error -32602: invalid parameters: ', data: { code: 'invalid_params' } },
  { code: -32602, data: { code: 'invalid_params' } },
  { code: -32602, message: 'x'.repeat(500), data: { code: 'invalid_params' } },
  { code: -32004, message: 'not found', data: { code: 'not_found' } },
  { code: -32005, message: 'pow', data: { code: 'pow_rejected' } },
  { code: -32006, message: 'slow down', data: { code: 'rate_limited' } },
  { code: -32007, message: 'busy', data: { code: 'capacity' } },
  { code: -32008, message: 'paused', data: { code: 'paused' } },
  { code: -32603, message: 'boom', data: { code: 'internal' } },
  { code: -32000, message: 'odd', data: { code: 'made_up' } },
  { code: -32000, message: 'odd', data: { code: 7 } },
  { code: -32601, message: 'Method not found' },
];

const out = {
  about: 'Generated by gen-vectors.mjs from @deadhop/client (deadhop/js). Every deadhop client must agree with these outcomes.',
  config: Object.entries(configCases).map(([name, input]) => {
    try { return { name, input, ok: true, serverPubkey: s.parseConfig(input).serverPubkey }; }
    catch { return { name, input, ok: false }; }
  }),
  invoice: Object.entries(invoiceCases).map(([name, value]) => ({ name, value, ok: s.InvoiceSchema.safeParse(value).success })),
  info: Object.entries(infoCases).map(([name, value]) => ({ name, value, ok: s.InfoSchema.safeParse(value).success })),
  errors: errorCases.map((error) => { const e = api.toApiError(error); return { error, code: e.code, message: e.message }; }),
  error_messages: Object.fromEntries(['invalid_params','unauthorized','not_found','pow_rejected','rate_limited','capacity','paused','internal','bad_response','pow_failed','timeout','network'].map((c) => [c, new api.ApiError(c).message])),
  leading_zero_bits: ['ffff', '0fff', '00ff', '000f', '0000', '7fff', '3fff', '1fff', '0800', '0001'].map((hex) => ({ hex: hex.padEnd(64, 'f'), bits: pow.leadingZeroBits(hex.padEnd(64, 'f')) })),
};
console.log(JSON.stringify(out, null, 2));
