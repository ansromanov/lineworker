//! Authenticating to GitHub as a GitHub App, so one run can serve repositories of several
//! owners (a fine-grained token has one owner).
//!
//! Everything here decides without a network: the claims and the signing of the app's JWT,
//! reading its PEM key, and which installation token a repository gets and when one is
//! exchanged again. The key file and the HTTP calls sit behind [`Signer`] and [`AppApi`]
//! (`app_http.rs` is the network side). Keys and tokens are never logged, and an error never
//! quotes them.

use std::cell::RefCell;
use std::collections::HashMap;

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{RSA_PKCS1_SHA256, RsaKeyPair};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use serde_json::{Value, json};

/// The JWT starts this long before now, to forgive a clock that runs ahead of GitHub's.
const BACKDATE_SECS: i64 = 60;
/// GitHub refuses a JWT valid for more than ten minutes.
const LIFETIME_SECS: i64 = 9 * 60;
/// An installation token is exchanged again this long before it expires.
const REFRESH_MARGIN_SECS: i64 = 300;

/// The claims of the app's JWT.
pub fn claims(app_id: u64, now: i64) -> Value {
    json!({"iat": now - BACKDATE_SECS, "exp": now + LIFETIME_SECS, "iss": app_id})
}

/// Signs bytes with the app's private key.
pub trait Signer {
    fn sign(&self, input: &[u8]) -> Result<Vec<u8>, String>;
}

/// The app's JWT (RS256) at `now`.
pub fn jwt(app_id: u64, now: i64, signer: &dyn Signer) -> Result<String, String> {
    let part = |v: &Value| URL_SAFE_NO_PAD.encode(v.to_string());
    let header = json!({"alg": "RS256", "typ": "JWT"});
    let input = format!("{}.{}", part(&header), part(&claims(app_id, now)));
    let signature = signer.sign(input.as_bytes())?;
    Ok(format!("{input}.{}", URL_SAFE_NO_PAD.encode(signature)))
}

#[derive(Debug, PartialEq, Eq)]
pub enum KeyKind {
    /// `BEGIN RSA PRIVATE KEY`, what GitHub hands out.
    Pkcs1,
    /// `BEGIN PRIVATE KEY`, what `openssl pkcs8` writes.
    Pkcs8,
}

/// The DER of a PEM private key and its kind. The error never quotes the text.
pub fn pem_der(pem: &str) -> Result<(KeyKind, Vec<u8>), String> {
    let lines: Vec<&str> = pem
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let kind = match lines.first().copied() {
        Some("-----BEGIN RSA PRIVATE KEY-----") => KeyKind::Pkcs1,
        Some("-----BEGIN PRIVATE KEY-----") => KeyKind::Pkcs8,
        _ => {
            return Err(
                "the key file is not a PEM private key (RSA PRIVATE KEY or PRIVATE KEY)".into(),
            );
        }
    };
    let end = match kind {
        KeyKind::Pkcs1 => "-----END RSA PRIVATE KEY-----",
        KeyKind::Pkcs8 => "-----END PRIVATE KEY-----",
    };
    if lines.last().copied() != Some(end) || lines.len() < 3 {
        return Err("the key file's PEM has no matching END line".into());
    }
    let der = STANDARD
        .decode(lines[1..lines.len() - 1].concat())
        .map_err(|_| "the key file's PEM body is not base64".to_string())?;
    Ok((kind, der))
}

/// [`Signer`] over an RSA key.
pub struct RsaSigner(RsaKeyPair);

impl RsaSigner {
    pub fn from_pem(pem: &str) -> Result<RsaSigner, String> {
        let (kind, der) = pem_der(pem)?;
        let pair = match kind {
            KeyKind::Pkcs1 => RsaKeyPair::from_der(&der),
            KeyKind::Pkcs8 => RsaKeyPair::from_pkcs8(&der),
        }
        .map_err(|_| "the key file does not hold a usable RSA private key".to_string())?;
        Ok(RsaSigner(pair))
    }
}

impl Signer for RsaSigner {
    fn sign(&self, input: &[u8]) -> Result<Vec<u8>, String> {
        let mut signature = vec![0; self.0.public_modulus_len()];
        self.0
            .sign(
                &RSA_PKCS1_SHA256,
                &SystemRandom::new(),
                input,
                &mut signature,
            )
            .map_err(|_| "signing the app's JWT failed".to_string())?;
        Ok(signature)
    }
}

/// An installation token and when it stops working (seconds since the epoch).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Issued {
    pub token: String,
    pub expires_at: i64,
}

/// Whether a cached token can still be used at `now`.
pub fn is_fresh(issued: &Issued, now: i64) -> bool {
    now + REFRESH_MARGIN_SECS < issued.expires_at
}

/// GitHub's side of the app flow; the app's JWT authenticates each call.
pub trait AppApi {
    /// The app's slug (`GET /app`).
    fn slug(&self, jwt: &str) -> Result<String, String>;
    /// The installation serving `repo` (`GET /repos/{repo}/installation`); `None` when the
    /// app is not installed there.
    fn installation(&self, jwt: &str, repo: &str) -> Result<Option<u64>, String>;
    /// The ids of every installation of the app (`GET /app/installations`).
    fn installations(&self, jwt: &str) -> Result<Vec<u64>, String>;
    /// Exchanges an installation for a token (`POST /app/installations/{id}/access_tokens`).
    fn access_token(&self, jwt: &str, installation: u64) -> Result<Issued, String>;
    /// Exchanges an installation for a token of the repository `name` alone with `contents:
    /// read` ([`read_token_request`]); GitHub's answer, read by [`read_token_of`].
    fn read_token(&self, _jwt: &str, _installation: u64, _name: &str) -> Result<Value, String> {
        Err("this GitHub App client cannot mint a read token".into())
    }
}

/// What a read token is asked for: the one repository `name`, `contents: read` and nothing else.
pub fn read_token_request(name: &str) -> Value {
    json!({"repositories": [name], "permissions": {"contents": "read"}})
}

/// The token of GitHub's answer to [`read_token_request`], refused unless GitHub scoped it as
/// asked: only `contents` (and the `metadata` every token has), read only, for `repo`
/// (`owner/name`, compared without case as GitHub compares it) alone. The error never quotes
/// the token.
pub fn read_token_of(answer: &Value, repo: &str) -> Result<String, String> {
    let permissions = answer["permissions"]
        .as_object()
        .ok_or("the read token's answer names no permissions")?;
    let only_read = permissions
        .iter()
        .all(|(k, v)| (k == "contents" || k == "metadata") && v == "read");
    if !only_read || permissions.get("contents").is_none() {
        let names: Vec<String> = permissions
            .iter()
            .map(|(k, v)| format!("{k}: {}", v.as_str().unwrap_or("?")))
            .collect();
        return Err(format!(
            "the read token has other permissions than contents: read ({})",
            names.join(", ")
        ));
    }
    let repos = answer["repositories"]
        .as_array()
        .ok_or("the read token's answer names no repositories")?;
    let full_name = repos.first().and_then(|r| r["full_name"].as_str());
    if repos.len() != 1 || !full_name.is_some_and(|f| f.eq_ignore_ascii_case(repo)) {
        return Err(format!(
            "the read token is not for the repository {repo:?} alone"
        ));
    }
    answer["token"]
        .as_str()
        .filter(|t| !t.trim().is_empty())
        .map(str::to_string)
        .ok_or_else(|| "the read token's answer holds no token".to_string())
}

/// Mints a read token for one repository, new for each attempt (see [`read_token_request`]).
pub trait ReadTokens {
    fn read_token(&self, repo: &str, now: i64) -> Result<String, String>;
}

impl<A: AppApi, S: Signer> ReadTokens for AppTokens<A, S> {
    fn read_token(&self, repo: &str, now: i64) -> Result<String, String> {
        let jwt = jwt(self.app_id, now, &self.signer)?;
        let installation = self
            .api
            .installation(&jwt, repo)?
            .ok_or_else(|| format!("the GitHub App is not installed in {repo}"))?;
        let name = repo.rsplit('/').next().unwrap_or(repo);
        read_token_of(&self.api.read_token(&jwt, installation, name)?, repo)
    }
}

/// What a repository is read and written with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Auth {
    pub token: String,
    /// The account lineworker's comments carry: `<slug>[bot]`.
    pub login: String,
}

/// The tokens of one app, cached per installation for the length of a run.
pub struct AppTokens<A, S> {
    app_id: u64,
    api: A,
    signer: S,
    cache: RefCell<HashMap<u64, Issued>>,
    login: RefCell<Option<String>>,
}

impl<A: AppApi, S: Signer> AppTokens<A, S> {
    pub fn new(app_id: u64, api: A, signer: S) -> AppTokens<A, S> {
        AppTokens {
            app_id,
            api,
            signer,
            cache: RefCell::new(HashMap::new()),
            login: RefCell::new(None),
        }
    }

    /// The token for `repo` at `now`; `None` when the app is not installed there.
    pub fn for_repo(&self, repo: &str, now: i64) -> Result<Option<Auth>, String> {
        let jwt = jwt(self.app_id, now, &self.signer)?;
        let Some(installation) = self.api.installation(&jwt, repo)? else {
            return Ok(None);
        };
        self.auth(&jwt, installation, now).map(Some)
    }

    /// The tokens of every installation of the app at `now`.
    pub fn installed(&self, now: i64) -> Result<Vec<Auth>, String> {
        let jwt = jwt(self.app_id, now, &self.signer)?;
        self.api
            .installations(&jwt)?
            .into_iter()
            .map(|installation| self.auth(&jwt, installation, now))
            .collect()
    }

    /// The token of an installation (the cached one while it is fresh) and the bot's login.
    fn auth(&self, jwt: &str, installation: u64, now: i64) -> Result<Auth, String> {
        let cached = self
            .cache
            .borrow()
            .get(&installation)
            .filter(|i| is_fresh(i, now))
            .cloned();
        let issued = match cached {
            Some(issued) => issued,
            None => {
                let issued = self.api.access_token(jwt, installation)?;
                self.cache.borrow_mut().insert(installation, issued.clone());
                issued
            }
        };
        let known = self.login.borrow().clone();
        let login = match known {
            Some(login) => login,
            None => {
                let login = format!("{}[bot]", self.api.slug(jwt)?);
                *self.login.borrow_mut() = Some(login.clone());
                login
            }
        };
        Ok(Auth {
            token: issued.token,
            login,
        })
    }
}

#[cfg(test)]
#[path = "app_test.rs"]
mod tests;
