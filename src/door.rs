//! The paid door: one payment, checked, taken once, then served or refunded.
//!
//! [`sell`] is all a paid route calls. In order:
//!
//! 1. no payment: a 402 naming the price;
//! 2. the payment is verified against block headers, scripts run, before
//!    anything is taken;
//! 3. it is claimed in D1, bound to its quote for good;
//! 4. the wallet is asked to credit it, and only a credit goes further;
//! 5. your work runs, and is answered or refunded.
//!
//! A payment sent here is always answered as that payment: no refusal asks for
//! another one.

use bsv_middleware_cloudflare::{
    core::{node_word, SliceSource},
    middleware::payment::payment_headers,
    payment_work_limit,
    refund::{
        issue_refund_from_payment, largest_full_refund, payment_refund_fee, recover_refund,
        PaymentOutpoint, PaymentRefundError, RefundError, RefundInfo,
    },
    split_multipart_payment,
    types::BsvPayment,
    verify_brc29_payment_source_with_header_service, AuthCloudflareError, D1PrefixStore,
    HeaderService, HostHeaderService, PaymentPrefixStore, PaymentVerifyError, PrefixClaim,
    PrefixTake, StorageCallError, UnverifiableReason, VerifiedPayment, WorkerStorageClient,
};
use bsv_sdk::auth::utils::{create_nonce, verify_nonce};
use bsv_sdk::primitives::{from_base64, PrivateKey};
use bsv_sdk::wallet::ProtoWallet;
use serde_json::{json, Value};
use std::future::Future;
use worker::{
    js_sys::{Reflect, JSON},
    Env, Request,
};

use crate::AGENT_NAME;

/// The wallet storage server that holds this agent's coins.
const STORAGE_URL: &str = WorkerStorageClient::MAINNET_URL;

/// The output of a payment that pays this agent.
const PAID_OUTPUT: u32 = 0;

/// What a handler answers. `main` signs it: a handler never builds a response.
#[derive(Debug)]
pub struct Answer {
    pub status: u16,
    pub body: Value,
    pub headers: Vec<(String, String)>,
}

impl Answer {
    pub fn ok(body: Value) -> Self {
        Self {
            status: 200,
            body,
            headers: Vec::new(),
        }
    }

    pub fn error(status: u16, code: &str, description: impl Into<String>) -> Self {
        Self {
            status,
            body: json!({"status": "error", "code": code, "description": description.into()}),
            headers: Vec::new(),
        }
    }

    /// The same request, with the same payment if it carried one, may be sent
    /// again shortly.
    fn retryable(mut self) -> Self {
        self.body["retryable"] = true.into();
        self.headers.push(("Retry-After".into(), "5".into()));
        self
    }
}

/// Sell one piece of work for `price` satoshis. `work` runs only once the
/// payment is credited; its `Err` refunds the buyer, and its text goes to the
/// log, cut to a line's length, not to the buyer.
pub async fn sell<F, Fut>(
    req: &Request,
    body: Vec<u8>,
    env: &Env,
    key: &str,
    buyer: &str,
    price: u64,
    work: F,
) -> Answer
where
    F: FnOnce(Vec<u8>) -> Fut,
    Fut: Future<Output = Result<Value, String>>,
{
    let (payment, body) = match Payment::read(req, body) {
        Ok(read) => read,
        Err(answer) => return answer,
    };
    // What taking a payment needs is resolved before a price is quoted.
    let url = env.var("CHAINTRACKS_URL").ok().map(|url| url.to_string());
    let headers = match HostHeaderService::resolve(env, "HEADERS", url.as_deref()) {
        Ok(headers) => headers,
        Err(err) => return refusal(&err),
    };
    let work_limit = match payment_work_limit(env) {
        Ok(limit) => limit,
        Err(err) => return refusal(&err),
    };
    if let Err(answer) = storage_charge_cap(setting(env, "STORAGE_CHARGE_CAP").as_deref()) {
        return answer;
    }
    let claims = match env.d1("CLAIMS") {
        Ok(claims) => claims,
        Err(_) => return ledger_unavailable("no D1 database is bound as CLAIMS"),
    };
    let door = Door {
        key,
        buyer,
        price,
        work_limit,
        headers,
        claims: D1PrefixStore(&claims),
        wallet: StorageWallet { key },
    };
    door.sell(payment, || work(body)).await
}

/// The variable `name` of `wrangler.toml` as text, written there with quotes or
/// without: what is set is never read as absent.
fn setting(env: &Env, name: &str) -> Option<String> {
    let value = Reflect::get(env, &name.into()).ok()?;
    if value.is_undefined() {
        return None;
    }
    let text = value.as_string().or_else(|| {
        let written = JSON::stringify(&value).ok()?;
        written.as_string()
    });
    Some(text.unwrap_or_else(|| "not text".into()))
}

/// The storage charge cap, in satoshis. Absent or blank is no cap. A refund
/// signs no storage charge, whatever the cap is.
fn storage_charge_cap(value: Option<&str>) -> Result<Option<u64>, Answer> {
    let value = value.unwrap_or_default().trim();
    if value.is_empty() {
        return Ok(None);
    }
    let digits = value.bytes().all(|byte| byte.is_ascii_digit());
    match value.parse() {
        Ok(cap) if digits => Ok(Some(cap)),
        _ => Err(misconfigured(&format!(
            "STORAGE_CHARGE_CAP is {value:?}, not a whole number of satoshis"
        ))),
    }
}

/// A BRC-29 payment as the buyer sent it; `transaction` is its Atomic BEEF.
struct Payment {
    prefix: String,
    suffix: String,
    transaction: Vec<u8>,
}

impl Payment {
    /// The payment a request carries, in the `x-bsv-payment` header or as the
    /// part of that name in a multipart body, and the request's own body.
    fn read(req: &Request, body: Vec<u8>) -> Result<(Option<Self>, Vec<u8>), Answer> {
        let malformed = |why: String| {
            Answer::error(
                400,
                "ERR_MALFORMED_PAYMENT",
                format!("{why} Nothing was taken. If you have paid, present the same payment again, whole; do not pay again."),
            )
        };
        let split = split_multipart_payment(req, body).map_err(|err| match err {
            AuthCloudflareError::MalformedPayment(why) => malformed(why),
            _ => malformed("The request body could not be read.".into()),
        })?;
        let header = req.headers().get(payment_headers::PAYMENT).ok().flatten();
        let (prefix, suffix, transaction) = match (header, split.payment) {
            (None, None) => return Ok((None, split.body)),
            (Some(_), Some(_)) => {
                return Err(malformed(
                    "Send one payment: in the header or in the multipart body, not both.".into(),
                ))
            }
            (Some(header), None) => {
                let sent: BsvPayment = serde_json::from_str(&header).map_err(|_| {
                    malformed("The x-bsv-payment header is not a payment's JSON.".into())
                })?;
                let transaction = from_base64(&sent.transaction);
                (sent.derivation_prefix, sent.derivation_suffix, transaction)
            }
            (None, Some(part)) => {
                let encoded = String::from_utf8_lossy(part.encoded_transaction());
                let transaction = from_base64(&encoded);
                (part.prefix().into(), part.suffix().into(), transaction)
            }
        };
        let transaction = transaction
            .map_err(|_| malformed("The payment's transaction is not base64.".into()))?;
        let payment = Self {
            prefix,
            suffix,
            transaction,
        };
        Ok((Some(payment), split.body))
    }
}

/// The agent's wallet: the two calls that move coins.
trait Wallet {
    async fn take(&self, buyer: &str, payment: Payment) -> Result<Value, StorageCallError>;
    /// Pays `satoshis` back to the buyer out of the payment's own output.
    async fn refund(
        &self,
        buyer: &str,
        paid: &VerifiedPayment,
        satoshis: u64,
    ) -> Result<RefundInfo, PaymentRefundError>;
}

/// The wallet at [`STORAGE_URL`], opened with the agent's key.
struct StorageWallet<'a> {
    key: &'a str,
}

impl Wallet for StorageWallet<'_> {
    async fn take(&self, buyer: &str, payment: Payment) -> Result<Value, StorageCallError> {
        let wallet = open(self.key).map_err(|err| {
            StorageCallError::NoAnswer(AuthCloudflareError::ConfigError(err.to_string()))
        })?;
        let identity = wallet.identity_key().to_hex();
        let mut storage = WorkerStorageClient::new(wallet, STORAGE_URL);
        storage.make_available_typed().await?;
        let user = storage.find_or_insert_user_typed(&identity).await?;
        let auth = json!({"identityKey": identity, "userId": user["userId"]});
        let args = json!({
            "outputs": [{
                "outputIndex": PAID_OUTPUT,
                "protocol": "wallet payment",
                "paymentRemittance": {
                    "derivationPrefix": payment.prefix,
                    "derivationSuffix": payment.suffix,
                    "senderIdentityKey": buyer
                }
            }],
            "labels": [format!("sender:{buyer}")],
            "description": "Payment for API request"
        });
        storage
            .internalize_action_with_tx_typed(auth, args, payment.transaction)
            .await
    }

    /// One transaction whose only input is the payment's own output: the client
    /// signs no other. Its derivation follows from the payment alone, so its
    /// receipt can be rebuilt when the answer to the send is lost.
    async fn refund(
        &self,
        buyer: &str,
        paid: &VerifiedPayment,
        satoshis: u64,
    ) -> Result<RefundInfo, PaymentRefundError> {
        let payment = PaymentOutpoint {
            txid: paid.txid.clone(),
            vout: PAID_OUTPUT,
        };
        let url = Some(STORAGE_URL);
        let sent = issue_refund_from_payment(
            self.key,
            buyer,
            &payment,
            paid.satoshis,
            satoshis,
            "Refund: the service failed",
            AGENT_NAME,
            url,
        )
        .await;
        let Err(err) = sent else { return sent };
        if not_sent(&err) {
            return Err(err);
        }
        match recover_refund(self.key, buyer, &payment, url).await {
            Ok(Some(receipt)) => Ok(receipt),
            _ => Err(err),
        }
    }
}

/// Whether a refund that failed was surely not sent. An error a later version
/// of the adapter adds may have been.
fn not_sent(err: &PaymentRefundError) -> bool {
    matches!(
        err,
        PaymentRefundError::InvalidOutpoint(_)
            | PaymentRefundError::ZeroAmount
            | PaymentRefundError::AboveLargest { .. }
            | PaymentRefundError::InputUnavailable { .. }
            | PaymentRefundError::UnexpectedTemplate(_)
            | PaymentRefundError::NotSent { .. }
            | PaymentRefundError::NamedInputsShort { .. }
            | PaymentRefundError::Refund(
                RefundError::KeyDerivation(_)
                    | RefundError::CreateAction(_)
                    | RefundError::Signing(_)
                    | RefundError::BeefConstruction(_)
            )
    )
}

/// Why a refund was not paid, by its kind: numbers, txids and the adapter's
/// typed reasons, in this door's words. An error's own text can hold the
/// payment's derivation or a storage server's answer, and is never logged.
fn refund_failure(err: &PaymentRefundError) -> String {
    let (why, text) = match err {
        PaymentRefundError::InvalidOutpoint(_) => ("the payment's txid is not one".into(), ""),
        PaymentRefundError::ZeroAmount => ("a refund of zero satoshis".into(), ""),
        PaymentRefundError::AboveLargest { asked, largest } => (
            format!(
                "a refund of {asked} satoshis is above the largest for this payment, {largest}"
            ),
            "",
        ),
        PaymentRefundError::InputUnavailable { .. } => {
            let reason = err.input_unavailable_reason();
            let reason = reason.map(|reason| format!(" ({})", reason.as_str()));
            let reason = reason.unwrap_or_default();
            (format!("the payment output is unavailable{reason}"), "")
        }
        PaymentRefundError::NamedInputsShort { .. } => (
            "the payment output does not cover the refund and the fee".into(),
            "",
        ),
        PaymentRefundError::UnexpectedTemplate(text) => (
            "the action the storage server built is not this refund, and was not signed".into(),
            text.as_str(),
        ),
        PaymentRefundError::NotSent { txid, debug } => (
            format!("the signed refund {txid} did not check, and was not sent"),
            debug.as_str(),
        ),
        PaymentRefundError::ProcessAction { txid, .. } => (
            format!("the storage server did not confirm refund {txid}"),
            "",
        ),
        PaymentRefundError::SendFailed { txid, .. } => (
            format!("the storage server answered refund {txid} as failed"),
            "",
        ),
        PaymentRefundError::Refund(err) => match err {
            RefundError::KeyDerivation(_) => ("SERVER_PRIVATE_KEY gave no key for it".into(), ""),
            RefundError::CreateAction(text) => (
                "the storage server did not build the refund".into(),
                text.as_str(),
            ),
            RefundError::Signing(text) => ("the refund was not signed".into(), text.as_str()),
            RefundError::ProcessAction(_) => {
                ("the storage server did not confirm the refund".into(), "")
            }
            RefundError::BeefConstruction(_) => (
                "the refund's transaction could not be put together".into(),
                "",
            ),
        },
        _ => ("the failure is not one this door knows".into(), ""),
    };
    // The adapter says in its text alone that the action still stands.
    let stands = ["the action was not aborted", "no abort was sent"];
    if stands.iter().any(|words| text.contains(words)) {
        return format!("{why}; the action was not aborted");
    }
    why
}

/// Why the storage server gave no credit, by its kind, as [`refund_failure`].
fn storage_failure(err: &StorageCallError) -> String {
    let answer = match err {
        StorageCallError::Answered(answer) => answer,
        StorageCallError::NoAnswer(err) => {
            let why = match err {
                AuthCloudflareError::ConfigError(_) => "SERVER_PRIVATE_KEY gives no key",
                AuthCloudflareError::InvalidAuthentication(_) => {
                    "the storage server's answer is not signed as its own"
                }
                _ => "the storage server gave no answer this service can read",
            };
            return why.into();
        }
    };
    let Some(number) = answer.code else {
        return "the storage server answered an error".into();
    };
    let known = [
        "ERR_TX_REFUSED",
        node_word::SPEND_REFUSED_CODE,
        node_word::NOT_JUDGED_CODE,
        node_word::NOT_FINAL_CODE,
        node_word::IMMATURE_COINBASE_CODE,
    ];
    let code = known.iter().find(|code| answer.data_code() == Some(code));
    let code = code.map(|code| format!(" ({code})")).unwrap_or_default();
    format!("the storage server answered error {number}{code}")
}

fn open(key: &str) -> Result<ProtoWallet, PaymentVerifyError> {
    PrivateKey::from_hex(key)
        .map(|key| ProtoWallet::new(Some(key)))
        .map_err(|err| PaymentVerifyError::KeyDerivation(err.to_string()))
}

/// One buyer at the door, with everything it reaches outside itself.
struct Door<'a, H, C, W> {
    key: &'a str,
    buyer: &'a str,
    price: u64,
    work_limit: Option<u64>,
    headers: H,
    claims: C,
    wallet: W,
}

impl<H: HeaderService, C: PaymentPrefixStore, W: Wallet> Door<'_, H, C, W> {
    async fn sell<F, Fut>(&self, payment: Option<Payment>, work: F) -> Answer
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<Value, String>>,
    {
        let taken = match payment {
            None => Err(self.quote().await),
            Some(payment) => self.take(payment).await,
        };
        let paid = match taken {
            Ok(paid) => paid,
            Err(answer) => return answer,
        };
        match work().await {
            Ok(result) => {
                self.log("served", &paid.txid, &paid.satoshis.to_string());
                served(&paid, result)
            }
            Err(why) => {
                self.log("work_failed", &paid.txid, &why);
                self.give_back(&paid).await
            }
        }
    }

    async fn quote(&self) -> Answer {
        let wallet = match open(self.key) {
            Ok(wallet) => wallet,
            Err(err) => return refusal(&err),
        };
        let Ok(prefix) = create_nonce(&wallet, None, Some(AGENT_NAME)).await else {
            return Answer::error(
                503,
                "ERR_PAYMENT_UNAVAILABLE",
                "No price could be quoted just now. Send the request again.",
            )
            .retryable();
        };
        let price = self.price;
        let mut answer = Answer::error(
            402,
            "ERR_PAYMENT_REQUIRED",
            format!("Payment of {price} satoshis required to access this endpoint."),
        );
        answer.body["satoshisRequired"] = price.into();
        answer.headers = [
            (payment_headers::VERSION, "1.0".to_string()),
            (payment_headers::SATOSHIS_REQUIRED, price.to_string()),
            (payment_headers::DERIVATION_PREFIX, prefix),
            (payment_headers::TRANSPORTS, "header,multipart".to_string()),
        ]
        .map(|(name, value)| (name.to_string(), value))
        .into();
        answer
    }

    /// Verify, claim, credit. `Ok` is a credited payment, and its claim is held
    /// for good.
    async fn take(&self, payment: Payment) -> Result<VerifiedPayment, Answer> {
        let wallet = open(self.key).map_err(|err| refusal(&err))?;
        let ours = verify_nonce(&payment.prefix, &wallet, None, Some(AGENT_NAME))
            .await
            .unwrap_or(false);
        if !ours {
            return Err(Answer::error(
                400,
                "ERR_INVALID_DERIVATION_PREFIX",
                "The payment's derivation prefix is not one this service quoted. Nothing was taken. Present the same payment again with the prefix of the quote it pays; do not pay again.",
            ));
        }

        let paid = verify_brc29_payment_source_with_header_service(
            self.key,
            self.buyer,
            &payment.prefix,
            &payment.suffix,
            &mut SliceSource::new(&payment.transaction),
            PAID_OUTPUT as usize,
            self.price,
            Some(&self.headers),
            self.work_limit,
            None,
            None,
        )
        .await
        .map_err(|err| refusal(&err))?;

        let take = self
            .claims
            .take_prefix(&payment.prefix, &paid.txid, AGENT_NAME)
            .await
            .map_err(|_| {
                ledger_unavailable("CLAIMS did not take a claim: are its migrations applied?")
            })?;
        let (claim, hold) = match take {
            PrefixTake::Held { claim, hold } => (claim, hold),
            PrefixTake::NotHeld(PrefixClaim::OtherTransaction) => {
                self.log(
                    "quote_used",
                    &paid.txid,
                    &format!("{} satoshis: quote {}", paid.satoshis, payment.prefix),
                );
                return Err(Answer::error(
                    400,
                    "ERR_PAYMENT_INVALID",
                    "This quote was already used by another transaction, and a quote is paid once. Nothing was taken for this payment. Do not pay again: ask the operator of this service (`contact` in its manifest) about both payments.",
                ));
            }
            PrefixTake::NotHeld(_) => return Err(already_presented(&paid.txid)),
        };

        let answer = self.wallet.take(self.buyer, payment).await;
        let said = |word: &str| matches!(&answer, Ok(answer) if answer[word] == true);
        let merged = said("isMerge");
        // A wallet that already held the transaction credits it here only when
        // an earlier attempt at this door sent it and got no answer.
        if said("accepted") && (!merged || claim == PrefixClaim::Retaken) {
            self.log("credited", &paid.txid, &paid.satoshis.to_string());
            return Ok(paid);
        }
        if merged && claim != PrefixClaim::Retaken {
            self.log("already_held", &paid.txid, "the wallet held it before");
            return Err(already_presented(&paid.txid));
        }
        let why = match answer {
            Ok(_) => "the storage server answered without a credit".into(),
            Err(err) => storage_failure(&err),
        };
        self.log("unconfirmed", &paid.txid, &why);
        // Frees this attempt alone; the quote stays bound to this transaction.
        if self.claims.release_hold(hold).await.is_err() {
            let why = "CLAIMS did not confirm the release";
            self.log("claim_not_released", &paid.txid, why);
        }
        let mut answer = Answer::error(
            503,
            "ERR_PAYMENT_UNCONFIRMED",
            "This service could not confirm that it holds the payment, and served nothing. Present the same payment again; never pay again for this request.",
        )
        .retryable();
        answer.body["txid"] = paid.txid.into();
        Err(answer)
    }

    /// Refund a credited payment whose work failed: the payment less the network
    /// fee, out of its own output and no other coin. The payment's claim is
    /// never released after a credit, so this runs once for a payment.
    async fn give_back(&self, paid: &VerifiedPayment) -> Answer {
        let fee = payment_refund_fee();
        let satoshis = largest_full_refund(paid.satoshis);
        if satoshis == 0 {
            let why = format!(
                "the payment of {} satoshis does not cover the network fee of a refund, {fee} satoshis",
                paid.satoshis
            );
            self.log("not_refundable", &paid.txid, &why);
            return not_refunded(
                &paid.txid,
                0,
                format!("Nothing was refunded: {why}. Do not pay again for the same request: ask the operator of this service (`contact` in its manifest) about it."),
            );
        }
        let err = match self.wallet.refund(self.buyer, paid, satoshis).await {
            Ok(refund) => {
                let detail = format!("{} {} satoshis fee={fee}", refund.txid, refund.satoshis);
                self.log("refunded", &paid.txid, &detail);
                let mut answer = Answer::error(
                    500,
                    "ERR_SERVICE_FAILED_REFUND_ISSUED",
                    format!("The service failed after your payment was taken, and the payment is refunded, less the network fee of {fee} satoshis. Internalize the transaction in `refund`."),
                );
                answer.body["txid"] = paid.txid.clone().into();
                answer.body["refund"] = json!({
                    "transaction": refund.transaction,
                    "derivationPrefix": refund.derivation_prefix,
                    "derivationSuffix": refund.derivation_suffix,
                    "senderIdentityKey": refund.sender_identity_key,
                    "satoshis": refund.satoshis,
                    "txid": refund.txid,
                });
                return answer;
            }
            Err(err) => err,
        };
        let (event, state) = if not_sent(&err) {
            (
                "refund_owed",
                "The refund could not be paid now, and is owed to you.",
            )
        } else {
            // It may have been sent: never logged as one that was not.
            (
                "refund_unconfirmed",
                "The refund was started and is not confirmed, so it is still owed to you.",
            )
        };
        let why = refund_failure(&err);
        self.log(event, &paid.txid, &format!("{satoshis} satoshis: {why}"));
        not_refunded(
            &paid.txid,
            satoshis,
            format!("{state} Do not pay again: keep this signed answer and claim the refund from the operator of this service (`contact` in its manifest)."),
        )
    }

    /// One line for the operator, in the Worker's log. The README's "Settling
    /// by hand" says what each event means.
    fn log(&self, event: &str, txid: &str, detail: &str) {
        log(&format!(
            "payment.{event} txid={txid} buyer={} {detail}",
            self.buyer
        ));
    }
}

/// The answer to a credited payment whose work failed and whose refund the buyer
/// does not hold; `owed` satoshis of it are due to them.
fn not_refunded(txid: &str, owed: u64, state: String) -> Answer {
    let mut answer = Answer::error(
        500,
        "ERR_SERVICE_FAILED_REFUND_FAILED",
        format!("The service failed after your payment was taken. {state}"),
    );
    answer.body["txid"] = txid.into();
    answer.body["owed_sats"] = owed.into();
    answer
}

fn served(paid: &VerifiedPayment, result: Value) -> Answer {
    let mut answer = Answer::ok(json!({
        "status": "success",
        "result": result,
        "payment": {"satoshis_paid": paid.satoshis, "accepted": true, "txid": paid.txid}
    }));
    answer.headers = vec![
        (
            payment_headers::SATOSHIS_PAID.into(),
            paid.satoshis.to_string(),
        ),
        (payment_headers::TXID.into(), paid.txid.clone()),
    ];
    answer
}

fn already_presented(txid: &str) -> Answer {
    let mut answer = Answer::error(
        409,
        "ERR_PAYMENT_REPLAYED",
        "This payment is already being processed or was already used. It is not taken twice. Do not pay again for the same request: ask the operator of this service (`contact` in its manifest) what became of it, by its txid.",
    );
    answer.body["txid"] = txid.into();
    answer
}

fn ledger_unavailable(why: &str) -> Answer {
    log(&format!("payment.ledger_unavailable {why}"));
    Answer::error(
        503,
        "ERR_PAYMENT_UNAVAILABLE",
        "This service cannot take payments just now. Nothing was taken. If you have paid, present the same payment again; do not pay again.",
    )
    .retryable()
}

/// The answer to a payment that was not verified. Verification runs before the
/// claim and before the wallet, so nothing was taken and the quote still
/// stands. Status and code are the adapter's; every variant is named here, so
/// one a later version adds fails the build.
fn refusal(err: &PaymentVerifyError) -> Answer {
    let (status, code) = err.response_class();
    let answer = |description: String| Answer::error(status, code, description);
    match err {
        PaymentVerifyError::NoHeaderService => {
            misconfigured("no header service is set: HEADERS or CHAINTRACKS_URL")
        }
        PaymentVerifyError::BadWorkLimit { .. } => {
            misconfigured("PAYMENT_WORK_LIMIT is not a whole number above zero")
        }
        PaymentVerifyError::KeyDerivation(_) => misconfigured("SERVER_PRIVATE_KEY gives no key"),
        PaymentVerifyError::Source(_) => misconfigured("the payment's bytes could not be read"),
        PaymentVerifyError::Unverifiable { reason } if reason.is_server_side() => {
            let why = match reason {
                UnverifiableReason::HeaderLookupFailed { height, .. } => {
                    format!("no answer for height {height}")
                }
                _ => "no chain tip was named".into(),
            };
            log(&format!("payment.header_service {why}"));
            answer("The payment could not be checked against block headers just now. Nothing was taken and the price stands. Present the same payment again shortly; do not pay again.".into())
                .retryable()
        }
        PaymentVerifyError::Unverifiable { reason } => unverified(err, reason),
        PaymentVerifyError::RootMismatch { height, .. } => answer(format!("The payment's merkle proof at height {height} does not match the block header. Nothing was taken. Present the same payment again with a current merkle proof; do not pay again.")),
        PaymentVerifyError::WrongScript { .. } => answer(format!("The payment's output {PAID_OUTPUT} does not pay this service's key for this quote. Nothing was taken. {ASK_OPERATOR}")),
        PaymentVerifyError::Underpaid { satoshis, required } => answer(format!("The payment's output holds {satoshis} satoshis, and the price is {required}. Nothing was taken. {ASK_OPERATOR}")),
    }
}

/// This service's own fault: a setting it cannot take a payment with.
fn misconfigured(why: &str) -> Answer {
    log(&format!("payment.misconfigured {why}"));
    Answer::error(
        500,
        "ERR_SERVER_MISCONFIGURED",
        "This service is not set up to take payments: its operator has to fix it. Nothing was taken. If you have paid, present the same payment again once it is fixed; do not pay again.",
    )
}

const ASK_OPERATOR: &str = "Do not pay again on this answer: keep this payment, with its derivation prefix and suffix, and ask the operator of this service (`contact` in its manifest).";

/// What does not hold in a payment, or was not judged, in this door's words
/// where the reason carries another's text.
fn found(reason: &UnverifiableReason) -> String {
    let script = |txid: &str, input: &Option<u32>| match input {
        Some(input) => format!("input {input} of transaction {txid}"),
        None => format!("transaction {txid}"),
    };
    match reason {
        UnverifiableReason::InvalidBeef { offset, kind, .. } => {
            format!("The payment's BEEF is invalid at byte {offset} ({kind})")
        }
        UnverifiableReason::SpendRefused { txid, input, .. } => {
            let spend = script(txid, input);
            format!("The payment does not hold: {spend} does not spend its coin")
        }
        UnverifiableReason::WorkNotJudged { txid, input, .. } => {
            let spend = script(txid, input);
            format!("Not judged: {spend} needs more work than this service does for a payment, which is no verdict on it. Present the same payment again once transaction {txid} is mined, with its merkle proof; do not pay again")
        }
        UnverifiableReason::NotJudged {
            txid, input, cause, ..
        } => {
            let spend = script(txid, input);
            format!("Not judged ({cause}): {spend}. This is no verdict on the payment; do not pay again")
        }
        UnverifiableReason::MalformedTransaction(_) => {
            "The payment's transaction could not be read".into()
        }
        UnverifiableReason::KeyDerivation(_) => {
            "The sender's identity key gives no key to check the payment with".into()
        }
        // Numbers, txids and the adapter's fixed words.
        UnverifiableReason::MemoryNotJudged { .. }
        | UnverifiableReason::SizeNotJudged { .. }
        | UnverifiableReason::NoTransaction
        | UnverifiableReason::OutputMissing { .. }
        | UnverifiableReason::NoProof { .. }
        | UnverifiableReason::NotAtomic => reason.to_string(),
        _ => "The payment could not be verified".into(),
    }
}

/// A payment that is not proven good: either this service did not judge it
/// (413 and 422, no verdict on the payment), or what was sent does not hold.
fn unverified(err: &PaymentVerifyError, reason: &UnverifiableReason) -> Answer {
    let (status, code) = err.response_class();
    let node = reason.node_answer();
    let advice = if reason.is_size_decline() || reason.is_memory_decline() {
        // The reason's text says when to present the payment again.
        "Nothing was taken.".into()
    } else if let Some(node) = &node {
        match node.code {
            _ if reason.is_work_decline() => "Nothing was taken.".into(),
            node_word::NOT_JUDGED_CODE => format!("Nothing was taken. Present the same payment again once transaction {} is mined, with its merkle proof.", node.txid),
            node_word::NOT_FINAL_CODE => "Nothing was taken. Present the same payment again once its lock time has passed; do not pay again.".into(),
            node_word::IMMATURE_COINBASE_CODE => "Nothing was taken. Present the same payment again once the coinbase it spends is mature; do not pay again.".into(),
            _ => format!("Nothing was taken. {ASK_OPERATOR}"),
        }
    } else {
        "Nothing was taken. Present the same payment again, whole, as the wallet's createAction returned it; do not pay again.".into()
    };
    let reason_text = found(reason);
    let text = reason_text.trim_end_matches('.');
    let mut answer = Answer::error(status, code, format!("{text}. {advice}"));
    if let Some(Value::Object(limit)) = err
        .memory_decline_body()
        .or_else(|| err.size_decline_body())
    {
        for (name, value) in limit {
            if name != "code" && name != "description" {
                answer.body[name] = value;
            }
        }
    } else if let Some(node) = node {
        if reason.is_work_decline() {
            answer.body["txid"] = node.txid.into();
            answer.body["input"] = node.input.into();
        } else {
            answer.body["data"] = node.data();
        }
    }
    answer
}

/// The most characters of one line of the log.
const LINE: usize = 512;

/// Every line of the door's leaves here: one line, of at most [`LINE`]
/// characters.
fn log(line: &str) {
    let line: String = line.chars().take(LINE).collect();
    let line = line.replace(char::is_control, " ");
    #[cfg(test)]
    tests::LOGGED.with_borrow_mut(|lines| lines.push(line.clone()));
    #[cfg(target_arch = "wasm32")]
    worker::console_log!("{line}");
    #[cfg(not(any(test, target_arch = "wasm32")))]
    let _ = line;
}

#[cfg(test)]
#[path = "door_tests.rs"]
mod tests;
