//! Wake-up pushes (Web Push, RFC 8291 + RFC 8292).
//!
//! A phone that holds a connection open all day pays for it in battery, so an
//! idle phone runs nothing at all. Its paired devices wake it by posting an
//! encrypted message straight to its push service. No Wisp server takes part.

use anyhow::{Context, Result, anyhow, bail};
use data_encoding::BASE64URL_NOPAD as B64;
use ring::{
    aead, agreement, hkdf,
    rand::{SecureRandom, SystemRandom},
    signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair},
};

use crate::proto::WakeTarget;

/// A push service keeps an undelivered wake-up this long, so a phone that was
/// switched off still collects its files when it comes back.
const TTL_SECS: u32 = 3 * 24 * 3600;
const RECORD_SIZE: u32 = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Urgency {
    /// Wakes the device even in deep sleep.
    High,
    Normal,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PushResult {
    Sent,
    /// The subscription no longer exists; the peer will hand out a new one.
    Gone,
}

/// Creates the signing key a device shares with its peers.
pub fn generate_vapid() -> Result<String> {
    let doc = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new())
        .map_err(|_| anyhow!("could not create a push key"))?;
    Ok(B64.encode(doc.as_ref()))
}

/// The public half, in the form push services expect at registration.
pub fn vapid_public(pkcs8: &str) -> Result<String> {
    Ok(B64.encode(load_key(pkcs8)?.public_key().as_ref()))
}

fn load_key(pkcs8: &str) -> Result<EcdsaKeyPair> {
    let der = B64.decode(pkcs8.as_bytes())?;
    EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &der, &SystemRandom::new())
        .map_err(|_| anyhow!("invalid push key"))
}

pub async fn push(
    http: &reqwest::Client,
    target: &WakeTarget,
    body: &[u8],
    urgency: Urgency,
) -> Result<PushResult> {
    let url = reqwest::Url::parse(&target.url)?;
    if url.scheme() != "https" {
        bail!("push address is not https");
    }
    let response = http
        .post(url.clone())
        .header("TTL", TTL_SECS)
        .header(
            "Urgency",
            match urgency {
                Urgency::High => "high",
                Urgency::Normal => "normal",
            },
        )
        // Repeated wake-ups replace each other while the phone is offline.
        .header("Topic", "wisp")
        .header("Content-Encoding", "aes128gcm")
        .header("Authorization", authorization(target, &url)?)
        .body(encrypt(target, body)?)
        .send()
        .await?;
    match response.status().as_u16() {
        200..=299 => Ok(PushResult::Sent),
        404 | 410 => Ok(PushResult::Gone),
        code => {
            let text = response.text().await.unwrap_or_default();
            bail!(
                "push service answered {code}: {}",
                text.chars().take(200).collect::<String>()
            )
        }
    }
}

fn authorization(target: &WakeTarget, url: &reqwest::Url) -> Result<String> {
    let key = load_key(&target.vapid_pkcs8)?;
    let exp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs()
        + 12 * 3600;
    let header = B64.encode(br#"{"typ":"JWT","alg":"ES256"}"#);
    let claims = serde_json::json!({ "aud": url.origin().ascii_serialization(), "exp": exp });
    let signed = format!("{header}.{}", B64.encode(claims.to_string().as_bytes()));
    let signature = key
        .sign(&SystemRandom::new(), signed.as_bytes())
        .map_err(|_| anyhow!("could not sign push"))?;
    Ok(format!(
        "vapid t={signed}.{}, k={}",
        B64.encode(signature.as_ref()),
        B64.encode(key.public_key().as_ref())
    ))
}

struct Len(usize);
impl hkdf::KeyType for Len {
    fn len(&self) -> usize {
        self.0
    }
}

fn expand<const N: usize>(prk: &hkdf::Prk, info: &[&[u8]]) -> Result<[u8; N]> {
    let mut out = [0u8; N];
    prk.expand(info, Len(N))
        .and_then(|okm| okm.fill(&mut out))
        .map_err(|_| anyhow!("key derivation failed"))?;
    Ok(out)
}

fn encrypt(target: &WakeTarget, plaintext: &[u8]) -> Result<Vec<u8>> {
    let rng = SystemRandom::new();
    let peer_public = B64.decode(target.p256dh.as_bytes()).context("push key")?;
    let auth = B64.decode(target.auth.as_bytes()).context("push secret")?;

    let ephemeral = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng)
        .map_err(|_| anyhow!("could not create a key"))?;
    let public = ephemeral
        .compute_public_key()
        .map_err(|_| anyhow!("could not create a key"))?;
    let mut salt = [0u8; 16];
    rng.fill(&mut salt).map_err(|_| anyhow!("no randomness"))?;

    let ikm: [u8; 32] = agreement::agree_ephemeral(
        ephemeral,
        &agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, &peer_public),
        |shared| {
            let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, &auth).extract(shared);
            expand(&prk, &[b"WebPush: info\0", &peer_public, public.as_ref()])
        },
    )
    .map_err(|_| anyhow!("invalid push key"))??;
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, &salt).extract(&ikm);
    let key: [u8; 16] = expand(&prk, &[b"Content-Encoding: aes128gcm\0"])?;
    let nonce: [u8; 12] = expand(&prk, &[b"Content-Encoding: nonce\0"])?;

    let mut record = plaintext.to_vec();
    record.push(2); // last-record delimiter
    aead::LessSafeKey::new(
        aead::UnboundKey::new(&aead::AES_128_GCM, &key).map_err(|_| anyhow!("bad key"))?,
    )
    .seal_in_place_append_tag(
        aead::Nonce::assume_unique_for_key(nonce),
        aead::Aad::empty(),
        &mut record,
    )
    .map_err(|_| anyhow!("encryption failed"))?;

    let mut out = Vec::with_capacity(86 + record.len());
    out.extend_from_slice(&salt);
    out.extend_from_slice(&RECORD_SIZE.to_be_bytes());
    out.push(public.as_ref().len() as u8);
    out.extend_from_slice(public.as_ref());
    out.extend_from_slice(&record);
    if out.len() > RECORD_SIZE as usize {
        bail!("wake-up message too large");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::elliptic_curve::sec1::ToSec1Point;

    /// Decrypts with independent key agreement, the way a phone does.
    #[test]
    fn subscriber_can_decrypt() {
        let secret = p256::SecretKey::from_slice(&[7u8; 32]).unwrap();
        let public = secret.public_key().to_sec1_point(false);
        let auth = [9u8; 16];
        let target = WakeTarget {
            url: "https://push.example/x".into(),
            p256dh: B64.encode(public.as_bytes()),
            auth: B64.encode(&auth),
            vapid_pkcs8: generate_vapid().unwrap(),
        };
        let body = encrypt(&target, b"hello").unwrap();

        let (salt, rest) = body.split_at(16);
        assert_eq!(rest[4], 65);
        let (sender_public, record) = rest[5..].split_at(65);
        let sender = p256::PublicKey::from_sec1_bytes(sender_public).unwrap();
        let shared = p256::ecdh::diffie_hellman(secret.to_nonzero_scalar(), sender.as_affine());
        let prk =
            hkdf::Salt::new(hkdf::HKDF_SHA256, &auth).extract(shared.raw_secret_bytes().as_slice());
        let ikm: [u8; 32] = expand(
            &prk,
            &[b"WebPush: info\0", public.as_bytes(), sender_public],
        )
        .unwrap();
        let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, salt).extract(&ikm);
        let key: [u8; 16] = expand(&prk, &[b"Content-Encoding: aes128gcm\0"]).unwrap();
        let nonce: [u8; 12] = expand(&prk, &[b"Content-Encoding: nonce\0"]).unwrap();
        let mut record = record.to_vec();
        let plain =
            aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_128_GCM, &key).unwrap())
                .open_in_place(
                    aead::Nonce::assume_unique_for_key(nonce),
                    aead::Aad::empty(),
                    &mut record,
                )
                .unwrap();
        assert_eq!(plain, b"hello\x02");
    }

    #[test]
    fn vapid_header_verifies() {
        let target = WakeTarget {
            url: "https://push.example/x/y".into(),
            p256dh: String::new(),
            auth: String::new(),
            vapid_pkcs8: generate_vapid().unwrap(),
        };
        let header = authorization(&target, &target.url.parse().unwrap()).unwrap();
        let (token, key) = header
            .strip_prefix("vapid t=")
            .unwrap()
            .split_once(", k=")
            .unwrap();
        assert_eq!(key, vapid_public(&target.vapid_pkcs8).unwrap());
        let (signed, signature) = token.rsplit_once('.').unwrap();
        ring::signature::UnparsedPublicKey::new(
            &ring::signature::ECDSA_P256_SHA256_FIXED,
            B64.decode(key.as_bytes()).unwrap(),
        )
        .verify(
            signed.as_bytes(),
            &B64.decode(signature.as_bytes()).unwrap(),
        )
        .unwrap();
        let claims = B64
            .decode(signed.split('.').nth(1).unwrap().as_bytes())
            .unwrap();
        let claims: serde_json::Value = serde_json::from_slice(&claims).unwrap();
        assert_eq!(claims["aud"], "https://push.example");
    }
}
