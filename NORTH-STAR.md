# NORTH STAR: bsv-agent-template

## The sentence
For a developer with a service worth paying for: fork it, put the work in one handler and deploy a paid API that any standard BSV wallet can pay, where every payment taken ends in the work, a refund, or a signed statement of what is owed, and what it earns is theirs to take out.
This is the goal every change is measured against.

## Who it must never fail
- The payer: every answer of the paid route to a signed-in caller is signed, and no answer to a payment asks for another one.
- The payer whose answer was lost: a payment presented again is answered as that payment, and is taken once.
- The payer whose payment is past a limit of this service: told that it was not judged, and why, never that it is invalid.
- The caller looking for a price: the one in `/.well-known/x402-info` is the one the paid route charges.
- The one paid (the developer): the work is never done for a payment that was not checked and credited to their wallet.
- The API's author: replaces one function, `paid_work`, and returns an error when the work fails. The refund is already written for them.
- The operator: with no header service (the source of block headers) set, or with the placeholder that ships, the paid route quotes no price, takes nothing and says the fault is its own.
- The operator whose wallet pays a refund: the door signs only the refund it asked, the wallet's own change, and one charge of the storage server's within the cap the fork set (`STORAGE_CHARGE_CAP`); with no cap set, as shipped, a charge is refused. What left the wallet is in the log: the network fee, the charge and the change.
- The operator with a refund that failed: the log names the payment, the buyer, the amount and why, and the README's "Settling by hand" gives the steps.
- The operator, before a refund is due: the README says what the default storage server takes on each spend, how to set the cap for it and what to hold for a refund (step 4 of "From fork to a first paid call"), and that another storage server can be named ("Sell your own work").

## What it is held to
- BRC-103/104 sign-in (each side proves who it is; this repository's pages call it BRC-31), BRC-29 payments, and the HTTP 402 exchange of BRC-105.
- The reference: `auth-express-middleware` and `payment-express-middleware` in `bsv-blockchain/ts-stack`.
- The code that checks a payment comes from `bsv-middleware-cloudflare`, never from a copy here. Its shared vectors are `conformance/brc29-payment-vectors.json` in `Calhooon/bsv-middleware-cloudflare`.
- What a payment's scripts may do is judged through that middleware and the key library this repository builds on, `bsv-rs`, by the node's rules, written out in `Calhooon/bsv-script-lean`.
- What each answer of the paid route means and what the buyer does next is one table in the README, "What a buyer is told". Its codes agree with the specification at `x402agency.com/spec.md`.

## The tests
The hosted checks run all six on every pull request to main (`.github/workflows/ci.yml`). Tests 1 to 3 are in `src/door_tests.rs`, on real payment bytes with a stand-in header service, ledger and wallet: `cargo test`.
1. Nothing is taken for a payment that does not verify: `a_payment_that_does_not_verify_is_refused_before_anything_is_taken`. One past a limit is not called invalid: `a_payment_past_this_services_bounds_is_not_judged_and_never_called_invalid`. A service not set up answers its own fault: `a_service_that_is_not_set_up_answers_its_own_fault`.
2. Only a credit is served: `only_a_credit_serves_and_the_same_payment_is_served_once_it_is_credited`. A payment presented again is taken once: `a_payment_presented_again_is_answered_as_that_payment_and_taken_once`.
3. Work that fails refunds the whole payment, once: `work_that_fails_after_a_credit_refunds_the_whole_payment_once`. A refund that cannot be paid is told to the buyer with the amount, and logged: `a_refund_that_cannot_be_paid_is_told_and_owed`; the line of one that was not signed names the rule: `a_refund_that_was_not_signed_is_owed_and_its_line_names_the_rule`.
   Through the adapter's own client and a stand-in storage server, by `cargo test --target wasm32-unknown-unknown`: a storage server's charge is paid once within the cap, and the log says what left the wallet: `a_storage_charge_within_the_cap_is_paid_once_and_logged`; above the cap or with none set nothing is signed: `a_storage_charge_with_no_cap_or_above_it_is_not_signed_and_the_refund_is_owed`; a receipt whose answer was lost is found again: `a_refund_whose_answer_was_lost_is_recovered_by_its_derivation`.
4. A price, a refusal, the work, a refund and an amount owed each leave signed: `every_answer_of_the_paid_door_is_signed`, by `cargo test --target wasm32-unknown-unknown`.
5. The price shown is the price charged: `the_manifest_states_the_price_that_is_charged_and_who_charges_it` in `src/tests.rs`.
6. No secret of a known shape is in the tree or the change: `tools/ci/secrets_scan.sh`.

## What winning looks like, read from outside
- A running fork names the commit and the middleware version it was built from: `build` in `GET /health`, held to `Cargo.lock` by the test in `src/health.rs`.
- Felt by the author: fewer minutes from a clean clone to a first paid answer, counted by following the README.
- Felt by the author: fewer files changed to add a paid route, read from the change.
- Felt by the payer: less time that sign-in and payment add to the work itself.

## What it never does
- It never does the paid work before the payment is checked and credited.
- It never answers a payment by asking for another one.
- It never ships a real key, account or database of anyone's: `wrangler.toml` holds placeholders.
- It never keeps its own copy of the payment check.
- It never grows into a framework. It is one small service to read, copy and change.
