//! BSV agent template: a Cloudflare Worker that sells work for BSV micropayments.
//!
//! - `GET  /`, `/health`           status and build (public)
//! - `GET  /.well-known/x402-info` what this agent sells, and its identity (public)
//! - `POST /.well-known/auth`      BRC-31 handshake (the middleware's)
//! - `POST /free`                  authenticated greeting
//! - `POST /paid`                  authenticated, paid: [`paid_work`]
//!
//! To sell your own work, replace the body of [`paid_work`], set
//! [`PAID_ENDPOINT_PRICE`] and [`OPERATOR_CONTACT`], and describe the route in
//! [`manifest`]. The payment itself is `door.rs`.

use bsv_middleware_cloudflare::{
    add_cors_headers, init_panic_hook,
    middleware::{
        auth::handle_cors_preflight, process_auth, sign_json_response, AuthMiddlewareOptions,
        AuthResult, AuthSession,
    },
    AuthCloudflareError,
};
use bsv_sdk::primitives::PrivateKey;
use bsv_sdk::wallet::ProtoWallet;
use door::Answer;
use serde_json::{json, Value};
use worker::*;

mod door;
mod health;

/// Your agent's name, in the manifest and in the ledger.
const AGENT_NAME: &str = "bsv-agent-template";
const _: () = assert!(
    is_ledger_label(AGENT_NAME),
    "AGENT_NAME labels rows of the ledger: no `#`, no control character"
);

/// Where a buyer asks you about a payment: an address or a URL you read. It is
/// `contact` in the manifest, and the answers of the paid route point there.
const OPERATOR_CONTACT: &str = "operator@agent.example";

/// Price of `/paid` in satoshis.
const PAID_ENDPOINT_PRICE: u64 = 100;
const _: () = assert!(PAID_ENDPOINT_PRICE > 0, "a paid route has a price");

/// YOUR WORK GOES HERE. It runs once the buyer's payment is credited, with the
/// body of their request. `Ok` is what they bought. `Err` refunds them the
/// payment less the network fee; its text goes to your log, cut to fit a line.
/// Do not put the request's own text in it: that log is what you settle
/// payments from. Return `Err`, do not panic: a panic ends the request with no
/// answer and no refund.
///
/// This example answers the deployment's `PAID_MESSAGE`, and fails without one.
async fn paid_work(env: &Env, _request: Vec<u8>) -> std::result::Result<Value, String> {
    let message = env
        .var("PAID_MESSAGE")
        .map_err(|_| "PAID_MESSAGE is not set")?;
    Ok(json!({ "message": message.to_string() }))
}

/// Whether the adapter's ledger takes `name` as the label of its rows.
const fn is_ledger_label(name: &str) -> bool {
    let bytes = name.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        // U+0080 to U+009F, the other control characters, are 0xC2 and a byte below 0xA0.
        let wide = bytes[i] == 0xC2 && bytes[i + 1] < 0xA0;
        if bytes[i] == b'#' || bytes[i].is_ascii_control() || wide {
            return false;
        }
        i += 1;
    }
    true
}

/// Authenticated, no payment: `buyer` is the caller's identity key.
fn free(buyer: &str) -> Answer {
    Answer::ok(json!({
        "message": "Hello! You are authenticated.",
        "your_identity": buyer,
        "authenticated": true
    }))
}

#[event(fetch)]
pub async fn main(req: Request, env: Env, _ctx: Context) -> Result<Response> {
    init_panic_hook();
    if req.method() == Method::Options {
        return handle_cors_preflight();
    }
    if req.method() == Method::Get {
        let public = match req.path().as_str() {
            "/" | "/health" => Some(json!({
                "status": "ok",
                "service": AGENT_NAME,
                "build": health::build_json()
            })),
            "/.well-known/x402-info" => Some(manifest(&server_key(&env)?)?),
            _ => None,
        };
        if let Some(body) = public {
            return Ok(add_cors_headers(Response::from_json(&body)?));
        }
    }

    // The middleware answers the handshake and refuses a request it cannot
    // authenticate; everything after it knows who is asking.
    let key = server_key(&env)?;
    let options = AuthMiddlewareOptions {
        server_private_key: key.clone(),
        allow_unauthenticated: false,
        session_ttl_seconds: 3600,
        ..Default::default()
    };
    let (caller, req, session, body) = match process_auth(req, &env, &options)
        .await
        .map_err(|err| Error::from(sign_in_failure(&err)))?
    {
        AuthResult::Response(response) => return Ok(response),
        AuthResult::Authenticated {
            context,
            request,
            session: Some(session),
            body,
        } => (context.identity_key, request, session, body),
        AuthResult::Authenticated { session: None, .. } => {
            return Err("an authenticated request has no session".into())
        }
    };

    let answer = match req.path().as_str() {
        "/free" => free(&caller),
        "/paid" => {
            door::sell(
                &req,
                body,
                &env,
                &key,
                &caller,
                PAID_ENDPOINT_PRICE,
                |request| paid_work(&env, request),
            )
            .await
        }
        _ => Answer::error(404, "NOT_FOUND", "Unknown endpoint"),
    };
    sign(&answer, &session)
}

/// Every answer to an authenticated caller leaves here, signed.
fn sign(answer: &Answer, session: &AuthSession) -> Result<Response> {
    sign_json_response(&answer.body, answer.status, &answer.headers, session)
        .map_err(|_| Error::from("an answer could not be signed"))
}

/// Why the middleware could not check who is asking, by its kind: an error's own
/// text is never logged.
fn sign_in_failure(err: &AuthCloudflareError) -> &'static str {
    match err {
        AuthCloudflareError::ConfigError(_) => {
            "sign-in is not set up: check the AUTH_SESSIONS binding and SERVER_PRIVATE_KEY"
        }
        AuthCloudflareError::KvError(_) => "AUTH_SESSIONS did not answer",
        _ => "a sign-in could not be checked",
    }
}

fn server_key(env: &Env) -> Result<String> {
    env.secret("SERVER_PRIVATE_KEY")
        .map(|key| key.to_string())
        .map_err(|_| Error::from("SERVER_PRIVATE_KEY is not set"))
}

/// What this agent sells, for clients that discover it. Update it with every
/// endpoint you add, remove or change.
fn manifest(server_key: &str) -> Result<Value> {
    let key = PrivateKey::from_hex(server_key)
        .map_err(|_| Error::from("SERVER_PRIVATE_KEY gives no key"))?;
    let server_identity = ProtoWallet::new(Some(key)).identity_key().to_hex();
    Ok(json!({
        "name": AGENT_NAME,
        "description": "BSV agent template with BRC-31 authentication and BRC-29 micropayments. Fork this to build your own paid API agent.",
        "contact": OPERATOR_CONTACT,
        "serverIdentityKey": server_identity,
        "authProtocol": "brc-31",
        "authEndpoint": "/.well-known/auth",
        "capabilities": {
            "auth": "brc-31",
            "payment": "brc-29",
            "paymentTransports": ["header", "multipart"],
            "refunds": true,
            "refundProtocol": "brc-29",
            "refundFormat": {
                "transaction": "string (base64 AtomicBEEF)",
                "derivationPrefix": "string (base64 SHA-256 of 'bsv-middleware refund v1 prefix <txid>.0', <txid> being the payment's; not a nonce)",
                "derivationSuffix": "string (base64 SHA-256 of 'bsv-middleware refund v1 suffix <txid>.0', <txid> being the payment's; not random)",
                "senderIdentityKey": "string (66-char hex compressed pubkey)",
                "satoshis": "integer (amount refunded: the payment less the network fee)",
                "txid": "string (64-char hex transaction ID)"
            },
            "refundInternalization": {
                "protocol": "wallet payment",
                "outputIndex": 0,
                "method": "internalizeAction",
                "note": "Client decodes base64 AtomicBEEF, calls wallet internalizeAction with paymentRemittance."
            }
        },
        "endpoints": [
            {
                "path": "/",
                "method": "GET",
                "auth": false,
                "payment": null,
                "description": "Health check. Returns server status.",
                "input": null,
                "output": {
                    "contentType": "application/json",
                    "schema": { "status": "string", "service": "string", "build": { "lib_rev": "string", "dirty": "boolean", "built_at": "string (hourly UTC RFC3339)", "crates": "object (crate names to versions)" } }
                },
                "delivery": "instant"
            },
            {
                "path": "/health",
                "method": "GET",
                "auth": false,
                "payment": null,
                "description": "Health check with build provenance. Alias of /.",
                "input": null,
                "output": {
                    "contentType": "application/json",
                    "schema": { "status": "string", "service": "string", "build": { "lib_rev": "string", "dirty": "boolean", "built_at": "string (hourly UTC RFC3339)", "crates": "object (crate names to versions)" } }
                },
                "delivery": "instant"
            },
            {
                "path": "/free",
                "method": "POST",
                "auth": true,
                "payment": null,
                "description": "Authenticated endpoint that echoes back your identity. No payment required. Use this to verify your BRC-31 authentication is working.",
                "input": {
                    "contentType": "application/json",
                    "schema": null,
                    "description": "Any JSON body or empty. The body content is not used."
                },
                "output": {
                    "contentType": "application/json",
                    "schema": {
                        "authenticated": "boolean (always true)",
                        "message": "string",
                        "your_identity": "string (66-char hex compressed public key)"
                    },
                    "description": "Confirms BRC-31 authentication succeeded and echoes the client's identity key."
                },
                "delivery": "instant"
            },
            {
                "path": "/paid",
                "method": "POST",
                "auth": true,
                "payment": {
                    "satoshis": PAID_ENDPOINT_PRICE,
                    "protocol": "brc-29",
                    "description": format!(
                        "Requires a {} satoshi BSV payment per request. The payment is sent in the x-bsv-payment header, or as the part of that name in a multipart body.",
                        PAID_ENDPOINT_PRICE
                    )
                },
                "refund": {
                    "supported": true,
                    "trigger": "service_failure",
                    "delivery": "inline",
                    "description": "If the service fails after taking the payment, the signed error carries a 'refund' object to internalize: the payment less the network fee, from the payment's own output. If the refund cannot be paid then, the signed ERR_SERVICE_FAILED_REFUND_FAILED says what is owed.",
                    "errorCodes": ["ERR_SERVICE_FAILED_REFUND_ISSUED"],
                    "responseField": "refund"
                },
                "description": format!(
                    "Paid endpoint requiring BRC-31 auth + {} satoshi BRC-29 payment. Returns the result of the work and a receipt, and refunds the payment, less the network fee, if the work fails.",
                    PAID_ENDPOINT_PRICE
                ),
                "input": {
                    "contentType": "application/json",
                    "schema": null,
                    "description": "Any JSON body or empty. The body content is not used."
                },
                "output": {
                    "contentType": "application/json",
                    "schema": {
                        "status": "string (success)",
                        "result": { "message": "string" },
                        "payment": {
                            "satoshis_paid": "integer",
                            "accepted": "boolean",
                            "txid": "string (64-char hex transaction ID)"
                        }
                    },
                    "description": "The result of the work, with the transaction ID and the amount paid."
                },
                "delivery": "instant"
            }
        ]
    }))
}

#[cfg(test)]
mod tests;
