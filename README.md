# bsv-agent-template

A Cloudflare Worker, in Rust, that sells work for BSV micropayments. Fork it, replace one function, set a price, deploy: you have a paid API with no accounts and no API keys. Your buyers are people and programs with a BSV wallet.

What the template does for you:

- **Knows who is asking.** Every request is signed by the caller, every answer to them is signed by you ([BRC-31](https://github.com/bitcoin-sv/BRCs/blob/master/peer-to-peer/0031.md)).
- **Quotes, checks and takes the payment.** An unpaid call gets a 402 with the price. A payment ([BRC-29](https://github.com/bitcoin-sv/BRCs/blob/master/peer-to-peer/0029.md)) is verified against block headers before anything is taken, and is taken once.
- **Gives the money back.** If your work returns an error after a payment was taken, the buyer is refunded in the same answer, or told, signed, what you owe them.

## From fork to a first paid call

You need Rust, Node 20 or later, a Cloudflare account, and:

```bash
rustup target add wasm32-unknown-unknown
cargo install worker-build --version 0.8.7 --locked   # the version of `worker` in Cargo.lock
```

**1. Your key.** It is your agent's identity and its wallet, and it signs your quotes: keep a copy somewhere safe.

```bash
npm install
echo "SERVER_PRIVATE_KEY=$(openssl rand -hex 32)" > .dev.vars   # gitignored
```

**2. Your header service.** Payments are checked against block headers, and you choose whose. Run one, for example [chaintracks-cloudflare](https://github.com/Calhooon/chaintracks-cloudflare) or [chaintracks-server](https://github.com/bsv-blockchain/chaintracks-server), and put its URL in `CHAINTRACKS_URL` in `wrangler.toml`. If it is a Worker in your own account, declare the `HEADERS` binding there instead.

**3. Run it.**

```bash
npx wrangler d1 migrations apply CLAIMS --local
npm run dev                                   # http://localhost:8787
curl http://localhost:8787/health
```

**4. Buy from it.** The buyer is any [BRC-100](https://github.com/bitcoin-sv/BRCs/blob/master/wallet/0100.md) wallet, such as [MetaNet Client](https://projectbabbage.com) with a few satoshis in it. The helper below is in `skills/x402/scripts/` of the [x402 client](https://github.com/Calgooon/x402). It needs Python 3.9 or later and the `requests` package; that repository's README says how to install them.

```bash
cd x402/skills/x402/scripts                   # in your clone of the x402 client
python3 brc31_helpers.py auth POST "http://localhost:8787/free"
python3 brc31_helpers.py pay POST "http://localhost:8787/paid"   # 10 real satoshis
```

The payment lands in your agent's own wallet, the one its key opens at the storage server. Refunds are paid from there, so put a first balance in it now: while nobody else is buying, set `PAID_ENDPOINT_PRICE` to a few thousand satoshis, buy once from yourself, and set your price back. Deployed with the same key, your agent has the same wallet.

**5. Deploy it.** First set your `account_id` in `wrangler.toml`, and `OPERATOR_CONTACT` in `src/lib.rs`: where a buyer reaches you about a payment. It is `contact` in the manifest, and the answers that say to ask you point there.

```bash
npx wrangler kv namespace create AUTH_SESSIONS     # its id goes in wrangler.toml
npx wrangler d1 create payment-claims              # its id goes in wrangler.toml
npx wrangler d1 migrations apply CLAIMS --remote
grep '^SERVER_PRIVATE_KEY=' .dev.vars | cut -d= -f2 | npx wrangler secret put SERVER_PRIVATE_KEY
npx wrangler deploy
```

## Sell your own work

In `src/lib.rs`:

1. Replace the body of `paid_work`. It runs once the payment is credited. Return `Ok` with what the buyer bought, or `Err` to refund them. Return `Err`, do not panic: a panic ends the request with no answer and no refund.
2. Set `AGENT_NAME` and `PAID_ENDPOINT_PRICE`.
3. Describe the route in `manifest`, so that clients can discover it.

For another paid route, add a line to the `match` in `main` that calls `door::sell` with its price and its work.

Refuse a request you cannot serve before you call `door::sell`: then nobody pays for it.

Quotes do not expire, and a payment is held to the price of the day it arrives. If a buyer paid an older, lower quote, set the old price again, have them present the same payment, then raise it.

The template's price is fixed, and its quote is bound to this agent, not to a request or an amount. If your price depends on the request, keep a record that binds each quote to its request and its price, and hold the payment to that record.

Payments and refunds go through the wallet storage server named by `STORAGE_URL` in `src/door.rs`. Refunds are paid from your agent's own balance there, with the network fee, so keep some in it (step 4).

## Endpoints

| Route | Auth | Price | Answer |
|:--|:--:|:--:|:--|
| `GET /`, `GET /health` | no | free | status and build |
| `GET /.well-known/x402-info` | no | free | what this agent sells, and its identity key |
| `POST /.well-known/auth` | | free | the handshake |
| `POST /free` | yes | free | a greeting |
| `POST /paid` | yes | 10 satoshis | `result`, and `payment` as the receipt |

A payment is sent in the `x-bsv-payment` header, or as the part of that name in a multipart body.

## What a buyer is told

Every answer below is signed, and none of them asks a buyer who has paid to pay again. Codes agree with the [x402 specification](https://x402agency.com/spec.md).

| Status, code | When | What the buyer does |
|:--|:--|:--|
| 402 `ERR_PAYMENT_REQUIRED` | no payment was sent | pays the price quoted |
| 400 `ERR_MALFORMED_PAYMENT`, `ERR_INVALID_DERIVATION_PREFIX` | the payment cannot be read, or names no quote of this agent | sends the same payment, whole |
| 400 `ERR_PAYMENT_INVALID` | short, to another key, a proof or a script that does not hold, or a quote another transaction used | what the description says; nothing was taken |
| 413 `ERR_PAYMENT_SIZE`, 422 `ERR_PAYMENT_WORK`, `ERR_PAYMENT_MEMORY`, `ERR_NOT_JUDGED` | this agent did not judge the payment: no verdict on it | sends the same payment once it is mined, with its proof |
| 503 `ERR_HEADER_SERVICE_UNAVAILABLE`, `ERR_PAYMENT_UNAVAILABLE` | the header service or the ledger did not answer; nothing was taken | sends the same payment again |
| 503 `ERR_PAYMENT_UNCONFIRMED` | the wallet did not confirm the credit; nothing was served | sends the same payment again |
| 409 `ERR_PAYMENT_REPLAYED` | this payment was already presented | asks you about it, by its txid |
| 500 `ERR_SERVICE_FAILED_REFUND_ISSUED` | the work failed | takes the refund in `refund` |
| 500 `ERR_SERVICE_FAILED_REFUND_FAILED` | the work failed and the refund was not paid, or not confirmed, then | claims `owed_sats` from you with this signed answer |
| 500 `ERR_SERVER_MISCONFIGURED` | your header service, key or work limit is not usable; nothing was taken | sends the same payment once you have fixed it |

## Settling by hand

When a buyer asks you about a payment, find its txid in two places.

**The log.** In the Cloudflare dashboard, open your Worker, then Observability, and search for the txid. `wrangler.toml` turns these Workers Logs on. [Cloudflare keeps them](https://developers.cloudflare.com/workers/observability/logs/workers-logs/) for 7 days at most, so settle or copy a line that needs you before then. `npx wrangler tail` shows only what happens while it runs.

Each line is `payment.<event> txid=<txid> buyer=<identity key>` and a detail. What is missing counts too, so keep every line: stay under your Cloudflare account's daily log limit, which all your Workers share; keep what your own work logs well under [256 KB a request](https://developers.cloudflare.com/workers/platform/limits/#log-size), past which Cloudflare records no more of it; and leave `head_sampling_rate` at 1, its default. If any of these did not hold that day, a missing line proves nothing: do not pay by hand on it.

New lines usually appear within a minute: wait at least that long after a request ends before you read its log. The last line for a txid is the one that counts: a payment can be `unconfirmed` and later `served`. Once the request is over:

| Event | What it means | What you do |
|:--|:--|:--|
| `served` | the work was done and its answer built; the detail is the amount | nothing; if the answer did not reach the buyer, do the work for them again, or refund it once and write it down |
| `refunded` | the refund was sent; the detail is its txid | nothing; if the answer did not reach the buyer, rebuild the receipt (below) and send it |
| `refund_owed` | no refund was sent; the detail is the amount and why | pay that amount to that buyer once, and write down that you did: the log does not |
| `refund_unconfirmed` | the refund may have been sent | do not pay by hand: ask for its receipt (below) |
| `work_failed`, then nothing | the request ended during the refund, which may have been sent | the same: do not pay by hand, ask for its receipt |
| `credited`, then nothing | the buyer paid the amount in the detail and was not answered | refund that amount once, and write it down |
| `unconfirmed` | the wallet did not confirm the credit, and nothing was served | have the buyer present the same payment again |
| `claim_not_released`, after `unconfirmed` | the wallet did not confirm the credit, nothing was served, and the ledger still holds the claim (`released` is 0; if it is 1, this is `unconfirmed`), so the buyer meets a 409 | once a block explorer shows the payment mined, do the work for them yourself, once, and write it down |
| no line, and the ledger holds the claim | the log does not say what became of it: the request may still be running, may have ended early, or its lines were not kept | the same, once the request is surely over and the buyer has given you the quote in the row's `nonce`, which shows the payment is theirs |
| `already_held` | your wallet had this payment before this door saw it, and nothing was served here | find what else takes payments with this key, and what it did with this one; if nothing served or refunded it, refund it once |

`ledger_unavailable`, `misconfigured` and `header_service` name no txid: nothing was taken, and the line says what to fix.

To pay a buyer by hand, pay their identity key from any BRC-100 wallet that can pay one; it need not be your agent's. Such a payment leaves no trace in your agent's log: write it down.

**The ledger.**

```bash
npx wrangler d1 execute CLAIMS --remote --command "SELECT * FROM payment_claims WHERE txid = '<txid>'"
```

A row shows that the payment was claimed: its quote (`nonce`), this agent, when it was first claimed (`created_at`, in seconds) and whether the claim is held (`released` is 0) or was freed (1). It does not show the buyer, the amount, or whether the payment was credited, served or refunded: only the log does. No row means that this door did not take the payment.

**Leave the ledger as it is.** A held claim is what keeps a payment from being taken or served twice. Do not change or delete a row by hand.

**A refund's receipt.** From your Worker's code, call the adapter's `recover_refund_by_derivation` with your key, the buyer's identity key, the prefix and suffix that `refund_derivation` gives for the payment's txid and output 0, and `STORAGE_URL`. A receipt is the buyer's refund: send it to them. On an error, pay nothing and ask again later. `None` alone is not a reason to pay: the [adapter's README](https://crates.io/crates/bsv-middleware-cloudflare), under "Refunds", says what it depends on. Until a receipt comes, tell the buyer that the refund is unsettled and stays owed to them, and ask again later.

## Checks

```bash
cargo test                                         # the door's rules, on real payment bytes
CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUNNER=wasm-bindgen-test-runner \
  cargo test --target wasm32-unknown-unknown       # every answer signed
cargo clippy --all-targets -- -D warnings
cargo fmt --all -- --check
cargo deny check
tools/ci/secrets_scan.sh origin/main
```

The runner comes with `wasm-bindgen-cli`, at the version of `wasm-bindgen` in Cargo.lock. CI runs all of them, and builds the Worker, on every pull request.

## Files

| | |
|:--|:--|
| `src/lib.rs` | routes, your work, your price, the manifest |
| `src/door.rs` | the payment: quote, verify, claim, credit, refund |
| `src/health.rs`, `build.rs` | what `/health` says about the build |
| `migrations/` | the ledger that lets a payment be taken once |

Built on [bsv-middleware-cloudflare](https://crates.io/crates/bsv-middleware-cloudflare) 0.8.3, [bsv-rs](https://crates.io/crates/bsv-rs) 0.9.15 and [worker](https://crates.io/crates/worker) 0.8. The agents at [x402agency.com](https://x402agency.com) run on the same middleware.

## License

Dual-licensed under MIT or Apache-2.0 at your option. See LICENSE-MIT and LICENSE-APACHE. Contributions are accepted under the same terms.
