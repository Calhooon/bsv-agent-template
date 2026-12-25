# bsv-agent-template

A public template: a Rust Cloudflare Worker that sells work for BSV micropayments, for a newcomer to fork. It wins when a stranger goes from fork to a first paid call on their own Worker without asking anyone, and no buyer of theirs loses a satoshi. README.md is the forker's guide; do not repeat it here.

## Layout

- `src/lib.rs`: routes, `paid_work` (the one function a forker replaces), price, manifest. Handlers return an `Answer`; `sign` in `main` is the only place a response to an authenticated caller is built.
- `src/door.rs`: the paid door, `door::sell`. `src/door_tests.rs`: its rules, on real payment bytes with a fake header service, ledger and wallet.
- `src/health.rs`, `build.rs`: build provenance for `/health`.
- `migrations/`: the D1 ledger (`CLAIMS`). Applied files are never edited; add a new one.

## The door's rules

1. An unpaid call is a 402 with the exact price. Header service, work limit, storage charge cap and ledger binding are resolved before a price is quoted.
2. A payment is verified before anything is claimed or taken. `refusal` names every `PaymentVerifyError` variant, with the adapter's status and code (`response_class`).
3. A bound of this service (work, memory, size) or a spend it cannot settle is not judged: 422 or 413, never 400.
4. A payment is taken once: the adapter's prefix claim in D1. A ledger that cannot be read is a retryable 503.
5. Only a credit serves. A payment the wallet already held when this door first saw it is a 409 and its claim is kept. Any other answer that is not a credit releases this attempt's claim and asks for the same payment again.
6. Work that fails after a credit refunds the verified amount, once; the claim of a credited payment is never released. For a refund the door signs only what it asked, the wallet's own change and one storage server's charge within `STORAGE_CHARGE_CAP`; with no cap set, a charge is refused and the refund is owed. A refund that was not sent is told, signed, and logged as `refund_owed`; one that may have been sent is logged as `refund_unconfirmed`, never as owed.
7. No answer asks a payer who has paid for another payment.
8. What became of a credited payment can be read from the log: `served`, `refunded`, `refund_owed` or `refund_unconfirmed`; and what left the wallet beside a refund, or the rule that kept it from being signed. The README's "Settling by hand" is one ordered procedure: its last step is safe for every state not named before it, and every step ends.

Each rule has a test in `src/door_tests.rs`. A change to a rule changes its test, the README's table and CHANGELOG.md.

## Working here

```bash
cargo test
cargo clippy --all-targets -- -D warnings
cargo clippy --all-targets --target wasm32-unknown-unknown -- -D warnings
cargo test --target wasm32-unknown-unknown   # CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUNNER=wasm-bindgen-test-runner
cargo deny check
npm run build                                # worker-build, the version of `worker` in Cargo.lock
```

- The adapter's README is the authority on its API and on what a door answers.
- `bsv-rs` is pinned exactly; it, the adapter and `worker` move together.
- Public repository: placeholders only in `wrangler.toml`, reserved names (`headers.example`) in tests, no key, id or address of anyone's.
- `/paid` on a running Worker spends real satoshis and its credits and refunds go through mainnet storage.
