//! Whether a file was signed by this project's release workflow, from the bundle
//! `cosign sign-blob --bundle` writes and without the network
//! ([ADR-111](../../../docs/adr/ADR-111-an-appimage-replaces-itself-on-request.md)).
//!
//! Established: Sigstore's log signed the entry, which names the file's SHA-256; the entry's
//! certificate came from Sigstore's CA and was valid when the log took it; its key signed the
//! file; and GitHub vouched, in the certificate, for the workflow, the repository and the tag.
//!
//! **Not established:** that the log still holds the entry, or that the certificate is in a
//! certificate log. Only cosign 2's bundle format is read. Another format, or keys Sigstore has
//! since replaced, is refused.

use crate::mac::chain::{bit_string_body, head};
use crate::mac::der::{self, Bad, Reader};
use crate::rosemary::b64_decode;
use crate::Sha256Hash;
use ring::signature::{EcdsaVerificationAlgorithm, UnparsedPublicKey, ECDSA_P256_SHA256_ASN1, ECDSA_P384_SHA384_ASN1};
use serde::{Deserialize, Serialize};

/// Who has to have signed.
pub struct Signer<'a> {
    /// The workflow file and ref, as the certificate's subject spells them.
    pub workflow: &'a str,
    /// GitHub's number for the repository the run was in. The subject alone is not enough: any
    /// repository can call a public reusable workflow, and its certificate then has the same
    /// subject. A number, because a deleted account's name can be registered again.
    pub repository_id: &'a str,
    pub git_ref: &'a str,
}

struct Trust<'a> {
    /// SubjectPublicKeyInfo, in base64, as Sigstore's `trusted_root.json` has them.
    log: &'a str,
    ca: &'a str,
}

/// `rekor.sigstore.dev`, and the intermediate of `fulcio.sigstore.dev`, whose certificate ends
/// in October 2031.
const SIGSTORE: Trust<'static> = Trust {
    log: "MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAE2G2Y+2tabdTV5BcGiBIx0a9fAFwrkBbmLSGtks4L3qX6yYY0zufBnhC8Ur/iy55GhWP/9A/bY2LhC30M9+RYtw==",
    ca: "MHYwEAYHKoZIzj0CAQYFK4EEACIDYgAE8RVS/ysH+NOvuDZyPIZtilgUF9NlarYpAd9HP1vBBH1U5CV77LSS7s0ZiH4nE7Hv7ptS6LvvR/STk798LVgMzLlJ4HeIfF3tHSaexLcYpSASr1kS0N/RgBJz/9jWCiXn",
};

const GITHUB_ACTIONS: &str = "https://token.actions.githubusercontent.com";

/// SubjectPublicKeyInfo up to the point, for the two curves in use.
const P256: &[u8] = &[
    0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce,
    0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
];
const P384: &[u8] = &[
    0x30, 0x76, 0x30, 0x10, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x05, 0x2b, 0x81, 0x04, 0x00,
    0x22, 0x03, 0x62, 0x00,
];

const OID_ALT_NAME: &[u8] = &[0x55, 0x1d, 0x11];
/// A URI in a SubjectAltName.
const URI: u8 = 0x86;
const UTF8_STRING: u8 = 0x0c;

/// 1.3.6.1.4.1.57264.1.`n`, Fulcio's own extensions
/// (<https://github.com/sigstore/fulcio/blob/main/docs/oid-info.md>).
const fn fulcio(n: u8) -> [u8; 10] {
    [0x2b, 0x06, 0x01, 0x04, 0x01, 0x83, 0xbf, 0x30, 0x01, n]
}
const OID_ISSUER: [u8; 10] = fulcio(8);
const OID_SOURCE_REF: [u8; 10] = fulcio(14);
const OID_SOURCE_REPOSITORY_ID: [u8; 10] = fulcio(15);

#[derive(Deserialize)]
struct Bundle {
    #[serde(rename = "rekorBundle")]
    logged: Logged,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Logged {
    signed_entry_timestamp: String,
    payload: Payload,
}

/// What the log signs is this as JSON with no spaces and the keys in this order.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Payload {
    body: String,
    integrated_time: u64,
    #[serde(rename = "logID")]
    log_id: String,
    log_index: u64,
}

/// Whether `bundle` is `signer`'s signature on `file`. An error says what was wrong, for a log.
pub fn verify(bundle: &str, file: &[u8], signer: &Signer<'_>) -> Result<(), String> {
    verify_under(bundle, file, signer, &SIGSTORE)
}

fn verify_under(bundle: &str, file: &[u8], signer: &Signer<'_>, trust: &Trust<'_>) -> Result<(), String> {
    let Bundle { logged } = serde_json::from_str(bundle).map_err(|e| format!("not a cosign 2 bundle: {e}"))?;
    let payload = serde_json::to_vec(&logged.payload).map_err(|e| e.to_string())?;
    let promise = base64(&logged.signed_entry_timestamp)?;
    if !signed(&ECDSA_P256_SHA256_ASN1, P256, &base64(trust.log)?, &payload, &promise) {
        return Err("the transparency log did not sign this entry".into());
    }

    // The bundle repeats the signature and the certificate outside the entry. Only the entry's
    // are read, so the two cannot disagree.
    let entry: serde_json::Value =
        serde_json::from_slice(&base64(&logged.payload.body)?).map_err(|e| format!("the log entry: {e}"))?;
    let text =
        |path: &str| entry.pointer(path).and_then(|v| v.as_str()).ok_or_else(|| format!("no {path} in the entry"));
    if text("/kind")? != "hashedrekord" {
        return Err("the log entry is of another kind".into());
    }
    let digest = format!("{}:{}", text("/spec/data/hash/algorithm")?, text("/spec/data/hash/value")?);
    if digest != Sha256Hash::of(file).to_string() {
        return Err("the signature is on another file".into());
    }
    let signature = base64(text("/spec/signature/content")?)?;
    let certificate = pem(&base64(text("/spec/signature/publicKey/content")?)?)?;

    let key = check_certificate(&certificate, logged.payload.integrated_time, signer, trust)?;
    match signed(&ECDSA_P256_SHA256_ASN1, P256, &key, file, &signature) {
        true => Ok(()),
        false => Err("the certificate's key did not sign this file".into()),
    }
}

/// The key of `certificate`, once its CA, its dates and everything it says about its holder have
/// been checked.
fn check_certificate(
    certificate: &[u8],
    logged_at: u64,
    signer: &Signer<'_>,
    trust: &Trust<'_>,
) -> Result<Vec<u8>, String> {
    let bad = |Bad(why): Bad| format!("the certificate: {why}");
    let outer = Reader::new(certificate).expect(der::SEQUENCE).map_err(bad)?;
    let mut r = Reader::new(outer.content);
    let tbs = r.expect(der::SEQUENCE).map_err(bad)?;
    r.expect(der::SEQUENCE).map_err(bad)?;
    let signature = bit_string_body(r.expect(der::BIT_STRING).map_err(bad)?).map_err(bad)?;
    if !signed(&ECDSA_P384_SHA384_ASN1, P384, &base64(trust.ca)?, tbs.full, signature) {
        return Err("Sigstore's CA did not issue the certificate".into());
    }

    let mut t = Reader::new(tbs.content);
    let head = head(&mut t).map_err(bad)?;
    let mut validity = Reader::new(head.validity);
    let mut date = || validity.next().and_then(der::time).map_err(bad);
    if !(date()?..=date()?).contains(&calendar(logged_at)) {
        return Err("the certificate was not valid when the signature was logged".into());
    }

    let found = extensions(&mut t).map_err(bad)?;
    let only = |oid: &[u8]| {
        let mut values = found.iter().filter(|(o, _)| *o == oid).map(|(_, value)| *value);
        values.next().filter(|_| values.next().is_none()).ok_or("the certificate lacks a claim, or makes it twice")
    };
    let names = Reader::new(only(OID_ALT_NAME)?).expect(der::SEQUENCE).map_err(bad)?;
    for (what, value, tag, expected) in [
        ("another workflow or tag", names.content, URI, signer.workflow),
        ("something other than GitHub Actions", only(&OID_ISSUER)?, UTF8_STRING, GITHUB_ACTIONS),
        ("a run in another repository", only(&OID_SOURCE_REPOSITORY_ID)?, UTF8_STRING, signer.repository_id),
        ("a run at another tag", only(&OID_SOURCE_REF)?, UTF8_STRING, signer.git_ref),
    ] {
        let mut r = Reader::new(value);
        let said = r.expect(tag).map_err(bad)?.content;
        if said != expected.as_bytes() || !r.is_empty() {
            return Err(format!("signed by {what}: {:?}, not {expected:?}", String::from_utf8_lossy(said)));
        }
    }
    Ok(head.spki.full.to_vec())
}

/// An extension's OID and value.
type Extension<'a> = (&'a [u8], &'a [u8]);

/// From a reader [`head`] has left after the key.
fn extensions<'a>(t: &mut Reader<'a>) -> Result<Vec<Extension<'a>>, Bad> {
    let mut found = Vec::new();
    let Some(wrapped) = t.optional(der::CONTEXT_3)? else { return Ok(found) };
    let mut list = Reader::new(Reader::new(wrapped.content).expect(der::SEQUENCE)?.content);
    while !list.is_empty() {
        let mut one = Reader::new(list.expect(der::SEQUENCE)?.content);
        let oid = one.expect(der::OID)?.content;
        // `critical`, a boolean left out when it is false.
        one.optional(0x01)?;
        found.push((oid, one.expect(der::OCTET_STRING)?.content));
    }
    Ok(found)
}

fn signed(
    algorithm: &'static EcdsaVerificationAlgorithm,
    curve: &[u8],
    key: &[u8],
    message: &[u8],
    signature: &[u8],
) -> bool {
    key.strip_prefix(curve)
        .is_some_and(|point| UnparsedPublicKey::new(algorithm, point).verify(message, signature).is_ok())
}

fn base64(text: &str) -> Result<Vec<u8>, String> {
    b64_decode(text).ok_or_else(|| "something in the bundle is not base64".into())
}

fn pem(text: &[u8]) -> Result<Vec<u8>, String> {
    let text = std::str::from_utf8(text).map_err(|e| e.to_string())?;
    let body = text.trim().strip_prefix("-----BEGIN CERTIFICATE-----");
    let body = body.and_then(|rest| rest.strip_suffix("-----END CERTIFICATE-----"));
    base64(&body.ok_or("the log entry has no certificate")?.split_whitespace().collect::<String>())
}

/// Unix time as [`der::time`] has it, `YYYYMMDDHHMMSS`. The days are Hinnant's `civil_from_days`.
fn calendar(unix: u64) -> u64 {
    let (days, seconds) = (unix / 86_400 + 719_468, unix % 86_400);
    let (era, day) = (days / 146_097, days % 146_097);
    let year = (day - day / 1_460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let shifted = (5 * day + 2) / 153;
    let (day, month) = (day - (153 * shifted + 2) / 5 + 1, if shifted < 10 { shifted + 3 } else { shifted - 9 });
    let year = era * 400 + year + u64::from(month <= 2);
    (((year * 100 + month) * 100 + day) * 100 + seconds / 3_600) * 10_000 + seconds / 60 % 60 * 100 + seconds % 60
}

#[cfg(test)]
mod tests;
