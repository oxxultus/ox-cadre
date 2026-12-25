use super::*;
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD as URL},
};
use ring::{
    rand::SystemRandom,
    signature::{self, KeyPair},
};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

const SPKI: &[u8] = &[0x30, 0x2a, 0x30, 5, 6, 3, 0x2b, 0x65, 0x70, 3, 0x21, 0];

pub(super) struct Identity(signature::Ed25519KeyPair);
impl Identity {
    pub fn open(dir: &Path) -> Result<Self> {
        let file = dir.join("connect-identity.json");
        let saved = settings::read(&file, Value::Null)?;
        let key = if saved.is_null() {
            ensure!(!file.try_exists()?, "Invalid Connect identity");
            let key = signature::Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
                .map_err(|_| anyhow!("Cannot generate environment identity"))?;
            settings::save(&file, &json!(STANDARD.encode(key.as_ref())))?;
            key.as_ref().to_vec()
        } else {
            STANDARD.decode(saved.as_str().context("Invalid Connect identity")?)?
        };
        Ok(Self(
            signature::Ed25519KeyPair::from_pkcs8(&key)
                .map_err(|_| anyhow!("Invalid Connect identity"))?,
        ))
    }
    fn public(&self) -> String {
        format!(
            "-----BEGIN PUBLIC KEY-----\n{}\n-----END PUBLIC KEY-----",
            STANDARD.encode([SPKI, self.0.public_key().as_ref()].concat())
        )
    }
    pub fn sign(&self, typ: &str, body: Value) -> String {
        let head = json!({"alg":"EdDSA","typ":typ});
        let content = format!(
            "{}.{}",
            URL.encode(head.to_string()),
            URL.encode(body.to_string())
        );
        let sig = self.0.sign(content.as_bytes());
        format!("{content}.{}", URL.encode(sig.as_ref()))
    }
}

fn decode(text: &str) -> Option<Value> {
    serde_json::from_slice(&URL.decode(text).ok()?).ok()
}

impl Host {
    pub fn claims(&self, issuer: &str, now: i64, ttl: i64) -> Value {
        json!({"iss":format!("t3-env:{}",self.env),"sub":self.env,"aud":issuer,
            "jti":Uuid::new_v4(),"iat":now,"exp":now+ttl,"environmentId":self.env})
    }
    pub fn proof(&self, descriptor: &Value, request: &Value) -> Result<String> {
        let issuer = secure(field(request, "relayIssuer")?)?;
        let challenge = field(request, "challenge")?;
        let endpoint = &request["endpoint"];
        let kind = field(endpoint, "providerKind")?;
        let scopes = match kind {
            "manual" => json!(["agent_activity_notifications"]),
            "cloudflare_tunnel" => json!(["agent_activity_notifications", "managed_tunnels"]),
            _ => bail!("Unsupported provider"),
        };
        // The relay owns the challenge clock. Never borrow an address from the requester.
        let at = challenge
            .split('.')
            .nth(1)
            .and_then(decode)
            .and_then(|v| v["iat"].as_i64())
            .filter(|n| (1..=9_007_199_254_740_991).contains(n))
            .unwrap_or_else(|| Utc::now().timestamp());
        let mut body = self.claims(&issuer, at, 300);
        body["challenge"] = json!(challenge);
        body["descriptor"] = descriptor.clone();
        body["environmentPublicKey"] = json!(self.identity.public());
        body["endpoint"] = json!({"providerKind":kind,"httpBaseUrl":field(endpoint,"httpBaseUrl")?,"wsBaseUrl":field(endpoint,"wsBaseUrl")?});
        body["origin"] = self.origin();
        body["scopes"] = scopes;
        body["mintKeyAlgorithms"] = json!(["EdDSA"]);
        Ok(self.identity.sign("t3-env-link+jwt", body))
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Keys {
    generation: u64,
    trusted: BTreeMap<String, [u8; 32]>,
}
fn kid(key: &[u8; 32]) -> String {
    URL.encode(Sha256::digest(
        json!({"crv":"Ed25519","kty":"OKP","x":URL.encode(key)}).to_string(),
    ))
}
fn header(token: &str, typ: &str) -> Option<Value> {
    if token.len() > 65536 {
        return None;
    }
    let h = decode(token.split_once('.')?.0)?;
    (h["typ"] == typ
        && h["alg"] == "EdDSA"
        && h.get("crit").is_none()
        && h.get("b64").is_none()
        && h.get("kid").is_none_or(Value::is_string))
    .then_some(h)
}
fn verify(key: &[u8; 32], token: &str) -> Option<Value> {
    let (body, sig) = token.rsplit_once('.')?;
    signature::UnparsedPublicKey::new(&signature::ED25519, key)
        .verify(body.as_bytes(), &URL.decode(sig).ok()?)
        .ok()?;
    decode(body.split_once('.')?.1)
}
impl Keys {
    pub fn pin(pem: &str) -> Result<Self> {
        let pem = pem
            .trim()
            .strip_prefix("-----BEGIN PUBLIC KEY-----")
            .and_then(|s| s.strip_suffix("-----END PUBLIC KEY-----"))
            .context("Missing SPKI")?;
        let der = STANDARD.decode(pem.split_whitespace().collect::<String>())?;
        let key: [u8; 32] = der
            .strip_prefix(SPKI)
            .context("Unsupported mint key")?
            .try_into()?;
        Ok(Self {
            generation: 0,
            trusted: BTreeMap::from([(kid(&key), key)]),
        })
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(
            (1..=8).contains(&self.trusted.len())
                && self.trusted.iter().all(|(id, key)| *id == kid(key)),
            "Invalid relay key set"
        );
        Ok(())
    }
    fn advance(&mut self, token: &str, issuer: &str) -> Option<()> {
        let h = header(token, "t3-relay-key-manifest+jwt")?;
        let v = verify(self.trusted.get(h["kid"].as_str()?)?, token)?;
        let generation = v["gen"].as_u64()?;
        let keys = v["keys"].as_array()?;
        if v["iss"] != issuer || generation <= self.generation || !(1..=8).contains(&keys.len()) {
            return None;
        }
        let mut trusted = BTreeMap::new();
        for item in keys {
            if item["alg"] != "EdDSA" {
                continue;
            }
            let jwk = &item["jwk"];
            let key: [u8; 32] = URL.decode(jwk["x"].as_str()?).ok()?.try_into().ok()?;
            if jwk["crv"] != "Ed25519"
                || jwk["kty"] != "OKP"
                || jwk.get("d").is_some()
                || item["kid"] != kid(&key)
                || trusted.insert(kid(&key), key).is_some()
            {
                return None;
            }
        }
        if trusted.is_empty() {
            return None;
        }
        *self = Self {
            generation,
            trusted,
        };
        Some(())
    }
}

impl Link {
    async fn refresh(&self, host: &Host) -> Result<()> {
        let mut last = self.refresh.lock().await;
        if last.is_some_and(|t| t.elapsed().as_secs() < 30) {
            return Ok(());
        }
        *last = Some(std::time::Instant::now());
        let keys = self.keys.lock().unwrap().clone();
        let data = net::json(
            host.http
                .get(format!("{}/v1/cloud-mint-keys", self.url()))
                .query(&[("after", keys.generation)]),
            512 * 1024,
        )
        .await?;
        self.follow_manifests(host, keys, data)
    }

    fn follow_manifests(&self, host: &Host, mut keys: Keys, data: Value) -> Result<()> {
        let old = keys.generation;
        for token in data["manifests"]
            .as_array()
            .context("No key manifest")?
            .iter()
            .filter_map(Value::as_str)
        {
            keys.advance(token, self.issuer());
        }
        if keys.generation > old {
            let state = host.link.lock().unwrap();
            ensure!(
                state
                    .as_ref()
                    .is_some_and(|l| std::ptr::eq(l.as_ref(), self)),
                "Relay changed"
            );
            let mut current = self.keys.lock().unwrap();
            host.save(&self.snapshot(), &keys)?;
            *current = keys;
        }
        Ok(())
    }

    // Unknown named keys may still be propagating. Callers must retry, never downgrade to direct delivery.
    pub async fn verify(
        &self,
        host: &Host,
        token: &str,
        typ: &str,
        age: i64,
    ) -> Result<Option<Value>> {
        let Some(h) = header(token, typ) else {
            return Ok(None);
        };
        let lookup = || {
            let keys = self.keys.lock().unwrap();
            match h["kid"].as_str() {
                Some(id) => keys.trusted.get(id).copied(),
                None if keys.generation == 0 => keys.trusted.values().next().copied(),
                _ => None,
            }
        };
        let key = match lookup() {
            Some(k) => k,
            None if h.get("kid").is_some() => {
                self.refresh(host).await?;
                lookup().context("Unrecognized key")?
            }
            _ => return Ok(None),
        };
        let Some(v) = verify(&key, token) else {
            return Ok(None);
        };
        let (Some(iat), Some(exp)) = (v["iat"].as_i64(), v["exp"].as_i64()) else {
            return Ok(None);
        };
        let now = Utc::now().timestamp();
        if v["iss"] != self.issuer()
            || v["aud"] != format!("t3-env:{}", host.env)
            || v["environmentId"] != host.env
            || field(&v, "sub").is_err()
            || field(&v, "jti").is_err()
            || iat > now + 60
            || iat < now - age - 60
            || exp <= now - 60
            || exp <= iat
            || exp.saturating_sub(iat) > age
            || v.get("nbf")
                .is_some_and(|n| n.as_i64().is_none_or(|s| s > now + 60))
        {
            return Ok(None);
        }
        self.verified.notify_one();
        Ok(Some(v))
    }

    pub async fn follow(&self, host: &Host) -> std::time::Duration {
        use std::time::Duration;
        if self.refresh(host).await.is_err() {
            return Duration::from_secs(60);
        }
        let _guard = self.refresh.lock().await;
        let keys = self.keys.lock().unwrap().clone();
        if keys.trusted.len() < 2 || !host.matches(self) {
            return Duration::from_secs(86400);
        }
        let body =
            json!({"generation":keys.generation,"keys":keys.trusted.keys().collect::<Vec<_>>()});
        if let Ok(data) = self.post(host, "mint-key-readiness", body).await {
            let seconds = data["retryAfterSeconds"]
                .as_u64()
                .unwrap_or(900)
                .clamp(30, 86400);
            if self.follow_manifests(host, keys, data).is_ok() {
                return Duration::from_secs(seconds);
            }
        }
        Duration::from_secs(60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_requires_a_trusted_signer_and_cannot_restore_a_retired_key() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let other = tempfile::tempdir()?;
        let old = Identity::open(dir.path())?;
        let fresh = Identity::open(other.path())?;
        let public = |key: &Identity| <[u8; 32]>::try_from(key.0.public_key().as_ref()).unwrap();
        let issuer = "https://relay.example";
        let manifest = |signer: &Identity, next: &Identity, generation: u64| {
            let head =
                json!({"typ":"t3-relay-key-manifest+jwt","alg":"EdDSA","kid":kid(&public(signer))});
            let body = json!({"iss":issuer,"gen":generation,"keys":[{
                "kid":kid(&public(next)),"alg":"EdDSA","jwk":{"kty":"OKP","crv":"Ed25519","x":URL.encode(public(next))}
            }]});
            let signed = format!(
                "{}.{}",
                URL.encode(head.to_string()),
                URL.encode(body.to_string())
            );
            format!(
                "{signed}.{}",
                URL.encode(signer.0.sign(signed.as_bytes()).as_ref())
            )
        };
        let mut keys = Keys::pin(&format!("{}\n", old.public()))?;
        assert!(keys.advance(&manifest(&fresh, &fresh, 1), issuer).is_none());
        let verified = manifest(&old, &fresh, 1);
        assert!(keys.advance(&verified, "https://other.example").is_none());
        assert!(keys.advance(&verified, issuer).is_some());
        let mut keys: Keys = serde_json::from_value(serde_json::to_value(&keys)?)?;
        keys.validate()?;
        assert!(keys.advance(&manifest(&old, &old, 2), issuer).is_none());
        assert!(keys.advance(&manifest(&fresh, &old, 1), issuer).is_none());
        assert_eq!(
            keys.trusted.values().copied().collect::<Vec<_>>(),
            vec![public(&fresh)]
        );
        Ok(())
    }
}
