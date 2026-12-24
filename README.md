# bsv-agent-template

A Cloudflare Worker, in Rust, that sells work for BSV micropayments. Fork it, replace one function, set a price, deploy: you have a paid API with no accounts and no API keys. Your buyers are people and programs with a BSV wallet.

What the template does for you:

- **Knows who is asking.** Every request is signed by the caller, every answer to them is signed by you ([BRC-31](https://github.com/bitcoin-sv/BRCs/blob/master/peer-to-peer/0031.md)).
- **Quotes, checks and takes the payment.** An unpaid call gets a 402 with the price. A payment ([BRC-29](https://github.com/bitcoin-sv/BRCs/blob/master/peer-to-peer/0029.md)) is verified against block headers before anything is taken, and is taken once.
- **Gives the money back.** If your work fails after a payment was taken, the buyer is refunded in the same answer.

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

**4. Buy from it.** The buyer is any [BRC-100](https://github.com/bitcoin-sv/BRCs/blob/master/wallet/0100.md) wallet, such as [MetaNet Client](https://projectbabbage.com) with a few satoshis in it. With `brc31_helpers.py` from the [x402 client](https://github.com/Calgooon/x402):

```bash
python3 brc31_helpers.py auth POST "http://localhost:8787/free"
python3 brc31_helpers.py pay POST "http://localhost:8787/paid"   # 10 real satoshis
```

**5. Deploy it.**

```bash
npx wrangler kv namespace create AUTH_SESSIONS     # its id goes in wrangler.toml
npx wrangler d1 create payment-claims              # its id goes in wrangler.toml
npx wrangler d1 migrations apply CLAIMS --remote
grep '^SERVER_PRIVATE_KEY=' .dev.vars | cut -d= -f2 | npx wrangler secret put SERVER_PRIVATE_KEY
npx wrangler deploy
```

Set your `account_id` in `wrangler.toml` first.

## Sell your own work

In `src/lib.rs`:

1. Replace the body of `paid_work`. It runs once the payment is credited. Return `Ok` with what the buyer bought, or `Err` to refund them.
2. Set `AGENT_NAME` and `PAID_ENDPOINT_PRICE`.
3. Describe the route in `manifest`, so that clients can discover it.

For another paid route, add a line to the `match` in `main` that calls `door::sell` with its price and its work.

Refuse a request you cannot serve before you call `door::sell`: then nobody pays for it. Quotes do not expire, so raise a price only when no quote is waiting to be paid: a payment is held to the price of the day it arrives.

Payments and refunds go through the wallet storage server named by `STORAGE_URL` in `src/door.rs`. Refunds are paid from your agent's own balance there, with the network fee, so keep some in it.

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
| 500 `ERR_SERVICE_FAILED_REFUND_FAILED` | the work failed and the refund could not be paid then | claims `owed_sats` from you with this signed answer |
| 500 `ERR_SERVER_MISCONFIGURED` | your header service, key or work limit is not usable; nothing was taken | sends the same payment once you have fixed it |

When a buyer asks you about a payment, look for its txid in your Worker's log (`npx wrangler tail`, or Workers Logs if you turn them on). Each line begins with `payment.` and an event: `credited`, `unconfirmed`, `already_held`, `claim_not_released`, `work_failed`, `refunded` or `refund_owed`.

## Checks

```bash
cargo test                                         # the door's rules, on real payment bytes
cargo test --target wasm32-unknown-unknown         # every answer signed; needs wasm-bindgen-test-runner
cargo clippy --all-targets -- -D warnings
cargo fmt --all -- --check
cargo deny check
tools/ci/secrets_scan.sh origin/main
```

CI runs all of them, and builds the Worker, on every pull request.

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
