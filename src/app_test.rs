//! Tests of `app.rs`: JWT claims and signing, key parsing, and token selection and caching.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use serde_json::{Value, json};

use super::*;

fn decode(part: &str) -> Vec<u8> {
    URL_SAFE_NO_PAD.decode(part).expect("base64url")
}

/// Signs by returning the input reversed, and remembers what it was given.
struct FakeSigner {
    seen: RefCell<Vec<String>>,
}

impl FakeSigner {
    fn new() -> FakeSigner {
        FakeSigner {
            seen: RefCell::new(vec![]),
        }
    }
}

impl Signer for FakeSigner {
    fn sign(&self, input: &[u8]) -> Result<Vec<u8>, String> {
        self.seen
            .borrow_mut()
            .push(String::from_utf8(input.to_vec()).unwrap());
        Ok(input.iter().rev().copied().collect())
    }
}

#[test]
fn the_claims_start_a_minute_back_and_last_under_ten_minutes() {
    let c = claims(123456, 10_000);
    assert_eq!(c["iat"], 10_000 - 60);
    assert_eq!(c["iss"], 123456);
    let exp = c["exp"].as_i64().unwrap();
    assert!(
        exp > 10_000 && exp - c["iat"].as_i64().unwrap() <= 600,
        "{exp}"
    );
}

#[test]
fn a_jwt_is_header_claims_and_the_signature_of_the_first_two() {
    let signer = FakeSigner::new();
    let token = jwt(7, 5_000, &signer).unwrap();
    let parts: Vec<&str> = token.split('.').collect();
    assert_eq!(parts.len(), 3);
    let header: Value = serde_json::from_slice(&decode(parts[0])).unwrap();
    assert_eq!(header, json!({"alg": "RS256", "typ": "JWT"}));
    let payload: Value = serde_json::from_slice(&decode(parts[1])).unwrap();
    assert_eq!(payload, claims(7, 5_000));
    let signed = format!("{}.{}", parts[0], parts[1]);
    assert_eq!(
        signer.seen.borrow().as_slice(),
        std::slice::from_ref(&signed)
    );
    let expected: Vec<u8> = signed.bytes().rev().collect();
    assert_eq!(decode(parts[2]), expected);
    assert!(!token.contains('=') && !token.contains('+') && !token.contains('/'));
}

#[test]
fn a_signer_failure_is_an_error_not_a_token() {
    struct Broken;
    impl Signer for Broken {
        fn sign(&self, _: &[u8]) -> Result<Vec<u8>, String> {
            Err("no key".into())
        }
    }
    assert_eq!(jwt(1, 0, &Broken), Err("no key".to_string()));
}

#[test]
fn a_token_is_fresh_until_five_minutes_before_it_expires() {
    let issued = Issued {
        token: "t".into(),
        expires_at: 10_000,
    };
    assert!(is_fresh(&issued, 10_000 - 301));
    assert!(!is_fresh(&issued, 10_000 - 300));
    assert!(!is_fresh(&issued, 10_001));
}

#[test]
fn a_pem_gives_its_der_and_its_kind() {
    let der = [0u8, 1, 2, 3, 250];
    let body = STANDARD.encode(der);
    let pkcs1 = format!("-----BEGIN RSA PRIVATE KEY-----\n{body}\n-----END RSA PRIVATE KEY-----\n");
    assert_eq!(pem_der(&pkcs1).unwrap(), (KeyKind::Pkcs1, der.to_vec()));
    let pkcs8 = format!("-----BEGIN PRIVATE KEY-----\r\n{body}\r\n-----END PRIVATE KEY-----");
    assert_eq!(pem_der(&pkcs8).unwrap(), (KeyKind::Pkcs8, der.to_vec()));
}

#[test]
fn a_bad_pem_is_refused_without_echoing_it() {
    for bad in [
        "",
        "not a key",
        "-----BEGIN PUBLIC KEY-----\nAAAA\n-----END PUBLIC KEY-----",
        "-----BEGIN PRIVATE KEY-----\n!!!secret-text!!!\n-----END PRIVATE KEY-----",
    ] {
        let e = pem_der(bad).unwrap_err();
        assert!(!e.contains("secret-text"), "{e}");
    }
}

#[test]
fn a_real_key_signs_what_its_public_half_verifies() {
    use aws_lc_rs::encoding::AsDer;
    use aws_lc_rs::rsa::KeySize;
    use aws_lc_rs::signature::{
        KeyPair, RSA_PKCS1_2048_8192_SHA256, RsaKeyPair, UnparsedPublicKey,
    };
    let generated = RsaKeyPair::generate(KeySize::Rsa2048).unwrap();
    let pkcs8 = generated.as_der().unwrap();
    let pem = format!(
        "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
        STANDARD.encode(pkcs8.as_ref())
    );
    let signer = RsaSigner::from_pem(&pem).unwrap();
    let token = jwt(9, 1_000, &signer).unwrap();
    let (signed, signature) = token.rsplit_once('.').unwrap();
    let public =
        UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, generated.public_key().as_ref());
    public
        .verify(signed.as_bytes(), &decode(signature))
        .unwrap();
}

/// GitHub's side: which repositories have an installation, and the tokens it hands out.
struct FakeApi {
    installations: HashMap<String, u64>,
    lifetime: i64,
    now: Cell<i64>,
    token_calls: RefCell<Vec<u64>>,
    slug_calls: Cell<u32>,
    fail_token: bool,
}

impl FakeApi {
    fn new(installations: &[(&str, u64)]) -> FakeApi {
        FakeApi {
            installations: installations
                .iter()
                .map(|(r, i)| (r.to_string(), *i))
                .collect(),
            lifetime: 3_600,
            now: Cell::new(0),
            token_calls: RefCell::new(vec![]),
            slug_calls: Cell::new(0),
            fail_token: false,
        }
    }
}

impl AppApi for &FakeApi {
    fn slug(&self, jwt: &str) -> Result<String, String> {
        assert!(!jwt.is_empty());
        self.slug_calls.set(self.slug_calls.get() + 1);
        Ok("lineworker".into())
    }
    fn installation(&self, _jwt: &str, repo: &str) -> Result<Option<u64>, String> {
        Ok(self.installations.get(repo).copied())
    }
    fn installations(&self, _jwt: &str) -> Result<Vec<u64>, String> {
        let mut ids: Vec<u64> = self.installations.values().copied().collect();
        ids.sort_unstable();
        ids.dedup();
        Ok(ids)
    }
    fn read_token(&self, _jwt: &str, installation: u64, name: &str) -> Result<Value, String> {
        self.token_calls.borrow_mut().push(installation);
        let n = self.token_calls.borrow().len();
        Ok(json!({
            "token": format!("ghs_read_{name}_{n}"),
            "permissions": {"contents": "read", "metadata": "read"},
            "repositories": [{"name": name, "full_name": format!("Acme/{name}")}],
        }))
    }
    fn access_token(&self, _jwt: &str, installation: u64) -> Result<Issued, String> {
        if self.fail_token {
            return Err("HTTP 500".into());
        }
        self.token_calls.borrow_mut().push(installation);
        let n = self.token_calls.borrow().len();
        Ok(Issued {
            token: format!("ghs_{installation}_{n}"),
            expires_at: self.now.get() + self.lifetime,
        })
    }
}

fn tokens(api: &FakeApi) -> AppTokens<&FakeApi, FakeSigner> {
    AppTokens::new(1, api, FakeSigner::new())
}

#[test]
fn repositories_of_one_installation_share_one_token_and_it_is_the_bot() {
    let api = FakeApi::new(&[("acme/a", 11), ("acme/b", 11), ("other/c", 22)]);
    let t = tokens(&api);
    let a = t.for_repo("acme/a", 0).unwrap().unwrap();
    let b = t.for_repo("acme/b", 1).unwrap().unwrap();
    let c = t.for_repo("other/c", 2).unwrap().unwrap();
    assert_eq!(a.token, b.token);
    assert_ne!(a.token, c.token);
    assert_eq!(a.login, "lineworker[bot]");
    assert_eq!(api.token_calls.borrow().as_slice(), [11, 22]);
    assert_eq!(api.slug_calls.get(), 1, "the app's own name is read once");
}

#[test]
fn a_token_near_its_expiry_is_exchanged_again() {
    let api = FakeApi::new(&[("acme/a", 11)]);
    let t = tokens(&api);
    let first = t.for_repo("acme/a", 0).unwrap().unwrap();
    let still = t.for_repo("acme/a", 3_000).unwrap().unwrap();
    assert_eq!(first.token, still.token);
    api.now.set(3_400);
    let renewed = t.for_repo("acme/a", 3_400).unwrap().unwrap();
    assert_ne!(first.token, renewed.token);
    assert_eq!(api.token_calls.borrow().as_slice(), [11, 11]);
}

#[test]
fn a_repository_without_an_installation_is_none_and_costs_no_token() {
    let api = FakeApi::new(&[("acme/a", 11)]);
    let t = tokens(&api);
    assert_eq!(t.for_repo("nobody/x", 0).unwrap(), None);
    assert!(api.token_calls.borrow().is_empty());
    assert!(
        t.for_repo("acme/a", 0).unwrap().is_some(),
        "the others go on"
    );
}

#[test]
fn a_failed_exchange_is_an_error_and_not_cached() {
    let mut api = FakeApi::new(&[("acme/a", 11)]);
    api.fail_token = true;
    let t = tokens(&api);
    assert_eq!(t.for_repo("acme/a", 0), Err("HTTP 500".to_string()));
}

#[test]
fn every_installation_gets_a_token_and_a_later_repository_reuses_it() {
    let api = FakeApi::new(&[("acme/a", 11), ("acme/b", 11), ("other/c", 22)]);
    let t = tokens(&api);
    let all = t.installed(0).unwrap();
    assert_eq!(all.len(), 2);
    assert!(all.iter().all(|a| a.login == "lineworker[bot]"));
    assert_ne!(all[0].token, all[1].token);
    // The tokens are cached: a repository of an installation does not ask for another.
    let a = t.for_repo("acme/a", 1).unwrap().unwrap();
    assert_eq!(a.token, all[0].token);
    assert_eq!(api.token_calls.borrow().as_slice(), [11, 22]);
}

#[test]
fn a_failing_token_fails_the_listing() {
    let mut api = FakeApi::new(&[("acme/a", 11)]);
    api.fail_token = true;
    assert!(tokens(&api).installed(0).is_err());
}

#[test]
fn a_read_token_asks_for_one_repository_and_contents_read_only() {
    assert_eq!(
        read_token_request("shop"),
        json!({"repositories": ["shop"], "permissions": {"contents": "read"}})
    );
}

#[test]
fn a_read_token_is_refused_unless_github_scoped_it_as_asked() {
    let ok = json!({
        "token": "ghs_scoped",
        "permissions": {"contents": "read", "metadata": "read"},
        "repositories": [{"name": "shop", "full_name": "acme/shop"}],
    });
    // The owner is compared without case, as GitHub compares it.
    assert_eq!(read_token_of(&ok, "Acme/Shop").unwrap(), "ghs_scoped");
    let mut cases = vec![];
    for (key, value) in [
        ("permissions", json!({"contents": "write"})),
        ("permissions", json!({"contents": "read", "issues": "read"})),
        ("permissions", json!({})),
        (
            "repositories",
            json!([{"name": "other", "full_name": "acme/other"}]),
        ),
        // The same name under another owner.
        (
            "repositories",
            json!([{"name": "shop", "full_name": "evil/shop"}]),
        ),
        ("repositories", json!([{"name": "shop"}])),
        (
            "repositories",
            json!([{"name": "shop", "full_name": "acme/shop"}, {"name": "o", "full_name": "acme/o"}]),
        ),
        ("repositories", Value::Null),
        ("token", Value::Null),
    ] {
        let mut bad = ok.clone();
        bad[key] = value;
        cases.push(bad);
    }
    for bad in cases {
        let e = read_token_of(&bad, "acme/shop").unwrap_err();
        assert!(!e.contains("ghs_scoped"), "{e}");
    }
}

#[test]
fn every_read_token_is_new_and_for_the_repository_s_installation() {
    let api = FakeApi::new(&[("acme/shop", 11)]);
    let t = tokens(&api);
    let first = ReadTokens::read_token(&t, "acme/shop", 0).unwrap();
    let second = ReadTokens::read_token(&t, "acme/shop", 1).unwrap();
    assert_eq!(first, "ghs_read_shop_1");
    assert_ne!(first, second, "never cached: one token per attempt");
    assert_eq!(api.token_calls.borrow().as_slice(), [11, 11]);
    assert!(
        ReadTokens::read_token(&t, "nobody/x", 0)
            .unwrap_err()
            .contains("not installed")
    );
}
