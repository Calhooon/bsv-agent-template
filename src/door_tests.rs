//! The door's rules, each held against real payment bytes: the adapter's
//! verifier runs, and the header service, the ledger and the wallet are fakes.

use super::*;
use bsv_middleware_cloudflare::{
    core::{store::MemoryStore, MerkleRoot, ServiceError},
    expected_brc29_locking_script,
    refund::{RefusedAction, RefusedRule},
    ErrorAnswer, UrlHeaderService,
};
use bsv_sdk::primitives::{sha256, sha256d, to_base64};
use bsv_sdk::script::{LockingScript, UnlockingScript};
use bsv_sdk::transaction::{
    Beef, MerklePath, MerklePathLeaf, Transaction, TransactionInput, TransactionOutput, ATOMIC_BEEF,
};
use std::cell::{Cell, RefCell};

thread_local! {
    /// What the door logged in this test.
    pub(super) static LOGGED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// The events logged for one payment, each with its detail, in order. Every line
/// names the buyer.
fn lines(shop: &Shop, payment: &Payment) -> Vec<(String, String)> {
    let named = format!(" txid={} buyer={} ", payment.txid(), shop.buyer);
    let split = |line: &String| {
        let (event, detail) = line.split_once(&named)?;
        Some((event.to_string(), detail.to_string()))
    };
    LOGGED.with_borrow(|lines| lines.iter().filter_map(split).collect())
}

fn events(shop: &Shop, payment: &Payment) -> Vec<String> {
    let lines = lines(shop, payment).into_iter();
    lines.map(|(event, _)| event).collect()
}

const PRICE: u64 = 100;
/// Between the Genesis and Chronicle upgrades.
const PROVEN_AT: u32 = 900_000;
const OP_TRUE: &[u8] = &[0x51];
const OP_FALSE: &[u8] = &[0x00];
/// `OP_2 OP_2MUL OP_4 OP_EQUAL`: passes only for a coin made after Chronicle.
const NEWER_ONLY: &[u8] = &[0x52, 0x8d, 0x54, 0x87];

fn key(n: u8) -> PrivateKey {
    PrivateKey::from_hex(&format!("{n:064x}")).unwrap()
}

/// Every proof's root is `root`; an outage while `down`.
struct Headers {
    root: String,
    down: Cell<bool>,
}

impl HeaderService for Headers {
    async fn merkle_root(&self, _height: u32) -> Result<Option<MerkleRoot>, ServiceError> {
        if self.down.get() {
            return Err(ServiceError::new("connection refused"));
        }
        Ok(Some(MerkleRoot::new(self.root.clone())))
    }
}

/// Answers `says` to each take, and counts what it is asked.
struct FakeWallet {
    says: RefCell<Result<Value, Value>>,
    refund_fails: RefCell<Option<RefundError>>,
    takes: Cell<u32>,
    refunds: RefCell<Vec<u64>>,
}

impl Wallet for FakeWallet {
    async fn take(&self, _buyer: &str, _payment: Payment) -> Result<Value, StorageCallError> {
        self.takes.set(self.takes.get() + 1);
        self.says.borrow().clone().map_err(|error| match error {
            Value::Null => {
                StorageCallError::NoAnswer(AuthCloudflareError::TransportError("dropped".into()))
            }
            error => StorageCallError::Answered(Box::new(ErrorAnswer::from_error_object(error))),
        })
    }

    async fn refund(&self, _buyer: &str, paid: &VerifiedPayment) -> Result<Refunded, RefundError> {
        self.refunds.borrow_mut().push(paid.satoshis);
        match self.refund_fails.take() {
            Some(err) => Err(err),
            None => {
                let receipt = RefundInfo {
                    transaction: "refund-beef".into(),
                    derivation_prefix: "refund-prefix".into(),
                    derivation_suffix: "refund-suffix".into(),
                    sender_identity_key: "server".into(),
                    satoshis: paid.satoshis,
                    txid: "refund-txid".into(),
                };
                Ok((receipt, None))
            }
        }
    }
}

struct Shop {
    key: String,
    buyer: String,
    work_limit: Option<u64>,
    headers: Headers,
    claims: MemoryStore,
    wallet: FakeWallet,
    worked: Cell<u32>,
}

impl Shop {
    /// A shop whose header service knows the block that made `coin`.
    fn new(coin: &Transaction) -> Self {
        Self {
            key: key(1).to_hex(),
            buyer: key(2).public_key().to_hex(),
            work_limit: None,
            headers: Headers {
                root: coin.txid().to_string(),
                down: Cell::new(false),
            },
            claims: MemoryStore::new(),
            wallet: FakeWallet {
                says: RefCell::new(Ok(json!({"accepted": true}))),
                refund_fails: RefCell::new(None),
                takes: Cell::new(0),
                refunds: RefCell::new(Vec::new()),
            },
            worked: Cell::new(0),
        }
    }

    async fn sell(&self, payment: Option<Payment>, work: Result<Value, String>) -> Answer {
        let door = Door {
            key: &self.key,
            buyer: &self.buyer,
            price: PRICE,
            work_limit: self.work_limit,
            headers: &self.headers,
            claims: Claims(&self.claims),
            wallet: &self.wallet,
        };
        door.sell(payment, || async {
            self.worked.set(self.worked.get() + 1);
            work
        })
        .await
    }

    async fn pay(&self, payment: &Payment) -> Answer {
        self.sell(Some(payment.again()), Ok(json!("the work")))
            .await
    }

    async fn quote(&self) -> String {
        let answer = self.sell(None, Ok(Value::Null)).await;
        header(&answer, payment_headers::DERIVATION_PREFIX)
    }

    /// The script a buyer pays under `prefix`.
    fn script(&self, prefix: &str) -> Vec<u8> {
        let hex = expected_brc29_locking_script(&self.key, &self.buyer, prefix, "c3VmZml4");
        LockingScript::from_hex(&hex.unwrap()).unwrap().to_binary()
    }

    /// `chain[0]` proven, each next one spending the one before, then a
    /// transaction paying `satoshis` to this shop under a fresh quote.
    async fn payment(&self, chain: &[&Transaction], satoshis: u64) -> Payment {
        let prefix = self.quote().await;
        let subject = spend(chain[chain.len() - 1], satoshis, &self.script(&prefix));
        paying(prefix, chain, &subject)
    }

    fn wallet_says(&self, says: Result<Value, Value>) {
        *self.wallet.says.borrow_mut() = says;
    }

    fn untouched(&self) -> bool {
        self.claims.is_empty() && self.wallet.takes.get() == 0 && self.worked.get() == 0
    }
}

impl Wallet for &FakeWallet {
    async fn take(&self, buyer: &str, payment: Payment) -> Result<Value, StorageCallError> {
        (**self).take(buyer, payment).await
    }
    async fn refund(&self, buyer: &str, paid: &VerifiedPayment) -> Result<Refunded, RefundError> {
        (**self).refund(buyer, paid).await
    }
}

/// The adapter's in-memory ledger, borrowed.
struct Claims<'a>(&'a MemoryStore);

type Stored<T> = Result<T, bsv_middleware_cloudflare::core::StoreError>;

#[allow(deprecated)]
impl PaymentPrefixStore for Claims<'_> {
    async fn claim_prefix(&self, prefix: &str, txid: &str, agent: &str) -> Stored<PrefixClaim> {
        self.0.claim_prefix(prefix, txid, agent).await
    }
    async fn release_prefix(&self, prefix: &str, txid: &str) -> Stored<()> {
        self.0.release_prefix(prefix, txid).await
    }
}

impl Payment {
    fn again(&self) -> Self {
        Self {
            prefix: self.prefix.clone(),
            suffix: self.suffix.clone(),
            transaction: self.transaction.clone(),
        }
    }

    fn txid(&self) -> String {
        let mut id = self.transaction[4..36].to_vec();
        id.reverse();
        id.iter().map(|byte| format!("{byte:02x}")).collect()
    }
}

/// A transaction over a coin from outside the payment, its output 0 locked by
/// `lock`.
fn coin(lock: &[u8]) -> Transaction {
    let outside = bsv_sdk::Txid::from_hex(&"11".repeat(32)).unwrap();
    transaction(TransactionInput::new(outside, 0), 10_000, lock)
}

/// Spends output 0 of `parent` with an empty unlocking script.
fn spend(parent: &Transaction, satoshis: u64, lock: &[u8]) -> Transaction {
    transaction(TransactionInput::new(parent.txid(), 0), satoshis, lock)
}

fn transaction(mut input: TransactionInput, satoshis: u64, lock: &[u8]) -> Transaction {
    let mut tx = Transaction::new();
    input.unlocking_script = Some(UnlockingScript::new());
    tx.inputs_mut().push(input);
    let lock = LockingScript::from_binary(lock).unwrap();
    tx.add_output(TransactionOutput::new(satoshis, lock))
        .unwrap();
    tx
}

/// The Atomic BEEF of `chain` and `subject`, `chain[0]` the one transaction of
/// its block.
fn paying(prefix: String, chain: &[&Transaction], subject: &Transaction) -> Payment {
    let mut beef = Beef::new();
    let leaf = MerklePathLeaf::new_txid(0, chain[0].txid());
    let bump = beef.merge_bump(MerklePath::new(PROVEN_AT, vec![vec![leaf]]).unwrap());
    for (i, tx) in chain.iter().chain([&subject]).enumerate() {
        beef.merge_raw_tx(tx.to_binary(), (i == 0).then_some(bump))
            .unwrap();
    }
    let mut transaction = ATOMIC_BEEF.to_le_bytes().to_vec();
    transaction.extend(sha256d(&subject.to_binary()));
    transaction.extend(beef.to_binary().unwrap());
    Payment {
        prefix,
        suffix: "c3VmZml4".into(),
        transaction,
    }
}

fn header(answer: &Answer, name: &str) -> String {
    let found = answer.headers.iter().find(|(header, _)| header == name);
    found.unwrap_or_else(|| panic!("no {name}")).1.clone()
}

/// The answer's status and code, and the rule every refusal of a payment
/// keeps: the payer is never asked for another one.
fn refused(answer: &Answer) -> (u16, String) {
    let text = answer.body["description"].as_str().unwrap().to_lowercase();
    assert!(
        text.contains("do not pay") || text.contains("never pay again"),
        "{text}"
    );
    for invitation in ["new payment", "fresh", "corrected", "new quote"] {
        assert!(!text.contains(invitation), "{text}");
    }
    // As a word: a txid in the text may hold these digits.
    let mut words = text.split(|c: char| !c.is_ascii_alphanumeric());
    assert!(!words.any(|word| word == "402"), "{text}");
    assert_eq!(answer.body["status"], "error");
    (answer.status, answer.body["code"].as_str().unwrap().into())
}

fn is(status: u16, code: &str) -> (u16, String) {
    (status, code.into())
}

// (b)
#[tokio::test]
async fn an_unpaid_call_is_quoted_the_exact_price() {
    let shop = Shop::new(&coin(OP_TRUE));
    let answer = shop.sell(None, Ok(Value::Null)).await;
    assert_eq!(answer.status, 402);
    assert_eq!(answer.body["code"], "ERR_PAYMENT_REQUIRED");
    assert_eq!(answer.body["satoshisRequired"], PRICE);
    assert_eq!(header(&answer, payment_headers::SATOSHIS_REQUIRED), "100");
    assert_eq!(
        header(&answer, payment_headers::TRANSPORTS),
        "header,multipart"
    );
    assert!(!header(&answer, payment_headers::DERIVATION_PREFIX).is_empty());
    assert!(shop.untouched());
}

#[tokio::test]
async fn a_credited_payment_is_served_with_its_receipt() {
    let coin = coin(OP_TRUE);
    let shop = Shop::new(&coin);
    let payment = shop.payment(&[&coin], PRICE).await;
    let answer = shop.pay(&payment).await;
    assert_eq!(answer.status, 200, "{answer:?}");
    assert_eq!(answer.body["result"], "the work");
    assert_eq!(answer.body["payment"]["txid"], payment.txid());
    assert_eq!(header(&answer, payment_headers::SATOSHIS_PAID), "100");
    assert_eq!(header(&answer, payment_headers::TXID), payment.txid());
    assert_eq!((shop.wallet.takes.get(), shop.worked.get()), (1, 1));
    assert!(shop.wallet.refunds.borrow().is_empty());
}

#[tokio::test]
async fn a_served_payment_and_one_never_answered_leave_different_records() {
    let coin = coin(OP_TRUE);
    let shop = Shop::new(&coin);
    let payment = shop.payment(&[&coin], PRICE).await;
    assert_eq!(shop.pay(&payment).await.status, 200);
    assert_eq!(
        events(&shop, &payment),
        ["payment.credited", "payment.served"]
    );

    // The work never returns, and the request is dropped.
    let shop = Shop::new(&coin);
    let payment = shop.payment(&[&coin], PRICE).await;
    let door = Door {
        key: &shop.key,
        buyer: &shop.buyer,
        price: PRICE,
        work_limit: None,
        headers: &shop.headers,
        claims: Claims(&shop.claims),
        wallet: &shop.wallet,
    };
    let stuck = door.sell(Some(payment.again()), std::future::pending);
    let ended = tokio::select! {
        biased;
        _ = stuck => true,
        _ = async { while shop.wallet.takes.get() == 0 { tokio::task::yield_now().await } } => false,
    };
    assert!(!ended);
    assert_eq!(events(&shop, &payment), ["payment.credited"]);
}

#[test]
fn the_log_is_kept_by_the_shipped_configuration() {
    let shipped = include_str!("../wrangler.toml");
    assert!(shipped.contains("\n[observability]\nenabled = true\n"));
}

// (c)
#[tokio::test]
async fn a_payment_that_does_not_verify_is_refused_before_anything_is_taken() {
    let good = coin(OP_TRUE);
    let shop = Shop::new(&good);
    let invalid = is(400, "ERR_PAYMENT_INVALID");

    let short = shop.payment(&[&good], PRICE - 1).await;
    assert_eq!(refused(&shop.pay(&short).await), invalid, "short");

    let prefix = shop.quote().await;
    let elsewhere = paying(prefix, &[&good], &spend(&good, PRICE, OP_TRUE));
    assert_eq!(refused(&shop.pay(&elsewhere).await), invalid, "wrong key");

    let payment = shop.payment(&[&good], PRICE).await;
    let mut plain = payment.again();
    plain.transaction.drain(..36);
    assert_eq!(refused(&shop.pay(&plain).await), invalid, "not atomic");

    let mut cut = payment.again();
    cut.transaction.truncate(120);
    assert_eq!(refused(&shop.pay(&cut).await), invalid, "cut short");

    let mut foreign = payment.again();
    foreign.prefix = to_base64(&[7; 32]);
    let answer = shop.pay(&foreign).await;
    assert_eq!(refused(&answer), is(400, "ERR_INVALID_DERIVATION_PREFIX"));

    // The same payment sent by another identity pays a key this one does not name.
    let mut other = Shop::new(&good);
    other.buyer = key(3).public_key().to_hex();
    assert_eq!(refused(&other.pay(&payment).await), invalid, "other buyer");
    assert!(other.untouched());

    let locked = coin(OP_FALSE);
    let unproven = Shop::new(&good);
    let forged = unproven.payment(&[&locked], PRICE).await;
    assert_eq!(refused(&unproven.pay(&forged).await), invalid, "root");
    assert!(unproven.untouched());

    let strict = Shop::new(&locked);
    let unspendable = strict.payment(&[&locked], PRICE).await;
    let answer = strict.pay(&unspendable).await;
    assert_eq!(refused(&answer), invalid, "script");
    assert_eq!(answer.body["data"]["code"], "ERR_SPEND_REFUSED");
    assert!(strict.untouched());

    assert!(shop.untouched());
    assert_eq!(shop.pay(&payment).await.status, 200, "the quote stands");
}

// (c), point 1
#[tokio::test]
async fn a_payment_past_this_services_bounds_is_not_judged_and_never_called_invalid() {
    let mut busy = vec![0x51];
    busy.extend([0x76, 0x75].repeat(100));
    let easy = coin(&busy);
    let mut shop = Shop::new(&easy);
    let payment = shop.payment(&[&easy], PRICE).await;
    shop.work_limit = Some(1);
    let answer = shop.pay(&payment).await;
    assert_eq!(refused(&answer), is(422, "ERR_PAYMENT_WORK"));
    assert_eq!(answer.body["txid"], payment.txid());
    assert_eq!(answer.body["input"], 0);
    assert!(shop.untouched());
    shop.work_limit = None;
    assert_eq!(shop.pay(&payment).await.status, 200, "the quote stands");

    // Doubles one element past the memory a script may hold.
    let mut doubling = vec![0x51];
    doubling.extend([0x76, 0x7e].repeat(21));
    let heavy = coin(&doubling);
    let shop = Shop::new(&heavy);
    let answer = shop.pay(&shop.payment(&[&heavy], PRICE).await).await;
    assert_eq!(refused(&answer), is(422, "ERR_PAYMENT_MEMORY"));
    assert!(answer.body["budget"].is_u64(), "{answer:?}");
    assert!(shop.untouched());

    let mut long = shop.payment(&[&heavy], PRICE).await;
    long.transaction.resize(700_000, 0);
    let answer = shop.pay(&long).await;
    assert_eq!(refused(&answer), is(413, "ERR_PAYMENT_SIZE"));
    assert!(shop.untouched());

    // An unproven coin that may be older or newer than the Chronicle upgrade.
    let shop = Shop::new(&easy);
    let either = spend(&easy, 9_000, NEWER_ONLY);
    let answer = shop
        .pay(&shop.payment(&[&easy, &either], PRICE).await)
        .await;
    assert_eq!(refused(&answer), is(422, "ERR_NOT_JUDGED"));
    assert_eq!(answer.body["data"]["cause"], "coinEraUnsettled");
    let text = answer.body["description"].as_str().unwrap();
    assert!(text.contains("Present the same payment again"), "{text}");
    assert!(shop.untouched());
}

#[tokio::test]
async fn a_header_service_fault_keeps_the_price_for_the_same_payment() {
    let coin = coin(OP_TRUE);
    let shop = Shop::new(&coin);
    let payment = shop.payment(&[&coin], PRICE).await;
    shop.headers.down.set(true);
    let answer = shop.pay(&payment).await;
    assert_eq!(refused(&answer), is(503, "ERR_HEADER_SERVICE_UNAVAILABLE"));
    assert_eq!(answer.body["retryable"], true);
    assert_eq!(header(&answer, "Retry-After"), "5");
    assert!(shop.untouched());
    shop.headers.down.set(false);
    assert_eq!(shop.pay(&payment).await.status, 200);
}

/// The header service that `wrangler.toml` ships with.
const PLACEHOLDER_URL: &str = "https://chaintracks.invalid";

#[test]
#[ignore = "holds the template as shipped, not a fork's settings"]
fn the_template_ships_with_a_placeholder_header_service_and_no_storage_charge_cap() {
    let shipped = include_str!("../wrangler.toml");
    for line in [
        format!("CHAINTRACKS_URL = {PLACEHOLDER_URL:?}"),
        "STORAGE_CHARGE_CAP = \"\"".into(),
    ] {
        assert!(
            shipped.lines().any(|set| set == line),
            "wrangler.toml does not hold `{line}`. In a fork this is expected once you put in your own settings: keep them. The template itself ships that line."
        );
    }
}

#[test]
fn a_service_that_is_not_set_up_answers_its_own_fault() {
    for url in [None, Some(""), Some(PLACEHOLDER_URL)] {
        let err = UrlHeaderService::resolve(url).err().unwrap();
        assert_eq!(refused(&refusal(&err)), is(500, "ERR_SERVER_MISCONFIGURED"));
    }
    assert!(UrlHeaderService::resolve(Some("https://headers.example")).is_ok());
    let limit = bsv_middleware_cloudflare::env::parse_payment_work_limit(Some("0"));
    for err in [
        limit.unwrap_err(),
        open("not a key").err().unwrap(),
        PaymentVerifyError::Source("closed".into()),
    ] {
        assert_eq!(err.response_class(), (500, "ERR_SERVER_MISCONFIGURED"));
        assert_eq!(refused(&refusal(&err)), is(500, "ERR_SERVER_MISCONFIGURED"));
    }
}

// (d), point 2
#[tokio::test]
async fn a_payment_presented_again_is_answered_as_that_payment_and_taken_once() {
    let coin = coin(OP_TRUE);
    let shop = Shop::new(&coin);
    let payment = shop.payment(&[&coin], PRICE).await;
    assert_eq!(shop.pay(&payment).await.status, 200);
    let answer = shop.pay(&payment).await;
    assert_eq!(refused(&answer), is(409, "ERR_PAYMENT_REPLAYED"));
    assert_eq!(answer.body["txid"], payment.txid());
    let text = answer.body["description"].as_str().unwrap();
    assert!(text.contains("`contact` in its manifest"), "{text}");

    let script = shop.script(&payment.prefix);
    let second = paying(
        payment.prefix.clone(),
        &[&coin],
        &spend(&coin, 200, &script),
    );
    let answer = shop.pay(&second).await;
    assert_eq!(refused(&answer), is(400, "ERR_PAYMENT_INVALID"));
    assert_eq!((shop.wallet.takes.get(), shop.worked.get()), (1, 1));
    let line = format!(
        "payment.quote_used txid={} buyer={} 200 satoshis: quote {}",
        second.txid(),
        shop.buyer,
        second.prefix
    );
    LOGGED.with_borrow(|lines| assert_eq!(lines.last(), Some(&line)));
}

#[tokio::test]
async fn a_ledger_that_cannot_be_read_takes_nothing() {
    let coin = coin(OP_TRUE);
    let shop = Shop::new(&coin);
    let payment = shop.payment(&[&coin], PRICE).await;
    shop.claims.fail(true);
    let answer = shop.pay(&payment).await;
    assert_eq!(refused(&answer), is(503, "ERR_PAYMENT_UNAVAILABLE"));
    assert_eq!(answer.body["retryable"], true);
    assert_eq!(header(&answer, "Retry-After"), "5");
    shop.claims.fail(false);
    assert!(shop.untouched());
    assert_eq!(shop.pay(&payment).await.status, 200);
}

#[test]
fn the_migrations_are_the_adapters_own() {
    use bsv_middleware_cloudflare::payment_claims::PAYMENT_CLAIMS_MIGRATION;
    let second = include_str!("../migrations/0002_payment_prefixes.sql");
    let statements: Vec<_> = second.split_terminator(';').map(str::trim).collect();
    assert_eq!(
        statements[..PAYMENT_CLAIMS_MIGRATION.len()],
        *PAYMENT_CLAIMS_MIGRATION
    );
}

// (e)
#[tokio::test]
async fn only_a_credit_serves_and_the_same_payment_is_served_once_it_is_credited() {
    let coin = coin(OP_TRUE);
    let answered = |code: &str| Err(json!({"code": -32602, "data": {"code": code}}));
    for says in [
        Err(Value::Null),
        Err(json!({"code": -32603, "message": "internal"})),
        answered("ERR_TX_REFUSED"),
        answered("ERR_SPEND_REFUSED"),
        answered("ERR_NOT_JUDGED"),
        answered("ERR_NOT_FINAL"),
        Ok(json!({"accepted": false})),
        Ok(json!({"accepted": "true"})),
        Ok(json!({})),
        Ok(Value::Null),
    ] {
        let shop = Shop::new(&coin);
        let payment = shop.payment(&[&coin], PRICE).await;
        shop.wallet_says(says.clone());
        let answer = shop.pay(&payment).await;
        assert_eq!(
            refused(&answer),
            is(503, "ERR_PAYMENT_UNCONFIRMED"),
            "{says:?}"
        );
        let text = answer.body["description"].as_str().unwrap();
        assert!(text.contains("Present the same payment again"), "{text}");
        assert_eq!(answer.body["txid"], payment.txid());
        assert_eq!(answer.body["retryable"], true);
        assert_eq!(shop.worked.get(), 0);

        // The wallet had taken it after all, or takes it now.
        let credit = json!({"accepted": true, "isMerge": says == Err(Value::Null)});
        shop.wallet_says(Ok(credit));
        assert_eq!(shop.pay(&payment).await.status, 200, "{says:?}");
        assert_eq!(shop.pay(&payment).await.status, 409, "{says:?}");
        assert_eq!(shop.worked.get(), 1);
    }
}

#[tokio::test]
async fn a_payment_the_wallet_held_before_this_door_saw_it_is_not_a_credit() {
    let coin = coin(OP_TRUE);
    let shop = Shop::new(&coin);
    let payment = shop.payment(&[&coin], PRICE).await;
    shop.wallet_says(Ok(json!({"accepted": true, "isMerge": true})));
    for _ in 0..2 {
        let answer = shop.pay(&payment).await;
        assert_eq!(refused(&answer), is(409, "ERR_PAYMENT_REPLAYED"));
    }
    assert_eq!((shop.wallet.takes.get(), shop.worked.get()), (1, 0));
}

// (f), points 3 and 4
#[tokio::test]
async fn work_that_fails_after_a_credit_refunds_the_whole_payment_once() {
    let coin = coin(OP_TRUE);
    let shop = Shop::new(&coin);
    let payment = shop.payment(&[&coin], 137).await;
    let failed = Err("upstream said secret".to_string());
    let answer = shop.sell(Some(payment.again()), failed).await;
    assert_eq!(answer.status, 500);
    assert_eq!(answer.body["code"], "ERR_SERVICE_FAILED_REFUND_ISSUED");
    assert_eq!(answer.body["txid"], payment.txid());
    assert_eq!(
        answer.body["refund"],
        json!({
            "transaction": "refund-beef",
            "derivationPrefix": "refund-prefix",
            "derivationSuffix": "refund-suffix",
            "senderIdentityKey": "server",
            "satoshis": 137,
            "txid": "refund-txid"
        })
    );
    assert!(!answer.body.to_string().contains("secret"));
    assert_eq!(
        events(&shop, &payment),
        [
            "payment.credited",
            "payment.work_failed",
            "payment.refunded"
        ]
    );
    assert_eq!(shop.pay(&payment).await.status, 409);
    assert_eq!(*shop.wallet.refunds.borrow(), [137]);
}

#[tokio::test]
async fn a_refund_that_cannot_be_paid_is_told_and_owed() {
    let coin = coin(OP_TRUE);
    let not_sent = "payment.refund_owed";
    for (err, told, logged) in [
        (
            RefundError::CreateAction("down".into()),
            "could not be paid",
            not_sent,
        ),
        (
            RefundError::BeefConstruction("cut".into()),
            "could not be paid",
            not_sent,
        ),
        (
            RefundError::ProcessAction("lost".into()),
            "not confirmed",
            "payment.refund_unconfirmed",
        ),
    ] {
        let shop = Shop::new(&coin);
        let payment = shop.payment(&[&coin], 137).await;
        shop.wallet.refund_fails.replace(Some(err));
        let answer = shop.sell(Some(payment.again()), Err("failed".into())).await;
        assert_eq!(
            refused(&answer),
            is(500, "ERR_SERVICE_FAILED_REFUND_FAILED")
        );
        assert_eq!(answer.body["owed_sats"], 137);
        assert_eq!(answer.body["txid"], payment.txid());
        let text = answer.body["description"].as_str().unwrap();
        assert!(text.contains(told), "{text}");
        assert_eq!(
            events(&shop, &payment),
            ["payment.credited", "payment.work_failed", logged]
        );
        assert_eq!(shop.pay(&payment).await.status, 409);
        assert_eq!(shop.wallet.refunds.borrow().len(), 1);
    }
}

/// The client's own refusal of an action the storage server built.
fn not_signed(rule: RefusedRule, abort_error: Option<&str>) -> RefundError {
    let refused = json!({"rule": rule, "abort_error": abort_error});
    serde_json::from_value::<RefusedAction>(refused)
        .unwrap()
        .into()
}

#[tokio::test]
async fn a_refund_that_was_not_signed_is_owed_and_its_line_names_the_rule() {
    let coin = coin(OP_TRUE);
    let charge = |cap| RefusedRule::Charge {
        satoshis: 5_680,
        purpose: "storage-commission".into(),
        cap,
    };
    let fee = RefusedRule::Fee {
        satoshis: 900,
        bound: 113,
    };
    let aborted = "nothing was signed, and the action was aborted";
    for (err, why) in [
        (
            not_signed(charge(None), None),
            format!("the storage server asks a charge of 5680 satoshis (\"storage-commission\"), and no cap is set; {aborted}"),
        ),
        (
            not_signed(charge(Some(5_000)), None),
            format!("the storage server asks a charge of 5680 satoshis (\"storage-commission\"), above the cap of 5000; {aborted}"),
        ),
        (
            not_signed(fee, Some("no\nanswer")),
            "the fee is 900 satoshis, above the bound of 113; nothing was signed, and the action was not aborted: \"no\\nanswer\"".into(),
        ),
    ] {
        let shop = Shop::new(&coin);
        let payment = shop.payment(&[&coin], 137).await;
        shop.wallet.refund_fails.replace(Some(err));
        let answer = shop.sell(Some(payment.again()), Err("failed".into())).await;
        assert_eq!(
            refused(&answer),
            is(500, "ERR_SERVICE_FAILED_REFUND_FAILED")
        );
        assert_eq!(answer.body["owed_sats"], 137);
        assert!(!answer.body.to_string().contains("charge"), "{answer:?}");
        let last = lines(&shop, &payment).pop().unwrap();
        assert_eq!(
            last,
            ("payment.refund_owed".into(), format!("137 satoshis: {why}"))
        );
    }
}

#[test]
fn a_storage_charge_cap_is_a_whole_number_of_satoshis_or_none() {
    for none in [None, Some(""), Some("  ")] {
        assert_eq!(storage_charge_cap(none).unwrap(), None);
    }
    for (set, cap) in [("6000", 6_000), (" 6000 ", 6_000), ("0", 0)] {
        assert_eq!(storage_charge_cap(Some(set)).unwrap(), Some(cap));
    }
    for wrong in [
        "6,000",
        "5.5",
        "-1",
        "+1",
        "6000 sats",
        "18446744073709551616",
    ] {
        let answer = storage_charge_cap(Some(wrong)).unwrap_err();
        assert_eq!(refused(&answer), is(500, "ERR_SERVER_MISCONFIGURED"));
        let line = format!(
            "payment.misconfigured STORAGE_CHARGE_CAP is {wrong:?}, not a whole number of satoshis"
        );
        LOGGED.with_borrow(|lines| assert_eq!(lines.last(), Some(&line)));
    }
}

#[test]
fn the_manifest_describes_the_refund_derivation_the_door_uses() {
    let txid = "ab".repeat(32);
    let (prefix, suffix) = refund_derivation(&PaymentOutpoint {
        txid: txid.clone(),
        vout: PAID_OUTPUT,
    });
    let manifest = crate::manifest(&key(1).to_hex()).unwrap();
    let format = &manifest["capabilities"]["refundFormat"];
    for (half, name) in [(prefix, "derivationPrefix"), (suffix, "derivationSuffix")] {
        // The words quote the text that is hashed.
        let words = format[name].as_str().unwrap();
        let hashed = words.split('\'').nth(1).unwrap_or_default();
        let hashed = hashed.replace("<txid>", &txid);
        assert_eq!(to_base64(&sha256(hashed.as_bytes())), half, "{words}");
    }
}

/// These need a JavaScript runtime: `cargo test --target wasm32-unknown-unknown`.
#[cfg(target_arch = "wasm32")]
mod signed {
    use super::*;
    use bsv_middleware_cloudflare::middleware::AuthSession;
    use bsv_middleware_cloudflare::{
        core::{auth::build_initial_response, SessionBinding},
        middleware::sign_json_response,
    };
    use std::rc::Rc;
    use wasm_bindgen_test::wasm_bindgen_test;
    use worker::js_sys::{global, Object, Promise, Reflect};
    use worker::wasm_bindgen::{prelude::Closure, JsCast, JsValue};
    use worker::wasm_bindgen_futures::future_to_promise;
    use worker::{web_sys, Headers as HttpHeaders, Method, RequestInit, Response};

    // (g), points 3 and 4
    #[wasm_bindgen_test]
    async fn every_answer_of_the_paid_door_is_signed() {
        let coin = coin(OP_TRUE);
        let shop = Shop::new(&coin);
        let ok = Ok(json!("the work"));
        let failed = || Err("failed".to_string());
        let mut answers = vec![(402, shop.sell(None, ok.clone()).await)];

        let short = shop.payment(&[&coin], PRICE - 1).await;
        answers.push((400, shop.pay(&short).await));
        let payment = shop.payment(&[&coin], PRICE).await;
        shop.wallet_says(Err(Value::Null));
        answers.push((503, shop.pay(&payment).await));
        shop.wallet_says(Ok(json!({"accepted": true})));
        answers.push((200, shop.pay(&payment).await));
        answers.push((409, shop.pay(&payment).await));

        let payment = shop.payment(&[&coin], PRICE).await;
        answers.push((500, shop.sell(Some(payment), failed()).await));
        let payment = shop.payment(&[&coin], PRICE).await;
        let down = RefundError::CreateAction("down".into());
        shop.wallet.refund_fails.replace(Some(down));
        answers.push((500, shop.sell(Some(payment), failed()).await));

        let session = AuthSession {
            server_private_key: shop.key.clone(),
            session_nonce: to_base64(&[3; 32]),
            peer_nonce: Some(to_base64(&[4; 32])),
            peer_identity_key: shop.buyer.clone(),
            request_id: [5; 32],
        };
        for (status, answer) in answers {
            let mut response = crate::sign(&answer, &session).unwrap();
            assert_eq!(response.status_code(), status, "{answer:?}");
            for name in ["x-bsv-auth-signature", "x-bsv-auth-identity-key"] {
                let value = response.headers().get(name).unwrap();
                assert!(value.is_some_and(|value| !value.is_empty()), "{name}");
            }
            assert_eq!(response.json::<Value>().await.unwrap(), answer.body);
        }
    }

    fn request(headers: &[(&str, &str)]) -> Request {
        let sent = HttpHeaders::new();
        for (name, value) in headers {
            sent.set(name, value).unwrap();
        }
        let mut init = RequestInit::new();
        init.with_method(Method::Post).with_headers(sent);
        Request::new_with_init("https://agent.example/paid", &init).unwrap()
    }

    #[wasm_bindgen_test]
    fn a_payment_is_read_from_the_header_or_a_multipart_part() {
        let json = r#"{"derivationPrefix":"cHJl","derivationSuffix":"c3Vm","transaction":"AQID"}"#;
        let form = format!("--b\r\nContent-Disposition: form-data; name=\"x-bsv-payment\"\r\nContent-Type: application/json\r\n\r\n{json}\r\n--b\r\nContent-Disposition: form-data; name=\"body\"\r\n\r\nhello\r\n--b--\r\n");
        let multipart = ("content-type", "multipart/form-data; boundary=b");
        let paid = ("x-bsv-payment", json);
        for (headers, body) in [
            (vec![paid], "hello".to_string()),
            (vec![multipart], form.clone()),
        ] {
            let read = Payment::read(&request(&headers), body.into_bytes());
            let (payment, body) = read.unwrap();
            let payment = payment.unwrap();
            assert_eq!(
                (payment.prefix, payment.suffix),
                ("cHJl".into(), "c3Vm".into())
            );
            assert_eq!(payment.transaction, [1, 2, 3]);
            assert_eq!(body, b"hello");
        }
        let (payment, body) = Payment::read(&request(&[]), b"hello".to_vec()).unwrap();
        assert!(payment.is_none());
        assert_eq!(body, b"hello");
        for (headers, body) in [
            (vec![paid, multipart], form),
            (vec![multipart], "cut".into()),
            (vec![("x-bsv-payment", "{}")], String::new()),
        ] {
            let answer = Payment::read(&request(&headers), body.into_bytes());
            let answer = answer.err().unwrap();
            assert_eq!(refused(&answer), is(400, "ERR_MALFORMED_PAYMENT"));
        }
    }

    /// A stand-in for the storage server at `STORAGE_URL`: the adapter's own
    /// client calls it, and each of its answers is signed. The agent's wallet
    /// there holds one coin of 10,000 satoshis, and a refund built there pays a
    /// fee of 23 and `charge`.
    #[derive(Default)]
    struct Storage {
        charge: u64,
        loses_the_answer: bool,
        peer: RefCell<(String, String)>,
        calls: RefCell<Vec<String>>,
        labels: RefCell<Value>,
        sent: RefCell<Vec<Transaction>>,
    }

    impl Storage {
        /// Answers every `fetch` from here on.
        fn serve(self) -> Rc<Self> {
            let storage = Rc::new(self);
            let serving = storage.clone();
            let fetch = Closure::<dyn Fn(web_sys::Request) -> Promise>::new(move |request| {
                let storage = serving.clone();
                future_to_promise(async move {
                    let response = storage.answer(Request::from(request)).await;
                    Ok(web_sys::Response::from(response).into())
                })
            });
            Reflect::set(&global(), &"fetch".into(), &fetch.into_js_value()).unwrap();
            storage
        }

        /// The coin the agent's wallet holds: one the buyer paid it.
        fn coin() -> Transaction {
            let buyer = key(2).public_key().to_hex();
            let lock = expected_brc29_locking_script(&key(1).to_hex(), &buyer, "Y29pbg==", "MQ==");
            coin(&LockingScript::from_hex(&lock.unwrap()).unwrap().to_binary())
        }

        async fn answer(&self, mut request: Request) -> Response {
            assert!(request.url().unwrap().as_str().starts_with(STORAGE_URL));
            let asked: Value = request.json().await.unwrap();
            let text = |value: &Value| value.as_str().unwrap().to_string();
            let session_nonce = to_base64(&[9; 32]);
            if request.path() == "/.well-known/auth" {
                let peer = (text(&asked["initialNonce"]), text(&asked["identityKey"]));
                let session =
                    SessionBinding::new(session_nonce, peer.1.clone(), Some(peer.0.clone()));
                self.peer.replace(peer);
                let wallet = ProtoWallet::new(Some(key(9)));
                let answer = build_initial_response(&wallet, &session, None).unwrap();
                return Response::from_json(&answer).unwrap();
            }
            let method = text(&asked["method"]);
            self.calls.borrow_mut().push(method.clone());
            let args = &asked["params"][1];
            let result = match method.as_str() {
                "findOrInsertUser" => json!({"userId": 1}),
                "internalizeAction" => json!({"accepted": true}),
                "createAction" => self.build(args),
                "abortAction" => json!({"aborted": args["reference"] == "ref"}),
                "processAction" => {
                    let raw: Vec<u8> = serde_json::from_value(args["rawTx"].clone()).unwrap();
                    let sent = Transaction::from_binary(&raw).unwrap();
                    self.sent.borrow_mut().push(sent);
                    if self.loses_the_answer {
                        return Response::error("the answer was lost", 502).unwrap();
                    }
                    json!({"sendWithResults": []})
                }
                "listActions" => self.list(args),
                "getBeefForTxid" => self.serve_transaction(&text(&args["txid"])),
                _ => json!({}),
            };
            let id = request.headers().get("x-bsv-auth-request-id").unwrap();
            let (peer_nonce, peer_identity_key) = self.peer.borrow().clone();
            let session = AuthSession {
                server_private_key: key(9).to_hex(),
                session_nonce,
                peer_nonce: Some(peer_nonce),
                peer_identity_key,
                request_id: from_base64(&id.unwrap()).unwrap().try_into().unwrap(),
            };
            let answer = json!({"jsonrpc": "2.0", "id": asked["id"], "result": result});
            sign_json_response(&answer, 200, &[], &session).unwrap()
        }

        /// The action for the one output asked.
        fn build(&self, args: &Value) -> Value {
            self.labels.replace(args["labels"].clone());
            let coin = Self::coin();
            let mut beef = Beef::new();
            let bump = beef.merge_bump(Self::proof(&coin));
            beef.merge_raw_tx(coin.to_binary(), Some(bump)).unwrap();
            let asked = &args["outputs"][0];
            let change = 10_000 - asked["satoshis"].as_u64().unwrap() - 23 - self.charge;
            let mut outputs = vec![
                json!({"vout": 0, "satoshis": asked["satoshis"], "lockingScript": asked["lockingScript"], "providedBy": "you"}),
                json!({"vout": 1, "satoshis": change, "lockingScript": "", "providedBy": "storage", "purpose": "change", "derivationSuffix": "Y2hhbmdl"}),
            ];
            if self.charge > 0 {
                outputs.push(json!({"vout": 2, "satoshis": self.charge, "lockingScript": "51", "providedBy": "storage", "purpose": "storage-commission"}));
            }
            json!({
                "reference": "ref",
                "version": 1,
                "lockTime": 0,
                "derivationPrefix": "c2VydmVy",
                "inputs": [{
                    "vin": 0,
                    "sourceTxid": coin.txid().to_string(),
                    "sourceVout": 0,
                    "sourceSatoshis": 10_000,
                    "sourceLockingScript": coin.outputs()[0].locking_script.to_hex(),
                    "unlockingScriptLength": 106,
                    "providedBy": "storage",
                    "type": "P2PKH",
                    "derivationPrefix": "Y29pbg==",
                    "derivationSuffix": "MQ==",
                    "senderIdentityKey": key(2).public_key().to_hex()
                }],
                "outputs": outputs,
                "inputBeef": beef.to_binary().unwrap()
            })
        }

        fn proof(coin: &Transaction) -> MerklePath {
            let leaf = MerklePathLeaf::new_txid(0, coin.txid());
            MerklePath::new(PROVEN_AT, vec![vec![leaf]]).unwrap()
        }

        /// What was sent, under the label it was created with alone: none failed.
        fn list(&self, args: &Value) -> Value {
            let sent = self.sent.borrow();
            let sent = sent
                .iter()
                .filter(|_| args["labels"] == *self.labels.borrow());
            let actions: Vec<_> = sent
                .map(|tx| {
                    let first = &tx.outputs()[0];
                    json!({"txid": tx.txid().to_string(), "status": "unproven", "outputs": [{
                        "outputIndex": 0,
                        "satoshis": first.satoshis,
                        "lockingScript": first.locking_script.to_hex()
                    }]})
                })
                .collect();
            json!({"totalActions": actions.len(), "actions": actions})
        }

        fn serve_transaction(&self, txid: &str) -> Value {
            let coin = Self::coin();
            if coin.txid() == *txid {
                return json!({"rawTx": coin.to_hex(), "merklePath": Self::proof(&coin).to_hex().unwrap()});
            }
            let sent = self.sent.borrow();
            let found = sent.iter().find(|tx| tx.txid() == *txid);
            found.map_or(Value::Null, |tx| json!({"rawTx": tx.to_hex()}))
        }

        fn asked(&self, method: &str) -> usize {
            let calls = self.calls.borrow();
            calls.iter().filter(|call| *call == method).count()
        }
    }

    /// Pays 137 satoshis for work that fails, at a door whose wallet is the one
    /// it ships with, `STORAGE_CHARGE_CAP` being `cap`; then presents the payment
    /// again. The first answer, and its last line in the log.
    async fn refund_at(storage: &Storage, cap: &str) -> (Answer, (String, String)) {
        let coin = coin(OP_TRUE);
        let shop = Shop::new(&coin);
        let payment = shop.payment(&[&coin], 137).await;
        let door = Door {
            key: &shop.key,
            buyer: &shop.buyer,
            price: PRICE,
            work_limit: None,
            headers: &shop.headers,
            claims: Claims(&shop.claims),
            wallet: StorageWallet {
                key: &shop.key,
                charge_cap: storage_charge_cap(Some(cap)).unwrap(),
            },
        };
        let failed = || async { Err("failed".to_string()) };
        let answer = door.sell(Some(payment.again()), failed).await;
        assert_eq!(answer.body["txid"], payment.txid());
        let last = lines(&shop, &payment).pop().unwrap();
        let again = door.sell(Some(payment.again()), failed).await;
        assert_eq!(refused(&again), is(409, "ERR_PAYMENT_REPLAYED"));
        assert_eq!(storage.asked("createAction"), 1);
        (answer, last)
    }

    /// The buyer holds the whole payment in output 0 of the one refund sent, and
    /// its derivation is the one the README finds a receipt by: that of the
    /// payment's txid and output 0.
    fn refunded_whole(storage: &Storage, answer: &Answer) -> String {
        assert_eq!(answer.body["code"], "ERR_SERVICE_FAILED_REFUND_ISSUED");
        let refund = &answer.body["refund"];
        let half = |name: &str| refund[name].as_str().unwrap().to_string();
        let derivation = refund_derivation(&PaymentOutpoint {
            txid: answer.body["txid"].as_str().unwrap().into(),
            vout: 0,
        });
        assert_eq!(
            (half("derivationPrefix"), half("derivationSuffix")),
            derivation
        );
        let lock = expected_brc29_locking_script(
            &key(2).to_hex(),
            &key(1).public_key().to_hex(),
            &half("derivationPrefix"),
            &half("derivationSuffix"),
        );
        let sent = storage.sent.borrow();
        assert_eq!(sent.len(), 1);
        let first = &sent[0].outputs()[0];
        assert_eq!(first.satoshis, Some(137));
        assert_eq!(first.locking_script.to_hex(), lock.unwrap());
        assert_eq!(refund["satoshis"], 137);
        assert_eq!(half("txid"), sent[0].txid().to_string());
        half("txid")
    }

    fn owed_and_not_signed(storage: &Storage, answer: &Answer) {
        assert_eq!(refused(answer), is(500, "ERR_SERVICE_FAILED_REFUND_FAILED"));
        assert_eq!(answer.body["owed_sats"], 137);
        assert!(storage.sent.borrow().is_empty());
        assert_eq!(storage.asked("abortAction"), 1);
    }

    #[wasm_bindgen_test]
    async fn a_refund_with_no_storage_charge_is_sent_once_with_no_cap_set() {
        let storage = Storage::default().serve();
        let (answer, line) = refund_at(&storage, "").await;
        let txid = refunded_whole(&storage, &answer);
        let left = format!("{txid} fee=23 storage_charge=0 change=9840 change_outputs=1");
        assert_eq!(line, ("payment.refunded".into(), left));
    }

    #[wasm_bindgen_test]
    async fn a_storage_charge_within_the_cap_is_paid_once_and_logged() {
        let charge = 5_680;
        let storage = Storage {
            charge,
            ..Default::default()
        };
        let storage = storage.serve();
        let (answer, line) = refund_at(&storage, "6000").await;
        let txid = refunded_whole(&storage, &answer);
        let left = format!("{txid} fee=23 storage_charge=5680 (\"storage-commission\") change=4160 change_outputs=1");
        assert_eq!(line, ("payment.refunded".into(), left));
    }

    #[wasm_bindgen_test]
    async fn a_storage_charge_with_no_cap_or_above_it_is_not_signed_and_the_refund_is_owed() {
        for (cap, words) in [("", "and no cap is set"), ("5000", "above the cap of 5000")] {
            let charge = 5_680;
            let storage = Storage {
                charge,
                ..Default::default()
            };
            let storage = storage.serve();
            let (answer, line) = refund_at(&storage, cap).await;
            owed_and_not_signed(&storage, &answer);
            let why = format!("137 satoshis: the storage server asks a charge of 5680 satoshis (\"storage-commission\"), {words}; nothing was signed, and the action was aborted");
            assert_eq!(line, ("payment.refund_owed".into(), why));
        }
    }

    #[wasm_bindgen_test]
    async fn a_refund_whose_answer_was_lost_is_recovered_by_its_derivation() {
        let storage = Storage {
            charge: 5_680,
            loses_the_answer: true,
            ..Default::default()
        };
        let storage = storage.serve();
        let (answer, line) = refund_at(&storage, "6000").await;
        assert!(storage.asked("listActions") > 0);
        let txid = refunded_whole(&storage, &answer);
        let left = format!("{txid} fee=23 storage_charge_and_change=9840");
        assert_eq!(line, ("payment.refunded".into(), left));
    }

    #[wasm_bindgen_test]
    async fn a_storage_charge_cap_is_read_before_a_price_is_quoted() {
        for (cap, status, code) in [
            (JsValue::UNDEFINED, 503, "ERR_PAYMENT_UNAVAILABLE"),
            ("".into(), 503, "ERR_PAYMENT_UNAVAILABLE"),
            (6_000.into(), 503, "ERR_PAYMENT_UNAVAILABLE"),
            ("6000".into(), 503, "ERR_PAYMENT_UNAVAILABLE"),
            ("6000 sats".into(), 500, "ERR_SERVER_MISCONFIGURED"),
            (5.5.into(), 500, "ERR_SERVER_MISCONFIGURED"),
            (true.into(), 500, "ERR_SERVER_MISCONFIGURED"),
        ] {
            // No ledger is bound: a door that read its cap answers that next.
            let env = Object::new();
            Reflect::set(
                &env,
                &"CHAINTRACKS_URL".into(),
                &"https://headers.example".into(),
            )
            .unwrap();
            Reflect::set(&env, &"STORAGE_CHARGE_CAP".into(), &cap).unwrap();
            let env: Env = env.unchecked_into();
            let (key, buyer) = (key(1).to_hex(), key(2).public_key().to_hex());
            let work = |_| async { Ok(Value::Null) };
            let answer = super::sell(&request(&[]), vec![], &env, &key, &buyer, PRICE, work).await;
            assert_eq!(refused(&answer), is(status, code), "{cap:?}");
        }
        let env = Object::new();
        Reflect::set(&env, &"STORAGE_CHARGE_CAP".into(), &6_000.into()).unwrap();
        let read = setting(env.unchecked_ref(), "STORAGE_CHARGE_CAP");
        assert_eq!(read.as_deref(), Some("6000"));
    }
}
