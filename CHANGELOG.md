# Changelog

## A refund spends the payment's own output - 2026-12-27

- CHANGE OF BEHAVIOUR: a refund is one transaction whose only input is the payment's own output. It returns the payment less the network fee (23 satoshis), and the agent's other coins are never used for a refund. `owed_sats` is that same amount.
- A refund carries no storage charge, whatever `STORAGE_CHARGE_CAP` is set to. On a storage server that adds a charge to every spend, as the default one does, a refund cannot be sent and is owed: the door tells the buyer so, signed, and the operator settles it by hand. For refunds to be sent by themselves, use a storage server that adds no charge to a spend and lets a payment's output be named as an input, as `bsv-wallet-infra-cloudflare` does.
- `STORAGE_CHARGE_CAP` is read and checked as before: a value that is not a whole number of satoshis is a signed 500 before a price is quoted.
- A payment at or under the network fee is not refunded: the answer says so, with `owed_sats` 0, and the log has `payment.not_refundable`.
- The example price is 100 satoshis: a refund of it returns 77.
- The `payment.refunded` line is the refund's txid, the amount returned and the network fee. A refund's receipt is found by `recover_refund`; one sent before this version, by `recover_refund_by_derivation`.
- The log names a failure by its kind, in lines of at most 512 characters: never an error's own text or a storage server's answer. A buyer's answer says what did not hold in the door's own words, with the same status, code and fields.

Upgrading a fork: take the new `src/door.rs`, set `STORAGE_URL` in it to a storage server that sends such a refund, and set your price well above the network fee.

## 0.8.5 line - 2026-12-24

- Move to adapter 0.8.5 and core 0.5.4; bsv-rs 0.9.15 and the other locked dependencies are unchanged.
- CHANGE OF BEHAVIOUR: a storage server's own charge on a refund is paid only within `STORAGE_CHARGE_CAP`, a new variable in `wrangler.toml`: the most satoshis one refund may pay it. Absent or blank is no cap, as shipped: a refund the server adds a charge to is not sent, and the buyer is told, signed, that it is owed. A value that is not a whole number of satoshis is a signed 500 `ERR_SERVER_MISCONFIGURED`, before a price is quoted.
- A refund is signed when its outputs are the refund asked, change to a script the client derives itself, and one charge within the cap, and its network fee is within the adapter's bound. Any other action is aborted at the storage server and nothing is sent.
- The `payment.refunded` line says what left the wallet beside the refund: the network fee, the storage server's charge with its purpose, and the change. The `payment.refund_owed` line names the rule that an unsigned refund did not keep, and whether its action was aborted. What a buyer is told does not change.
- A refund, and the recovery of its receipt, read the storage server's answers once their signature verifies.
- From the adapter: a call to your header service ends within 10 seconds, after which the payment is not judged and nothing is taken; and a sign-in header or handshake past the adapter's size bounds is a 400 `ERR_AUTH_MALFORMED`.

Upgrading a fork: take the new `Cargo.toml`, `Cargo.lock` and `src/door.rs`, and add `STORAGE_CHARGE_CAP` to `[vars]` in your `wrangler.toml`. On the default storage server set it at or above what that server takes (the README's step 4), or refunds are owed and not sent.

Superseded by the entry above: a refund carries no storage charge, whatever the cap is set to.

## 0.8.4 line - 2026-12-24

- Move to adapter 0.8.4 and core 0.5.3; bsv-rs 0.9.15 and the other locked dependencies are unchanged.
- The payment check asks your header service for all the heights a payment's proofs give in one call, `POST /findHeaderHexForHeights`, each height once. A header service without that route answers it with 404 or 405 and is read one height at a time by `GET /findHeaderHexForHeight`, as before; if it answers anything else, the payment is not checked, nothing is taken, and the buyer is told to send the same payment again.

Upgrading a fork: take the new `Cargo.toml` and `Cargo.lock`. No source, migration or configuration changes.

## 0.8.3 line - 2026-12-24

- Move to adapter 0.8.3, core 0.5.2, bsv-rs 0.9.15 and build info 0.5.2 on worker 0.8.7.
- The paid route is one call, `door::sell`. A forker replaces one function, `paid_work`: its `Ok` is served, its `Err` refunds the buyer the verified amount in the signed answer. A refund that is not paid or not confirmed then is told, signed, with `owed_sats`.
- A payment past this service's work, memory or size bounds, or with a spend it cannot settle, is answered as not judged: 422 `ERR_PAYMENT_WORK`, `ERR_PAYMENT_MEMORY`, `ERR_NOT_JUDGED`, or 413 `ERR_PAYMENT_SIZE`. These were 400 `ERR_PAYMENT_INVALID`.
- A payment presented again is 409 `ERR_PAYMENT_REPLAYED` with its txid. A payment the wallet already held when the door first saw it is the same 409, and its claim is kept. Any other wallet answer that is not a credit is a retryable 503 `ERR_PAYMENT_UNCONFIRMED`. Neither serves anything. No refusal asks a payer for another payment.
- A quote is bound in the D1 ledger to the transaction that pays it, and no longer expires or needs a KV write.
- The header service can be a service binding, `HEADERS`; `CHAINTRACKS_URL` is used without one. A service that cannot take a payment says so before it quotes a price.
- The log says what became of each credited payment: `payment.served`, `payment.refunded`, `payment.refund_owed` (not sent) or `payment.refund_unconfirmed` (may have been sent). A payment whose quote another transaction already used is logged as `payment.quote_used`. `wrangler.toml` turns Workers Logs on, and the README has "Settling by hand".
- The manifest has a `contact`, from `OPERATOR_CONTACT`, and its `refundFormat` states how a refund's derivation follows from the payment.
- An `AGENT_NAME` that the ledger would refuse does not build.
- `ORIGINATOR` is gone: a quote is bound to the server key, not to a name.
- `/paid` answers its work under `result`. The `x-bsv-payment: body` form is gone: send the header or a multipart body.
- CI installs the `worker-build` and `wasm-bindgen-cli` versions that Cargo.lock names.

Upgrading a fork: run `npx wrangler d1 migrations apply CLAIMS --remote` (0002 adds two columns) before you deploy, add `[observability]` to your `wrangler.toml`, set `OPERATOR_CONTACT`, and add `PAID_MESSAGE` if you keep the example.

## 0.6.2 line - 2026-10-13

- Move to adapter 0.6.2, core 0.3.2 and one bsv-rs 0.6.0; keep other locked dependencies unchanged.
- Reject a non-canonical varint in a BEEF at payment verification, before the nonce claim and internalization. Return payer-side 400 ERR_PAYMENT_INVALID naming the reason; keep the quote for a corrected payment.
- Declare the Rust 1.88 floor required by bsv-rs 0.6.0 and published by both the adapter and core.

## 0.6.1 line - 2026-10-12

- Move to adapter 0.6.1, core 0.3.1 and one bsv-rs 0.5.0; keep other locked dependencies unchanged.
- Split authenticated multipart bodies and verify payment byte sources with the optional PAYMENT_WORK_LIMIT per-input budget. The example selects 1000000 script work units per input; unset means no bound.
- Keep the exhaustive verification error match and add BadWorkLimit as signed 500 ERR_SERVER_MISCONFIGURED. SDK invalid-byte and spend refusals are payer-side 400; missing mining context is server-side 503.
- Decode the multipart encoded_transaction accessor for internalization. A held nonce claim, including after a refunded storage failure, requires a fresh 402 quote.
- Add public /health build provenance with exact bsv-worker-build-info 0.1.0: lib_rev, tracked dirty state, hourly built_at and locked crate versions.
