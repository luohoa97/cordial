use super::*;
use crate::rosemary::tests::b64;
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, KeyPair as _, ECDSA_P256_SHA256_ASN1_SIGNING};
use serde_json::Value;

const SUMS: &[u8] = include_bytes!("fixtures/SHA256SUMS");
const BUNDLE: &str = include_str!("fixtures/SHA256SUMS.cosign.bundle");
const SIGNER: Signer<'static> = Signer {
    workflow: "https://github.com/luohoa97/cordial/.github/workflows/attach-to-release.yml@refs/tags/v0.37.9",
    repository_id: "1318877553",
    git_ref: "refs/tags/v0.37.9",
};

fn refusal(result: Result<(), String>, about: &str) {
    let why = result.expect_err(about);
    assert!(why.contains(about), "{why:?} is not about {about:?}");
}

#[test]
fn a_published_release_verifies() {
    assert_eq!(verify(BUNDLE, SUMS, &SIGNER), Ok(()));
}

#[test]
fn a_changed_list_is_refused() {
    let mut sums = SUMS.to_vec();
    sums[0] ^= 1;
    refusal(verify(BUNDLE, &sums, &SIGNER), "another file");
    refusal(verify(BUNDLE, b"", &SIGNER), "another file");
}

#[test]
fn a_signature_by_anybody_else_is_refused() {
    let workflow = SIGNER.workflow.replace("0.37.9", "0.37.8");
    refusal(verify(BUNDLE, SUMS, &Signer { workflow: &workflow, ..SIGNER }), "another workflow or tag");
    refusal(verify(BUNDLE, SUMS, &Signer { git_ref: "refs/tags/v0.37.8", ..SIGNER }), "another tag");
    // What another repository gets by calling this one's reusable workflow.
    refusal(verify(BUNDLE, SUMS, &Signer { repository_id: "131887755", ..SIGNER }), "another repository");
}

#[test]
fn a_bundle_in_another_shape_is_refused() {
    for bundle in ["", "{}", "[]", r#"{"mediaType":"application/vnd.dev.sigstore.bundle.v0.3+json"}"#] {
        refusal(verify(bundle, SUMS, &SIGNER), "not a cosign 2 bundle");
    }
}

/// Every field the log signed, and its signature.
#[test]
fn a_changed_entry_is_refused() {
    let real: Value = serde_json::from_str(BUNDLE).unwrap();
    for (field, value) in [
        ("/rekorBundle/Payload/integratedTime", Value::from(1)),
        ("/rekorBundle/Payload/logIndex", Value::from(1)),
        ("/rekorBundle/Payload/logID", Value::from("00")),
        ("/rekorBundle/Payload/body", Value::from(b64(b"{}"))),
        ("/rekorBundle/SignedEntryTimestamp", Value::from(b64(b"no"))),
    ] {
        let mut changed = real.clone();
        *changed.pointer_mut(field).unwrap() = value;
        refusal(verify(&changed.to_string(), SUMS, &SIGNER), "did not sign this entry");
    }
}

/// The checks behind the log's signature, with a log that signs anything.
#[test]
fn an_honest_log_is_not_enough() {
    let random = SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &random).unwrap();
    let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &random).unwrap();
    let log = b64(&[P256, pair.public_key().as_ref()].concat());
    let trust = Trust { log: &log, ca: SIGSTORE.ca };
    let logged = |change: &dyn Fn(&mut Payload, &mut Value)| {
        let mut bundle: Value = serde_json::from_str(BUNDLE).unwrap();
        let mut payload: Payload = serde_json::from_value(bundle["rekorBundle"]["Payload"].take()).unwrap();
        let mut entry: Value = serde_json::from_slice(&b64_decode(&payload.body).unwrap()).unwrap();
        change(&mut payload, &mut entry);
        payload.body = b64(entry.to_string().as_bytes());
        let signature = pair.sign(&random, &serde_json::to_vec(&payload).unwrap()).unwrap();
        bundle["rekorBundle"]["SignedEntryTimestamp"] = b64(signature.as_ref()).into();
        bundle["rekorBundle"]["Payload"] = serde_json::to_value(payload).unwrap();
        verify_under(&bundle.to_string(), SUMS, &SIGNER, &trust)
    };

    assert_eq!(logged(&|_, _| {}), Ok(()), "the control");
    for shift in [-3600, 3600] {
        let late = logged(&|payload, _| payload.integrated_time = payload.integrated_time.strict_add_signed(shift));
        refusal(late, "not valid when");
    }
    let signature = b64(pair.sign(&random, SUMS).unwrap().as_ref());
    refusal(logged(&|_, entry| entry["spec"]["signature"]["content"] = signature.clone().into()), "key did not sign");
    refusal(logged(&|_, entry| entry["kind"] = "intoto".into()), "another kind");

    // One bit of the repository's number, inside the part its CA signed.
    let forged = logged(&|_, entry| {
        let held = &mut entry["spec"]["signature"]["publicKey"]["content"];
        let mut der = pem(&b64_decode(held.as_str().unwrap()).unwrap()).unwrap();
        let at = der.windows(10).position(|w| w == SIGNER.repository_id.as_bytes()).unwrap();
        der[at] ^= 1;
        let pem = format!("-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n", b64(&der));
        *held = b64(pem.as_bytes()).into();
    });
    refusal(forged, "CA did not issue");
}

#[test]
fn times_read_as_the_calendar_has_them() {
    assert_eq!(calendar(0), 19_700_101_000_000);
    assert_eq!(calendar(951_827_696), 20_000_229_123_456);
    assert_eq!(calendar(1_798_862_238), 20_270_102_035_718);
    assert_eq!(calendar(4_107_542_399), 21_000_228_235_959);
    assert_eq!(calendar(4_107_542_400), 21_000_301_000_000);
}
