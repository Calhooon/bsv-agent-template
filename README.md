# bsv-agent-template

A Cloudflare Worker, in Rust, that sells work for BSV micropayments. Fork it, replace one function, set a price, deploy: you have a paid API with no accounts and no API keys. Your buyers are people and programs with a BSV wallet.

Who this is for, what it must never fail, and what holds it: [NORTH-STAR.md](NORTH-STAR.md).

What the template does for you:

- **Knows who is asking.** Every request is signed by the caller, every answer to them is signed by you ([BRC-31](https://github.com/bitcoin-sv/BRCs/blob/master/peer-to-peer/0031.md)).
- **Quotes, checks and takes the payment.** An unpaid call gets a 402 with the price. A payment ([BRC-29](https://github.com/bitcoin-sv/BRCs/blob/master/payments/0029.md)) is verified against block headers before anything is taken, and is taken once.
- **Gives the money back.** If your work returns an error after a payment was taken, the buyer is refunded in the same answer, or told, signed, what you owe them.

## From fork to a first paid call

Fork this repository and clone your fork with git: the build stamps the commit, so a copy without its `.git` folder does not build. You need Rust, Node 20 or later, a Cloudflare account, and:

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

Since adapter 0.8.4 the door asks it for all of a payment's block heights in one call, `POST /findHeaderHexForHeights`; a service without that route must answer the call with 404 or 405, and is then read one height at a time by `GET /findHeaderHexForHeight`. If it answers anything else, the payment is not checked: the buyer gets a 503 `ERR_HEADER_SERVICE_UNAVAILABLE`, nothing is taken, and they send the same payment again.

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

The payment lands in your agent's own wallet, the one its key opens at the storage server: by default the reference project's public one, named by `STORAGE_URL` in `src/door.rs`. Taking a payment costs nothing there. Each action that spends from your agent's wallet, today a refund, also pays that server a commission: 5,680 satoshis when this template was run there on 2026-12-24, an amount the server sets and may change. It is the second output of the refund's transaction, where anyone can check it.

Your agent pays that commission only under a cap you set, and as shipped none is set. On the default storage server a refund is then not sent: the buyer is told, signed, that it is owed, and your log says what the server asked. You have two ways on:

- Set `STORAGE_CHARGE_CAP` in `wrangler.toml`, in whole satoshis, at or above what the server takes: `"6000"` covers the 5,680 above. It is the most one refund may pay the server, and each refund then pays what the server asks within it.
- Or name a storage server you run in `STORAGE_URL` ([Sell your own work](#sell-your-own-work)). One that adds no charge needs no cap.

Refunds are paid from that wallet, so put a first balance in it now. For each refund you may owe at once, hold at least 7,300 satoshis and the amount refunded: 7,310 for one refund at the template's price of 10. A refund of 100 took 5,851 in all, from a wallet that held 7,300. A balance that only just covers a refund may be refused, and one in many small coins needs more: each coin spent adds to the network fee. Keep only a working balance in the agent's wallet: enough for the refunds you may owe. While nobody else is buying, set `PAID_ENDPOINT_PRICE` to that sum or more, buy once from yourself with a wallet that holds it, and set your price back. Deployed with the same key, your agent has the same wallet.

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
2. Set `AGENT_NAME` and `PAID_ENDPOINT_PRICE`. The template's 10 satoshis is a demonstration price: a coin that small costs more to spend than it holds, and each refund costs you the storage server's commission, up to the cap you set (step 4). Price your work, and choose your storage server, so that what you take is worth moving and covers the refunds you expect.
3. Describe the route in `manifest`, so that clients can discover it.

For another paid route, add a line to the `match` in `main` that calls `door::sell` with its price and its work.

Refuse a request you cannot serve before you call `door::sell`: then nobody pays for it.

Quotes do not expire, and a payment is held to the price of the day it arrives. If a buyer paid an older, lower quote, set the old price again, have them present the same payment, then raise it.

The template's price is fixed, and its quote is bound to this agent, not to a request or an amount. If your price depends on the request, keep a record that binds each quote to its request and its price, and hold the payment to that record.

Payments and refunds go through the wallet storage server named by `STORAGE_URL` in `src/door.rs`. Refunds are paid from your agent's own balance there, with the network fee and, within `STORAGE_CHARGE_CAP`, the server's commission, so keep enough in it (step 4). For a refund the door signs only the refund itself, your wallet's own change, and one charge of the server's within that cap, with the network fee bounded; anything else is not signed, and the refund is owed. `STORAGE_URL` can name any wallet storage server that speaks the same protocol: one you run or one you trust. One you can run yourself is [bsv-wallet-infra-cloudflare](https://github.com/Calhooon/bsv-wallet-infra-cloudflare), open source under MIT: a Cloudflare Worker with a D1 database, R2 storage and a KV namespace, its migrations in the repository. What a server takes for itself is its own rule, and on one you run that rule is yours: look before you rely on another's.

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
| 500 `ERR_SERVER_MISCONFIGURED` | your header service, key, work limit or storage charge cap is not usable; nothing was taken | sends the same payment once you have fixed it |

## Settling by hand

When a buyer asks you about a payment, look first at what they gave you: a txid is 64 hex characters, an identity key 66, and a quote (the payment's derivation prefix) is 64 letters, digits, `+` and `/`. If it is anything else, stop. Then find the payment in two places, the log and the ledger, and follow the steps.

**The log.** In the Cloudflare dashboard, open your Worker, then Observability, and search for the txid. `wrangler.toml` turns these Workers Logs on. [Cloudflare keeps them](https://developers.cloudflare.com/workers/observability/logs/workers-logs/) for 7 days at most, so settle or copy a line that needs you before then. `npx wrangler tail` shows only what happens while it runs.

Each line is `payment.<event> txid=<txid> buyer=<identity key>` and a detail:

| Event | What it means |
|:--|:--|
| `credited` | your wallet took the payment; the detail is the amount |
| `served` | the work was done and its answer built; the detail is the amount |
| `work_failed` | the work returned an error, and the refund starts next; the detail is the error |
| `refunded` | the refund was sent; the detail is its txid and what else left your wallet: `fee` (the network fee), `storage_charge` (the storage server's charge and its stated purpose, or 0), and `change` and `change_outputs`, the satoshis that came back and in how many outputs. For a refund found again after the answer to its sending was lost, the charge and the change are one sum, `storage_charge_and_change` |
| `refund_owed` | no refund was sent; the detail is the amount owed and why. Where the door did not sign what the storage server built, that is the rule it broke: for a charge, its satoshis, its purpose, and your cap or `no cap is set` |
| `refund_unconfirmed` | the refund may have been sent; the detail is the amount and why |
| `unconfirmed` | the wallet did not confirm the credit, and nothing was served; the detail is why |
| `claim_not_released` | after `unconfirmed`: the ledger did not confirm that it freed the claim |
| `already_held` | your wallet had this payment before this door saw it, and nothing was served here |
| `quote_used` | this payment pays you, but another transaction already used its quote; nothing was taken; the detail is the amount and the quote |

`ledger_unavailable`, `misconfigured` and `header_service` name no txid: the line says what to fix.

What is missing counts too, so keep every line: stay under your Cloudflare account's daily log limit, which all your Workers share; keep what your own work logs well under [256 KB a request](https://developers.cloudflare.com/workers/platform/limits/#log-size), past which Cloudflare records no more of it; and leave `head_sampling_rate` at 1, its default. Even so, a missing line proves nothing: steps 5 and 7 below do not rest on one.

**The ledger.**

```bash
npx wrangler d1 execute CLAIMS --remote --command "SELECT * FROM payment_claims WHERE txid = '<txid>'"
```

A row shows that the payment was claimed: its quote (`nonce`), this agent, when it was first claimed (`created_at`, in seconds) and whether the claim is held (`released` is 0) or was freed (1). It does not show the buyer, the amount, or whether the payment was credited, served or refunded: only the log does. No row means that this door did not take the payment. If the payment was refused as short because you raised the price, see [Sell your own work](#sell-your-own-work). If the buyer was told that another transaction used its quote, step 6 is theirs.

A row from before migration 0002 has no txid. Look for it by its quote, with `WHERE nonce = '<quote>'`. It does not show which payment used its quote, so no step below is for it. The template's version of that time normally answered or refunded what it took, it logged nothing, and a refund it sent has no receipt to be found as below. If you are satisfied that a buyer got neither, do the work for them yourself, once for that quote, and write the quote down. Do not pay by hand.

**Leave the ledger as it is.** A held claim is what keeps a payment from being taken or served twice. Do not change or delete a row by hand.

**The steps.** Wait until the request is surely over, and a minute more for its lines to appear. Check that you have not settled this payment already: the log does not show what you did by hand. Then take all of the payment's lines and its row, and do the first step that fits. `served`, `refunded`, `refund_owed` and `already_held` are final: a payment has at most one of them, and it counts wherever it stands among the lines.

**Before you pay or do work by hand, in any step, see the payment mined on a block explorer.** Until then the buyer's coins have not moved: wait. If it is never mined, nothing is owed.

1. **There is a `served` line.** The buyer was answered. If the answer did not reach them, do the work for them again, once, and write it down.
2. **There is a `refunded` line.** If the buyer does not have the refund, ask for its receipt (below) and send it. On an error, ask again later. If there is none, or there is still an error a day after you first asked, do the work for the buyer yourself, once, and write it down. Do not pay by hand: the refund may still be on its way.
3. **There is a `refund_owed` line.** The door sent no refund and will not send one. The line says why. On the default storage server the likely causes are a charge above `STORAGE_CHARGE_CAP` or with no cap set, and a wallet that held less than the refund, the commission and the network fee; [step 4 of the first paid call](#from-fork-to-a-first-paid-call) settles both for the refunds to come, not for this one. If the line says that the action was not aborted, the coins it would have spent may stay held until the storage server releases them. Once the payment is mined, pay the amount the detail begins with to that buyer once, by hand, and write it down. This is the only step that pays by hand for a payment this door took.
4. **There is an `already_held` line.** Find what else takes payments with this key, and what it did with this one. Only if nothing served or refunded it, and once it is mined, refund the amount of its first output once, by hand, and write it down.
5. **The ledger's `released` is 1, whether or not a line was kept.** The wallet did not confirm the credit, nothing was served, and the door freed the claim. Have the buyer present the same payment again. If it is then refused as short because you raised the price, see [Sell your own work](#sell-your-own-work). If it ends here again, the detail of `unconfirmed` says what to fix; then, once a block explorer shows the payment mined, have them present it again. If it still ends here a day after the payment was mined, do the work for the buyer yourself, once, and write it down. Do not pay by hand: the door can still take this payment.
6. **There is a `quote_used` line, or there is no row for this txid and the buyer was told that its quote was already used by another transaction.** The door took nothing for this payment and will not take it later.
   - If there is no `quote_used` line, have the buyer present the same payment again: the door checks it, takes nothing, and writes the line. Without that line, this is not the step.
   - Run the query above with `WHERE nonce = '<quote>'`, the quote in that line. The row's `txid` is the other transaction. Look it up in the log.
   - Wait until a block explorer shows this payment mined, and a day more. If the other transaction is still not mined, ask for the receipt of its refund too (below), unless it was `served` or `refunded`. If it was `served` or `refunded` to this same buyer, or there is a receipt, which you send them, nothing is owed: this payment is the one that pays for it. If asking is still an error after another day, take it that there is none.
   - Otherwise do the work for the buyer in that line yourself, once, and write it down. Do not pay by hand on it.
7. **Everything else with a row for this txid, whatever the log shows or does not show.** Do not pay by hand: a refund may still be on its way.
   - If there is no line, ask the buyer for the quote, and compare it with the row's `nonce`; do not send them yours. A match shows the payment is theirs. Ask for their identity key too: the receipt call below needs it.
   - Ask for a refund's receipt (below). If there is one, send it. On an error, ask again later.
   - If there is none, or there is still an error a day after you first asked, do the work for the buyer yourself, once, and write it down. That moves no money, and the door will not serve or refund this payment again: its claim is held.

To pay a buyer by hand, ask them, through the contact they used, for the quote, and compare it with the row's `nonce`; do not send them yours. A match shows the payment is theirs. Ask for a BSV address too. Pay the amount to that address once, from any wallet; it need not be your agent's, and a wallet that does not use the default storage server pays it no commission. Such a payment leaves no trace in your agent's log: write it down.

**A refund's receipt.** From your Worker's code, call the adapter's `recover_refund_by_derivation` with your key, the buyer's identity key, the prefix and suffix that `refund_derivation` gives for the payment's txid and output 0, and `STORAGE_URL`. A receipt is the buyer's refund: send it to them. On an error, pay nothing and ask again later; steps 2 and 7 say when to stop asking. `None` is not a reason to pay: the [adapter's README](https://crates.io/crates/bsv-middleware-cloudflare), under "Refunds", says what it depends on. Until you have sent a receipt or done the work, tell the buyer that the payment is unsettled and that you still owe them.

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

Your own settings in `wrangler.toml` keep these green. One test, `the_template_ships_with_a_placeholder_header_service_and_no_storage_charge_cap`, holds the file as the template ships it, so it is expected to fail once you set your own values: `cargo test` lists it as ignored, and only this repository's CI runs it (`cargo test -- --ignored`).

## Files

| | |
|:--|:--|
| `src/lib.rs` | routes, your work, your price, the manifest |
| `src/door.rs` | the payment: quote, verify, claim, credit, refund |
| `src/health.rs`, `build.rs` | what `/health` says about the build |
| `migrations/` | the ledger that lets a payment be taken once |

Built on [bsv-middleware-cloudflare](https://crates.io/crates/bsv-middleware-cloudflare) 0.8.5, [bsv-rs](https://crates.io/crates/bsv-rs) 0.9.15 and [worker](https://crates.io/crates/worker) 0.8. The agents at [x402agency.com](https://x402agency.com) run on the same middleware.

## License

Dual-licensed under MIT or Apache-2.0 at your option. See LICENSE-MIT and LICENSE-APACHE. Contributions are accepted under the same terms.
