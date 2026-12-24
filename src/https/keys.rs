//! Signing keys are public. Only local configuration chooses where to fetch them.
use crate::error::{Error, Result, check};
use http_body_util::{BodyExt, Limited};
use jsonwebtoken::{
    Algorithm, DecodingKey,
    jwk::{AlgorithmParameters, EllipticCurve, Jwk, JwkSet, KeyOperations, PublicKeyUse},
};
use reqwest::{Body, Client, Url};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::{
    sync::{Mutex, OwnedMutexGuard, RwLock},
    task::JoinHandle,
    time::Instant,
};

const LIFETIME: Duration = Duration::from_secs(600);
// Refresh well before expiry, so one failed download cannot reject everyone.
const REFRESH_AFTER: Duration = Duration::from_secs(300);
const RETRY_DELAY: Duration = Duration::from_secs(10);
const MAX_BYTES: usize = 64 * 1024;
type Keys = HashMap<String, Arc<DecodingKey>>;

struct Snapshot {
    keys: Keys,
    fetched: Instant,
}

impl Snapshot {
    fn older_than(&self, age: Duration, now: Instant) -> bool {
        now.duration_since(self.fetched) >= age
    }

    fn lookup(&self, id: &str, now: Instant) -> std::result::Result<Arc<DecodingKey>, Failure> {
        if self.older_than(LIFETIME, now) {
            return Err(Failure::Unavailable);
        }
        self.keys.get(id).cloned().ok_or(Failure::Invalid)
    }
}

struct Source {
    client: Client,
    url: Url,
    algorithm: Algorithm,
    current: RwLock<Option<Snapshot>>,
}

#[derive(Default)]
struct Refresh {
    attempted: Option<Instant>,
    failed: bool,
}

impl Refresh {
    fn throttled(&self) -> bool {
        self.attempted.is_some_and(|t| t.elapsed() < RETRY_DELAY)
    }
}

pub(super) struct KeySet {
    source: Arc<Source>,
    // Serialize fetches without blocking lookups of still-valid cached keys.
    refresh: Arc<Mutex<Refresh>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Failure {
    Invalid,
    Unavailable,
}

impl KeySet {
    pub(super) fn new(url: Url, algorithm: Algorithm, ca: Option<&str>) -> Result<Self> {
        let client = Client::builder()
            .tls_backend_preconfigured(crate::net::tls_config(ca)?)
            .https_only(true)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(5))
            .build()
            .map_err(|_| Error::Invalid("Cannot initialize JWKS client"))?;
        Ok(Self {
            source: Arc::new(Source {
                client,
                url,
                algorithm,
                current: RwLock::new(None),
            }),
            refresh: Arc::default(),
        })
    }

    pub(super) async fn key(&self, id: &str) -> std::result::Result<Arc<DecodingKey>, Failure> {
        if let Ok(key) = self.source.lookup(id).await {
            if self.source.stale().await
                && let Ok(refresh) = self.refresh.clone().try_lock_owned()
                && !refresh.throttled()
            {
                self.start(refresh);
            }
            return Ok(key);
        }
        let refresh = self.refresh.clone().lock_owned().await;
        let reason = match self.source.lookup(id).await {
            Ok(key) => return Ok(key),
            Err(reason) => reason,
        };
        // A random kid must not induce one outbound request per login.
        if refresh.throttled() {
            // Only a successful download can show that a key does not exist.
            return Err(if refresh.failed {
                Failure::Unavailable
            } else {
                reason
            });
        }
        if !self.start(refresh).await.unwrap_or(false) {
            return Err(Failure::Unavailable);
        }
        self.source.lookup(id).await
    }

    /// Download in a separate task. A client that disconnects must not cancel
    /// a refresh which other requests need. The task holds the lock until the
    /// result is stored and returns whether it succeeded.
    fn start(&self, mut refresh: OwnedMutexGuard<Refresh>) -> JoinHandle<bool> {
        // Record attempts before I/O and assume failure until keys arrive.
        *refresh = Refresh {
            attempted: Some(Instant::now()),
            failed: true,
        };
        let source = self.source.clone();
        tokio::spawn(async move {
            let Ok(keys) = source.fetch().await else {
                return false;
            };
            let fetched = Instant::now();
            let previous = source
                .current
                .write()
                .await
                .replace(Snapshot { keys, fetched });
            refresh.failed = false;
            // Allow one early rotation after a successful cold start.
            if previous.is_none_or(|old| old.older_than(LIFETIME, fetched)) {
                refresh.attempted = None;
            }
            true
        })
    }
}

impl Source {
    async fn lookup(&self, id: &str) -> std::result::Result<Arc<DecodingKey>, Failure> {
        let guard = self.current.read().await;
        guard
            .as_ref()
            .ok_or(Failure::Unavailable)?
            .lookup(id, Instant::now())
    }

    async fn stale(&self) -> bool {
        let guard = self.current.read().await;
        guard
            .as_ref()
            .is_some_and(|s| s.older_than(REFRESH_AFTER, Instant::now()))
    }

    async fn fetch(&self) -> Result<Keys> {
        let response = self
            .client
            .get(self.url.clone())
            .send()
            .await
            .map_err(|_| Error::Connect)?;
        check(
            response.status() == reqwest::StatusCode::OK,
            "JWKS unavailable",
        )?;
        let body = Limited::new(Body::from(response), MAX_BYTES)
            .collect()
            .await
            .map_err(|_| Error::Connect)?;
        parse_keys(&body.to_bytes(), self.algorithm)
    }
}

/// Whether the issuer publishes this key for verifying `algorithm`. The crypto
/// library checks the key itself, including its size, with each signature.
fn usable(key: &Jwk, algorithm: Algorithm) -> bool {
    let params = &key.common;
    let family = match &key.algorithm {
        AlgorithmParameters::RSA(_) => algorithm == Algorithm::RS256,
        AlgorithmParameters::EllipticCurve(ec) => {
            algorithm == Algorithm::ES256 && ec.curve == EllipticCurve::P256
        }
        _ => false,
    };
    family
        && params
            .public_key_use
            .as_ref()
            .is_none_or(|usage| *usage == PublicKeyUse::Signature)
        && params
            .key_operations
            .as_ref()
            .is_none_or(|ops| ops.contains(&KeyOperations::Verify))
        && params
            .key_algorithm
            .is_none_or(|alg| alg == algorithm.into())
}

fn parse_keys(bytes: &[u8], algorithm: Algorithm) -> Result<Keys> {
    let invalid = || Error::Invalid("Invalid signing key set");
    let set: JwkSet = serde_json::from_slice(bytes).map_err(|_| invalid())?;
    if set.keys.len() > 64 {
        return Err(Error::Limit);
    }
    let mut keys = Keys::new();
    for jwk in set.keys.iter().filter(|jwk| usable(jwk, algorithm)) {
        // One malformed key must not disable the others (RFC 7517, section 5).
        let (Some(id), Ok(key)) = (&jwk.common.key_id, DecodingKey::from_jwk(jwk)) else {
            continue;
        };
        if keys.insert(id.clone(), Arc::new(key)).is_some() {
            return Err(invalid());
        }
    }
    check(!keys.is_empty(), "No suitable signing keys")?;
    Ok(keys)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn parse(keys: Vec<Value>) -> Result<Keys> {
        parse_keys(
            &serde_json::to_vec(&json!({"keys": keys})).unwrap(),
            Algorithm::ES256,
        )
    }

    fn verification_key() -> Value {
        json!({
            "kty":"EC", "crv":"P-256", "alg":"ES256", "use":"sig", "key_ops":["verify"],
            "kid":"one", "x":"A".repeat(43), "y":"A".repeat(43),
        })
    }

    #[test]
    fn reject_unsuitable_keys_duplicate_ids_and_oversized_sets() {
        let key = verification_key();
        for (field, invalid) in [
            ("crv", json!("P-384")),
            ("alg", json!("ES384")),
            ("use", json!("enc")),
            ("key_ops", json!(["sign"])),
            ("x", json!("short")),
            ("kid", Value::Null),
        ] {
            let mut other = key.clone();
            other[field] = invalid;
            assert!(parse(vec![other]).is_err());
        }
        assert!(parse(vec![]).is_err());
        assert!(parse(vec![key.clone(); 2]).is_err());
        assert!(matches!(parse(vec![key; 65]), Err(Error::Limit)));
    }

    #[test]
    fn expired_keys_report_unavailability_instead_of_bad_credentials() {
        let fetched = Instant::now();
        let snapshot = Snapshot {
            keys: parse(vec![verification_key()]).unwrap(),
            fetched,
        };
        assert!(snapshot.lookup("one", fetched).is_ok());
        assert!(matches!(
            snapshot.lookup("other", fetched),
            Err(Failure::Invalid)
        ));
        assert!(matches!(
            snapshot.lookup("one", fetched + LIFETIME),
            Err(Failure::Unavailable)
        ));
    }

    #[test]
    fn malformed_key_does_not_disable_the_others() {
        // JWKs use base64url without padding.
        let x = format!("{}=", "A".repeat(42));
        let n = format!("{}==", "A".repeat(342));
        let unknown = json!({"kty":"AKP", "alg":"ML-DSA-65", "kid":"unknown", "pub":"AAAA"});
        let ec = |id: &str, x: &str| json!({"kty":"EC", "crv":"P-256", "kid":id, "x":x, "y":"A".repeat(43)});
        let rsa = |id: &str, n: &str| json!({"kty":"RSA", "kid":id, "n":n, "e":"AQAB"});
        for (algorithm, bad, good) in [
            (Algorithm::ES256, ec("bad", &x), ec("good", &"A".repeat(43))),
            (
                Algorithm::RS256,
                rsa("bad", &n),
                rsa("good", &"A".repeat(342)),
            ),
        ] {
            let parse = |keys: Value| {
                parse_keys(
                    &serde_json::to_vec(&json!({"keys": keys})).unwrap(),
                    algorithm,
                )
            };
            let keys = parse(json!([unknown, bad, good])).unwrap();
            assert_eq!(keys.keys().collect::<Vec<_>>(), ["good"]);
            assert!(parse(json!([bad])).is_err());
        }
    }

    #[tokio::test]
    async fn refresh_before_expiry_without_blocking_cached_keys() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("https://{}/keys", listener.local_addr().unwrap());
        let set = KeySet::new(url.parse().unwrap(), Algorithm::ES256, None).unwrap();
        let snapshot = |age: Duration| Snapshot {
            keys: parse(vec![verification_key()]).unwrap(),
            fetched: Instant::now().checked_sub(age).unwrap(),
        };
        *set.source.current.write().await = Some(snapshot(Duration::ZERO));
        assert!(set.key("one").await.is_ok());
        assert!(set.refresh.lock().await.attempted.is_none());

        *set.source.current.write().await = Some(snapshot(REFRESH_AFTER));
        // The issuer has not answered yet, so this must use the cached key.
        assert!(set.key("one").await.is_ok());
        assert!(set.refresh.try_lock().is_err());
        let (socket, _) = tokio::time::timeout(Duration::from_secs(4), listener.accept())
            .await
            .unwrap()
            .unwrap();
        assert!(set.key("one").await.is_ok());
        drop(socket);
        // A failed refresh keeps the cached keys and delays the next attempt.
        let attempted = {
            let refresh = set.refresh.lock().await;
            assert!(refresh.failed && refresh.throttled());
            refresh.attempted
        };
        assert!(set.key("one").await.is_ok());
        assert!(matches!(set.key("two").await, Err(Failure::Unavailable)));
        assert_eq!(set.refresh.lock().await.attempted, attempted);
    }
}
