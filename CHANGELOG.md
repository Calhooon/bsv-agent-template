# Changelog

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
