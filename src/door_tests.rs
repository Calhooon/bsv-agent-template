//! The door's rules, each held against real payment bytes: the adapter's
//! verifier runs, and the header service, the ledger and the wallet are fakes.

use super::*;
use bsv_middleware_cloudflare::{
    core::{store::MemoryStore, MerkleRoot, ServiceError},
    expected_brc29_locking_script,
    refund::refund_derivation,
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

/// Every line logged in this test is one line, of at most 512 characters.
fn lines_are_bounded() {
    LOGGED.with_borrow(|lines| {
        for line in lines {
            assert!(line.chars().count() <= 512, "{}", line.chars().count());
            assert!(!line.contains(char::is_control), "{line:?}");
        }
    });
}

/// The last line logged, whole.
fn last_line() -> String {
    LOGGED.with_borrow(|lines| lines.last().unwrap().clone())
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
    refund_fails: RefCell<Option<PaymentRefundError>>,
    takes: Cell<u32>,
    /// The payment each refund spends, what it holds, and what it returns.
    refunds: RefCell<Vec<(String, u64, u64)>>,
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

    async fn refund(
        &self,
        _buyer: &str,
        paid: &VerifiedPayment,
        satoshis: u64,
    ) -> Result<RefundInfo, PaymentRefundError> {
        let asked = (paid.txid.clone(), paid.satoshis, satoshis);
        self.refunds.borrow_mut().push(asked);
        match self.refund_fails.take() {
            Some(err) => Err(err),
            None => Ok(RefundInfo {
                transaction: "refund-beef".into(),
                derivation_prefix: "refund-prefix".into(),
                derivation_suffix: "refund-suffix".into(),
                sender_identity_key: "server".into(),
                satoshis,
                txid: "refund-txid".into(),
            }),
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
        self.sell_at(PRICE, payment, work).await
    }

    async fn sell_at(
        &self,
        price: u64,
        payment: Option<Payment>,
        work: Result<Value, String>,
    ) -> Answer {
        let door = Door {
            key: &self.key,
            buyer: &self.buyer,
            price,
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
    async fn refund(
        &self,
        buyer: &str,
        paid: &VerifiedPayment,
        satoshis: u64,
    ) -> Result<RefundInfo, PaymentRefundError> {
        (**self).refund(buyer, paid, satoshis).await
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
async fn work_that_fails_after_a_credit_refunds_the_payment_less_the_fee_once() {
    let coin = coin(OP_TRUE);
    let shop = Shop::new(&coin);
    let payment = shop.payment(&[&coin], 137).await;
    let failed = Err("upstream said secret".to_string());
    let answer = shop.sell(Some(payment.again()), failed).await;
    assert_eq!(answer.status, 500);
    assert_eq!(answer.body["code"], "ERR_SERVICE_FAILED_REFUND_ISSUED");
    assert_eq!(answer.body["txid"], payment.txid());
    let text = answer.body["description"].as_str().unwrap();
    assert!(
        text.contains("less the network fee of 23 satoshis"),
        "{text}"
    );
    assert_eq!(
        answer.body["refund"],
        json!({
            "transaction": "refund-beef",
            "derivationPrefix": "refund-prefix",
            "derivationSuffix": "refund-suffix",
            "senderIdentityKey": "server",
            "satoshis": 114,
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
    let (_, line) = lines(&shop, &payment).pop().unwrap();
    assert_eq!(line, "refund-txid 114 satoshis fee=23");
    assert_eq!(shop.pay(&payment).await.status, 409);
    assert_eq!(*shop.wallet.refunds.borrow(), [(payment.txid(), 137, 114)]);
}

#[test]
fn the_shipped_price_carries_its_refund() {
    assert_eq!(largest_full_refund(100), 77);
    // A fork sets its own price: the README says what it should stand above.
    let readme = include_str!("../README.md");
    let fee = format!("{} satoshis today", payment_refund_fee());
    assert!(readme.contains(&fee), "the README names the fee: {fee}");
}

#[tokio::test]
async fn a_payment_the_network_fee_takes_whole_is_told_that_nothing_was_refunded() {
    let coin = coin(OP_TRUE);
    let fee = payment_refund_fee();
    for paid in [1, fee] {
        let shop = Shop::new(&coin);
        let payment = shop.payment(&[&coin], paid).await;
        let failed = Err("failed".into());
        let answer = shop.sell_at(1, Some(payment.again()), failed).await;
        assert_eq!(
            refused(&answer),
            is(500, "ERR_SERVICE_FAILED_REFUND_FAILED")
        );
        let why =
            format!("the payment of {paid} satoshis does not cover the network fee of a refund, {fee} satoshis");
        let text = answer.body["description"].as_str().unwrap();
        assert!(
            text.contains(&format!("Nothing was refunded: {why}.")),
            "{text}"
        );
        assert!(!text.contains("again shortly"), "{text}");
        assert_eq!(answer.body["owed_sats"], 0);
        assert!(answer.body.get("retryable").is_none());
        assert!(shop.wallet.refunds.borrow().is_empty());
        let last = lines(&shop, &payment).pop().unwrap();
        assert_eq!(last, ("payment.not_refundable".into(), why));
    }

    let shop = Shop::new(&coin);
    let payment = shop.payment(&[&coin], fee + 1).await;
    let answer = shop
        .sell_at(1, Some(payment.again()), Err("failed".into()))
        .await;
    assert_eq!(answer.body["refund"]["satoshis"], 1);
}

#[tokio::test]
async fn a_refund_that_cannot_be_paid_is_told_and_owed() {
    let coin = coin(OP_TRUE);
    let txid = || "ab".repeat(32);
    let debug = || "words\n".repeat(20_000);
    let kept = || format!("{}; the action was not aborted: {}", debug(), debug());
    let unavailable = |reason: &str| PaymentRefundError::InputUnavailable {
        debug: format!("{} [reason: {reason}]", debug()),
    };
    // As the client words a key that does not match.
    let signing = r#"no key matches (input 0, key_id="cHJlZml4 c3VmZml4", tried=Self_)"#;
    let owed = [
        (unavailable("sourcePending"), "(sourcePending)"),
        (unavailable("spent"), "(spent)"),
        (unavailable("another word"), "output is unavailable"),
        (
            PaymentRefundError::NamedInputsShort { debug: debug() },
            "does not cover",
        ),
        (
            PaymentRefundError::UnexpectedTemplate(debug()),
            "is not this refund, and was not signed",
        ),
        (
            PaymentRefundError::UnexpectedTemplate(kept()),
            "was not signed; the action was not aborted",
        ),
        (
            PaymentRefundError::AboveLargest {
                asked: 9,
                largest: 7,
            },
            "9 satoshis is above the largest for this payment, 7",
        ),
        (
            PaymentRefundError::NotSent {
                txid: txid(),
                debug: kept(),
            },
            "was not sent; the action was not aborted",
        ),
        (RefundError::Signing(signing.into()).into(), "not signed"),
        (
            RefundError::Signing(kept()).into(),
            "not signed; the action was not aborted",
        ),
        (
            RefundError::KeyDerivation(debug()).into(),
            "gave no key for it",
        ),
        (
            RefundError::CreateAction(debug()).into(),
            "did not build the refund",
        ),
        (
            RefundError::CreateAction(format!("{}; no abort was sent: words", debug())).into(),
            "did not build the refund; the action was not aborted",
        ),
        (
            RefundError::BeefConstruction(debug()).into(),
            "could not be put together",
        ),
    ];
    let unconfirmed = [
        (
            PaymentRefundError::ProcessAction {
                txid: txid(),
                debug: debug(),
            },
            "did not confirm refund abab",
        ),
        (
            RefundError::ProcessAction(debug()).into(),
            "did not confirm the refund",
        ),
        (
            PaymentRefundError::SendFailed {
                txid: txid(),
                debug: debug(),
            },
            "as failed",
        ),
        (
            PaymentRefundError::ListActions(debug()),
            "not one this door",
        ),
    ];
    let owed = owed
        .into_iter()
        .map(|(err, why)| (err, why, "could not be paid", "payment.refund_owed"));
    let unconfirmed = unconfirmed
        .into_iter()
        .map(|(err, why)| (err, why, "not confirmed", "payment.refund_unconfirmed"));
    for (err, why, told, logged) in owed.chain(unconfirmed) {
        let shop = Shop::new(&coin);
        let payment = shop.payment(&[&coin], 137).await;
        shop.wallet.refund_fails.replace(Some(err));
        let answer = shop.sell(Some(payment.again()), Err("failed".into())).await;
        assert_eq!(
            refused(&answer),
            is(500, "ERR_SERVICE_FAILED_REFUND_FAILED")
        );
        assert_eq!(answer.body["owed_sats"], 114);
        assert_eq!(answer.body["txid"], payment.txid());
        assert!(answer.body.get("retryable").is_none());
        let text = answer.body["description"].as_str().unwrap();
        assert!(text.contains(told), "{text}");
        assert_eq!(
            events(&shop, &payment),
            ["payment.credited", "payment.work_failed", logged]
        );
        let (_, line) = lines(&shop, &payment).pop().unwrap();
        assert!(line.starts_with("114 satoshis: "), "{line}");
        assert!(line.contains(why), "{line}");
        for text in ["words", "key_id", "cHJlZml4", "c3VmZml4"] {
            assert!(!line.contains(text), "{line}");
            assert!(!answer.body.to_string().contains(text), "{answer:?}");
        }
        assert_eq!(
            line.contains("the action was not aborted"),
            why.contains("the action was not aborted"),
            "{line}"
        );
        lines_are_bounded();
        assert_eq!(shop.pay(&payment).await.status, 409);
        assert_eq!(shop.wallet.refunds.borrow().len(), 1);
    }
}

#[tokio::test]
async fn what_the_storage_server_answered_a_payment_is_logged_by_its_kind() {
    let coin = coin(OP_TRUE);
    let long = || "words\n".repeat(20_000);
    let refused = |code: &str| {
        let data = json!({"code": code, "message": long()});
        Err(json!({"code": -32602, "message": long(), "data": data}))
    };
    for (says, why) in [
        (
            Ok(json!({"accepted": false, "log": long()})),
            "the storage server answered without a credit",
        ),
        (
            refused("ERR_SPEND_REFUSED"),
            "the storage server answered error -32602 (ERR_SPEND_REFUSED)",
        ),
        (refused("words"), "the storage server answered error -32602"),
        (
            Err(json!({"message": long()})),
            "the storage server answered an error",
        ),
        (
            Err(Value::Null),
            "the storage server gave no answer this service can read",
        ),
    ] {
        let shop = Shop::new(&coin);
        let payment = shop.payment(&[&coin], PRICE).await;
        shop.wallet_says(says);
        let answer = shop.pay(&payment).await;
        assert_eq!(answer.status, 503);
        assert!(!answer.body.to_string().contains("words"), "{answer:?}");
        let last = lines(&shop, &payment).pop().unwrap();
        assert_eq!(last, ("payment.unconfirmed".into(), why.into()));
        lines_are_bounded();
    }
}

#[tokio::test]
async fn the_error_of_the_work_is_one_bounded_line() {
    let coin = coin(OP_TRUE);
    let shop = Shop::new(&coin);
    let payment = shop.payment(&[&coin], PRICE).await;
    let failed = Err("upstream\nfailed ".repeat(10_000));
    shop.sell(Some(payment.again()), failed).await;
    let (event, detail) = lines(&shop, &payment).remove(1);
    assert_eq!(event, "payment.work_failed");
    assert!(detail.starts_with("upstream failed "), "{detail}");
    lines_are_bounded();
}

#[tokio::test]
async fn a_fault_of_this_service_is_logged_by_its_kind() {
    let words = || "words\n".repeat(20_000);
    for (err, line) in [
        (
            PaymentVerifyError::NoHeaderService,
            "payment.misconfigured no header service is set: HEADERS or CHAINTRACKS_URL",
        ),
        (
            PaymentVerifyError::BadWorkLimit { value: words() },
            "payment.misconfigured PAYMENT_WORK_LIMIT is not a whole number above zero",
        ),
        (
            PaymentVerifyError::KeyDerivation(words()),
            "payment.misconfigured SERVER_PRIVATE_KEY gives no key",
        ),
        (
            PaymentVerifyError::Source(words()),
            "payment.misconfigured the payment's bytes could not be read",
        ),
        (
            PaymentVerifyError::Unverifiable {
                reason: UnverifiableReason::HeaderLookupFailed {
                    height: 7,
                    reason: words(),
                },
            },
            "payment.header_service no answer for height 7",
        ),
        (
            PaymentVerifyError::Unverifiable {
                reason: UnverifiableReason::MiningContextUnavailable {
                    offset: 1,
                    txid: "ab".repeat(32),
                    input: None,
                    check: words(),
                },
            },
            "payment.header_service no chain tip was named",
        ),
    ] {
        let answer = refusal(&err);
        assert!(!answer.body.to_string().contains("words"), "{answer:?}");
        assert_eq!(last_line(), line);
    }

    let coin = coin(OP_TRUE);
    let shop = Shop::new(&coin);
    let payment = shop.payment(&[&coin], PRICE).await;
    shop.claims.fail(true);
    shop.pay(&payment).await;
    assert_eq!(
        last_line(),
        "payment.ledger_unavailable CLAIMS did not take a claim: are its migrations applied?"
    );
}

#[test]
fn a_buyer_is_told_what_does_not_hold_in_this_doors_words() {
    let words = || "words ".repeat(20_000);
    let id = || "ab".repeat(32);
    let unverifiable = |reason| PaymentVerifyError::Unverifiable { reason };
    for (err, told) in [
        (
            PaymentVerifyError::WrongScript {
                expected: words(),
                actual: words(),
            },
            "does not pay this service's key",
        ),
        (
            PaymentVerifyError::Underpaid {
                satoshis: 5,
                required: 9,
            },
            "holds 5 satoshis, and the price is 9",
        ),
        (
            PaymentVerifyError::RootMismatch {
                height: 7,
                root: words(),
            },
            "at height 7 does not match the block header",
        ),
        (
            unverifiable(UnverifiableReason::InvalidBeef {
                offset: 12,
                kind: "Truncated".into(),
                reason: words(),
            }),
            "is invalid at byte 12",
        ),
        (
            unverifiable(UnverifiableReason::SpendRefused {
                offset: 1,
                txid: id(),
                input: Some(3),
                why: words(),
            }),
            "input 3 of transaction abab",
        ),
        (
            unverifiable(UnverifiableReason::WorkNotJudged {
                offset: 1,
                txid: id(),
                input: None,
                cause: words(),
            }),
            "once transaction abab",
        ),
        (
            unverifiable(UnverifiableReason::NotJudged {
                offset: 1,
                txid: id(),
                input: Some(3),
                cause: "other",
                detail: words(),
            }),
            "(other)",
        ),
        (
            unverifiable(UnverifiableReason::MalformedTransaction(words())),
            "could not be read",
        ),
        (
            unverifiable(UnverifiableReason::KeyDerivation(words())),
            "identity key",
        ),
    ] {
        let answer = refusal(&err);
        assert_eq!(
            (answer.status, answer.body["code"].as_str().unwrap()),
            err.response_class()
        );
        refused(&answer);
        let text = answer.body["description"].as_str().unwrap();
        assert!(text.contains(told), "{text}");
        assert!(!answer.body.to_string().contains("words"), "{told}");
    }
}

/// Every file under `src/`, read whole.
fn sources(dir: &std::path::Path) -> Vec<String> {
    let entries = std::fs::read_dir(dir).unwrap().map(|entry| entry.unwrap());
    entries
        .flat_map(|entry| match entry.path() {
            path if path.is_dir() => sources(&path),
            path => vec![std::fs::read_to_string(path).unwrap()],
        })
        .collect()
}

// Joined here, so that this file does not name them itself.
const ISSUE: &str = concat!("issue_", "refund");
const PAYOUT: &str = concat!("issue_", "refund_from_payment");
const ACTIONS: [&str; 3] = [
    concat!("create_", "action"),
    concat!("sign_", "action"),
    concat!("process_", "action"),
];

/// What `src/` may name of the adapter's `refund` module: what the one payout
/// call needs, and the derivation these tests compare with.
const REFUND_NAMES: [&str; 9] = [
    PAYOUT,
    "largest_full_refund",
    "payment_refund_fee",
    "recover_refund",
    "refund_derivation",
    "PaymentOutpoint",
    "PaymentRefundError",
    "RefundError",
    "RefundInfo",
];

/// The words and signs of `source`, without its comment lines; `::` is one.
fn tokens(source: &str) -> Vec<&str> {
    let code = source.lines().filter(|line| !line.trim().starts_with("//"));
    let mut found = Vec::new();
    for mut rest in code.map(str::trim_start) {
        while let Some(first) = rest.chars().next() {
            let word = |c: char| c.is_alphanumeric() || c == '_';
            let end = match first {
                _ if word(first) => rest.find(|c| !word(c)).unwrap_or(rest.len()),
                _ if rest.starts_with("::") => 2,
                _ => first.len_utf8(),
            };
            found.push(&rest[..end]);
            rest = rest[end..].trim_start();
        }
    }
    found
}

/// What in `source` names a payout other than the one, or could give one
/// another name.
fn other_payouts(source: &str) -> Vec<String> {
    let tokens = tokens(source);
    let mut found = Vec::new();
    let mut importing = false;
    for (i, token) in tokens.iter().enumerate() {
        let rest = &tokens[i + 1..];
        match *token {
            "use" => {
                importing = i == 0 || [";", "{", "}", "]", ")", "pub"].contains(&tokens[i - 1])
            }
            ";" => importing = false,
            "refund" if rest.first() == Some(&"::") => {
                // A group whole, or one name with what follows it: `as` is no name.
                let group = rest.get(1) == Some(&"{");
                let word = |token: &str| token == "*" || token.starts_with(char::is_alphabetic);
                let named = rest[1..]
                    .iter()
                    .skip(group.into())
                    .take_while(|token| match group {
                        true => **token != "}",
                        false => word(token),
                    });
                let other = named.filter(|name| **name != "," && !REFUND_NAMES.contains(name));
                found.extend(other.map(|name| format!("{token}::{name}")));
            }
            "refund" if importing => found.push("the refund module".into()),
            PAYOUT => {}
            name if name.starts_with(ISSUE) => found.push(name.into()),
            name if ACTIONS.iter().any(|action| name.starts_with(action)) => {
                found.push(name.into());
            }
            _ => {}
        }
    }
    found
}

#[test]
fn the_one_payout_call_spends_the_payments_own_output() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut named = Vec::new();
    for source in sources(&src) {
        assert_eq!(other_payouts(&source), [""; 0]);
        let tokens = tokens(&source);
        let pairs = tokens.windows(2).filter(|pair| pair[0] == PAYOUT);
        named.extend(pairs.map(|pair| pair[1].to_string()));
    }
    // Its import, and its one call.
    assert_eq!(named, [",", "("]);
}

#[test]
fn another_payout_is_found_whatever_name_it_is_given() {
    // In capitals here, so that this file does not hold them itself.
    for source in [
        "USE ADAPTER::REFUND::ISSUE_REFUND AS PAY;",
        "USE ADAPTER::{REFUND::{REFUNDINFO, ISSUE_REFUND AS PAY}, CORE};",
        "USE ADAPTER::REFUND::ISSUE_REFUND_FROM_PAYMENT AS PAY;",
        "USE ADAPTER::REFUND::{\n    RECOVER_REFUND,\n    ISSUE_REFUND_FROM_PAYMENT AS PAY,\n};",
        "USE ADAPTER::REFUND::ISSUE_REFUND_WITH_OPTIONS;",
        "USE ADAPTER::REFUND::ISSUE_REFUND_FROM_PAYMENT_WITH_SPEND;",
        "USE ADAPTER::REFUND::SIGNER;",
        "USE ADAPTER::REFUND::*;",
        "USE ADAPTER::REFUND::RECOVER_REFUND AS READ;",
        "USE ADAPTER::REFUND;",
        "USE ADAPTER::REFUND AS MONEY;",
        "USE ADAPTER::{REFUND AS MONEY, CORE};",
        "USE ADAPTER::REFUND::{SELF AS MONEY};",
        "LET PAY = ADAPTER::REFUND::ISSUE_REFUND;",
        "ADAPTER::REFUND::ISSUE_REFUND::<> (KEY)",
        "WALLET.CREATE_ACTION(ARGS)",
    ] {
        let source = source.to_lowercase();
        assert_ne!(other_payouts(&source), [""; 0], "{source}");
    }
    for source in [
        "USE ADAPTER::{REFUND::{RECOVER_REFUND, LARGEST_FULL_REFUND}, CORE AS C};",
        "WALLET.REFUND(BUYER, PAID, SATOSHIS)",
        "// USE THE REFUND AS SENT;",
    ] {
        let source = source.to_lowercase();
        assert_eq!(other_payouts(&source), [""; 0], "{source}");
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
        let down = RefundError::CreateAction("down".into()).into();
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

    /// How the stand-in storage server answers a refund.
    #[derive(Default, PartialEq)]
    enum Refunding {
        #[default]
        Sends,
        LosesTheAnswer,
        /// Its refusal of the payment's output as an input, with this reason.
        Refuses(&'static str),
        /// It adds a second coin of the wallet's and a charge of its own.
        AddsACoin,
        /// It adds a charge of its own.
        AddsACharge,
    }

    /// A stand-in for the storage server at `STORAGE_URL`: the adapter's own
    /// client calls it, and each of its answers is signed. The agent's wallet
    /// there holds `paid`, the payment, and a refund built there pays a fee of 23.
    #[derive(Default)]
    struct Storage {
        refunding: Refunding,
        paid: RefCell<Option<Payment>>,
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

        /// The payment's transaction, and the BEEF it came in.
        fn paid(&self) -> (Transaction, Beef) {
            let paid = self.paid.borrow();
            let paid = paid.as_ref().unwrap();
            let beef = Beef::from_binary(&paid.transaction[36..]).unwrap();
            let id = bsv_sdk::Txid::from_hex(&paid.txid()).unwrap();
            let tx = beef.find_txid(id).unwrap().tx().unwrap().clone();
            (tx, beef)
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
            let mut refusal = None;
            let result = match method.as_str() {
                "findOrInsertUser" => json!({"userId": 1}),
                "internalizeAction" => json!({"accepted": true}),
                "createAction" => match self.refunding {
                    Refunding::Refuses(reason) => {
                        refusal = Some(json!({"code": -32602, "message": "refused", "data": {
                            "code": "ERR_INPUT_UNAVAILABLE",
                            "reason": reason,
                            "outpoint": args["inputs"][0]["outpoint"]
                        }}));
                        Value::Null
                    }
                    _ => self.build(args),
                },
                "abortAction" => json!({"aborted": args["reference"] == "ref"}),
                "processAction" => {
                    let raw: Vec<u8> = serde_json::from_value(args["rawTx"].clone()).unwrap();
                    let sent = Transaction::from_binary(&raw).unwrap();
                    self.sent.borrow_mut().push(sent);
                    if self.refunding == Refunding::LosesTheAnswer {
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
            let mut answer = json!({"jsonrpc": "2.0", "id": asked["id"]});
            match refusal {
                Some(error) => answer["error"] = error,
                None => answer["result"] = result,
            }
            sign_json_response(&answer, 200, &[], &session).unwrap()
        }

        /// The action for the one output asked, spending the one input named.
        fn build(&self, args: &Value) -> Value {
            self.labels.replace(args["labels"].clone());
            let (tx, beef) = self.paid();
            let named = args["inputs"].as_array().unwrap();
            assert_eq!(named.len(), 1);
            assert_eq!(named[0]["outpoint"], format!("{}.0", tx.txid()));
            assert_eq!(args["options"]["namedInputsOnly"], true);
            let paid = self.paid.borrow();
            let paid = paid.as_ref().unwrap();
            let held = tx.outputs()[0].satoshis.unwrap();
            let asked = &args["outputs"][0];
            assert_eq!(asked["satoshis"], held - 23);
            let mut inputs = vec![json!({
                "vin": 0,
                "sourceTxid": tx.txid().to_string(),
                "sourceVout": 0,
                "sourceSatoshis": held,
                "sourceLockingScript": tx.outputs()[0].locking_script.to_hex(),
                "unlockingScriptLength": 106,
                "providedBy": "storage",
                "type": "P2PKH",
                "derivationPrefix": paid.prefix,
                "derivationSuffix": paid.suffix,
                "senderIdentityKey": key(2).public_key().to_hex()
            })];
            let mut outputs = vec![
                json!({"vout": 0, "satoshis": asked["satoshis"], "lockingScript": asked["lockingScript"], "providedBy": "you"}),
            ];
            if self.refunding == Refunding::AddsACoin {
                let mut coin = inputs[0].clone();
                coin["vin"] = 1.into();
                coin["sourceTxid"] = "22".repeat(32).into();
                inputs.push(coin);
            }
            if matches!(
                self.refunding,
                Refunding::AddsACoin | Refunding::AddsACharge
            ) {
                outputs.push(json!({"vout": 1, "satoshis": 50, "lockingScript": "51", "providedBy": "storage", "purpose": "storage-commission"}));
            }
            json!({
                "reference": "ref",
                "version": 1,
                "lockTime": 0,
                "derivationPrefix": "c2VydmVy",
                "inputs": inputs,
                "outputs": outputs,
                "inputBeef": beef.clone().to_binary().unwrap()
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
            let (coin, _) = self.paid();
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
    /// it ships with, then presents the payment again. The first answer, and its
    /// last line in the log.
    async fn refund_at(storage: &Storage) -> (Answer, (String, String)) {
        let coin = coin(OP_TRUE);
        let shop = Shop::new(&coin);
        let payment = shop.payment(&[&coin], 137).await;
        storage.paid.replace(Some(payment.again()));
        let door = Door {
            key: &shop.key,
            buyer: &shop.buyer,
            price: PRICE,
            work_limit: None,
            headers: &shop.headers,
            claims: Claims(&shop.claims),
            wallet: StorageWallet { key: &shop.key },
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

    /// The one refund sent spends the payment's output 0 and nothing else, and
    /// pays the buyer the payment less the fee. Its derivation is the one the
    /// README finds a receipt by: that of the payment's txid and output 0.
    fn refunded_from_the_payment(storage: &Storage, answer: &Answer, line: (String, String)) {
        assert_eq!(answer.body["code"], "ERR_SERVICE_FAILED_REFUND_ISSUED");
        let refund = &answer.body["refund"];
        let half = |name: &str| refund[name].as_str().unwrap().to_string();
        let paid = answer.body["txid"].as_str().unwrap();
        let derivation = refund_derivation(&PaymentOutpoint {
            txid: paid.into(),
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
        let (inputs, outputs) = (sent[0].inputs(), sent[0].outputs());
        assert_eq!((inputs.len(), outputs.len()), (1, 1));
        assert_eq!(inputs[0].get_source_txid().unwrap().to_string(), paid);
        assert_eq!(inputs[0].source_output_index, 0);
        assert_eq!(outputs[0].satoshis, Some(114));
        assert_eq!(outputs[0].locking_script.to_hex(), lock.unwrap());
        assert_eq!(refund["satoshis"], 114);
        assert_eq!(half("txid"), sent[0].txid().to_string());
        let detail = format!("{} 114 satoshis fee=23", half("txid"));
        assert_eq!(line, ("payment.refunded".into(), detail));
    }

    #[wasm_bindgen_test]
    async fn a_refund_spends_the_payments_own_output_and_is_sent_once() {
        let storage = Storage::default().serve();
        let (answer, line) = refund_at(&storage).await;
        refunded_from_the_payment(&storage, &answer, line);
    }

    #[wasm_bindgen_test]
    async fn a_refund_whose_answer_was_lost_is_recovered_from_its_payment() {
        let storage = Storage {
            refunding: Refunding::LosesTheAnswer,
            ..Default::default()
        };
        let storage = storage.serve();
        let (answer, line) = refund_at(&storage).await;
        assert!(storage.asked("listActions") > 0);
        refunded_from_the_payment(&storage, &answer, line);
    }

    #[wasm_bindgen_test]
    async fn a_refund_the_payments_output_cannot_pay_is_owed_and_nothing_is_signed() {
        for (refunding, aborts, why) in [
            (
                Refunding::Refuses("sourcePending"),
                0,
                "the payment output is unavailable (sourcePending)",
            ),
            (
                Refunding::Refuses("spent"),
                0,
                "the payment output is unavailable (spent)",
            ),
            (
                Refunding::AddsACoin,
                1,
                "the action the storage server built is not this refund, and was not signed",
            ),
            (
                Refunding::AddsACharge,
                1,
                "the action the storage server built is not this refund, and was not signed",
            ),
        ] {
            let storage = Storage {
                refunding,
                ..Default::default()
            };
            let storage = storage.serve();
            let (answer, line) = refund_at(&storage).await;
            let code = "ERR_SERVICE_FAILED_REFUND_FAILED";
            assert_eq!(refused(&answer), is(500, code));
            assert_eq!(answer.body["owed_sats"], 114);
            assert!(storage.sent.borrow().is_empty());
            assert_eq!(storage.asked("processAction"), 0);
            assert_eq!(storage.asked("abortAction"), aborts);
            let detail = format!("114 satoshis: {why}");
            assert_eq!(line, ("payment.refund_owed".into(), detail));
        }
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
