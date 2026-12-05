//! A tiny OpenID Connect provider for tests: discovery, JWKS and a token
//! endpoint that issues ID tokens signed with a test RSA key (made at run
//! time; nothing secret is checked in).
use axum::{
    Form, Json, Router,
    extract::State,
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rsa::{
    RsaPrivateKey,
    pkcs1v15::SigningKey,
    signature::{SignatureEncoding, Signer},
    traits::PublicKeyParts,
};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

const KID: &str = "test-key-1";

fn keys() -> &'static (RsaPrivateKey, RsaPrivateKey) {
    static KEYS: OnceLock<(RsaPrivateKey, RsaPrivateKey)> = OnceLock::new();
    KEYS.get_or_init(|| {
        let mut rng = rsa::rand_core::OsRng;
        (
            RsaPrivateKey::new(&mut rng, 2048).unwrap(),
            RsaPrivateKey::new(&mut rng, 2048).unwrap(),
        )
    })
}

#[derive(Clone, Debug, Serialize)]
pub struct Claims {
    pub iss: String,
    pub aud: String,
    pub sub: String,
    pub email: String,
    pub email_verified: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub groups: Vec<String>,
    pub nonce: String,
    pub iat: i64,
    pub exp: i64,
    #[serde(skip)]
    pub sign_with_rogue_key: bool,
}

impl Claims {
    pub fn new(iss: &str, aud: &str, email: &str, nonce: &str) -> Self {
        let now = chrono::Utc::now().timestamp();
        Self {
            iss: iss.into(),
            aud: aud.into(),
            sub: format!("sub-{email}"),
            email: email.into(),
            email_verified: true,
            name: None,
            groups: vec![],
            nonce: nonce.into(),
            iat: now,
            exp: now + 600,
            sign_with_rogue_key: false,
        }
    }
}

fn b64(v: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(v)
}

fn sign(claims: &Claims) -> String {
    let (good, rogue) = keys();
    let key = if claims.sign_with_rogue_key {
        rogue
    } else {
        good
    };
    let header = b64(json!({ "alg": "RS256", "typ": "JWT", "kid": KID })
        .to_string()
        .as_bytes());
    let payload = b64(serde_json::to_string(claims).unwrap().as_bytes());
    let input = format!("{header}.{payload}");
    let sig = SigningKey::<Sha256>::new(key.clone()).sign(input.as_bytes());
    format!("{input}.{}", b64(&sig.to_bytes()))
}

#[derive(Default)]
struct Inner {
    issuer: String,
    plan: Mutex<Option<(Claims, String)>>,
    pkce_ok: AtomicBool,
}

pub struct MockIdp {
    pub issuer: String,
    inner: Arc<Inner>,
}

impl MockIdp {
    pub async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let issuer = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let inner = Arc::new(Inner {
            issuer: issuer.clone(),
            ..Default::default()
        });
        keys();
        let app = Router::new()
            .route("/.well-known/openid-configuration", get(discovery))
            .route("/jwks", get(jwks))
            .route("/token", post(token))
            .with_state(inner.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { issuer, inner }
    }

    /// The next token request gets these claims, and must carry a PKCE
    /// verifier that hashes to `code_challenge`.
    pub fn expect(&self, claims: Claims, code_challenge: &str) {
        self.inner.pkce_ok.store(false, Ordering::SeqCst);
        *self.inner.plan.lock().unwrap() = Some((claims, code_challenge.to_string()));
    }

    pub fn pkce_checked(&self) -> bool {
        self.inner.pkce_ok.load(Ordering::SeqCst)
    }
}

async fn discovery(State(s): State<Arc<Inner>>) -> Json<Value> {
    let i = &s.issuer;
    Json(json!({
        "issuer": i,
        "authorization_endpoint": format!("{i}/authorize"),
        "token_endpoint": format!("{i}/token"),
        "jwks_uri": format!("{i}/jwks"),
        "response_types_supported": ["code"],
        "subject_types_supported": ["public"],
        "id_token_signing_alg_values_supported": ["RS256"],
        "scopes_supported": ["openid", "email", "profile"],
        "code_challenge_methods_supported": ["S256"],
    }))
}

async fn jwks() -> Json<Value> {
    let k = keys().0.to_public_key();
    Json(json!({ "keys": [{
        "kty": "RSA", "use": "sig", "alg": "RS256", "kid": KID,
        "n": b64(&k.n().to_bytes_be()), "e": b64(&k.e().to_bytes_be()),
    }]}))
}

async fn token(
    State(s): State<Arc<Inner>>,
    Form(form): Form<HashMap<String, String>>,
) -> Result<Json<Value>, (axum::http::StatusCode, Json<Value>)> {
    let bad = |e: &str| {
        (
            axum::http::StatusCode::BAD_REQUEST,
            Json(json!({ "error": e })),
        )
    };
    let (claims, challenge) = s
        .plan
        .lock()
        .unwrap()
        .take()
        .ok_or_else(|| bad("invalid_grant"))?;
    if form.get("grant_type").map(String::as_str) != Some("authorization_code") {
        return Err(bad("unsupported_grant_type"));
    }
    let verifier = form
        .get("code_verifier")
        .ok_or_else(|| bad("invalid_request"))?;
    if b64(&Sha256::digest(verifier.as_bytes())) != challenge {
        return Err(bad("invalid_grant"));
    }
    s.pkce_ok.store(true, Ordering::SeqCst);
    Ok(Json(json!({
        "access_token": "access-token",
        "token_type": "Bearer",
        "expires_in": 3600,
        "id_token": sign(&claims),
    })))
}
