//! The real-binary check is `#[ignore]`d: it needs the unpacked Player, which
//! cannot be committed. Run it with `CORDIAL_MAC_EXE=<path> cargo test -p
//! cordial-update -- --ignored live_signature`.

use super::*;

const CD: &[u8] = include_bytes!("fixtures/cd.bin");
const CMS: &[u8] = include_bytes!("fixtures/cms.der");
/// SHA-256 of the fixture root's DER.
const FIXTURE_ROOT: [u8; 32] = [
    0xbe, 0xaa, 0x15, 0x26, 0x0a, 0x99, 0xbc, 0xb8, 0xa9, 0xf7, 0x84, 0x34, 0xe0, 0xa7, 0xa8, 0x45,
    0x3e, 0xd4, 0x7d, 0xff, 0xf7, 0x31, 0xbe, 0xe1, 0xce, 0x77, 0x58, 0xfb, 0x79, 0x1c, 0x96, 0x14,
];
const FIXTURE_TEAM: &str = "TESTTEAM01";

fn fixture() -> Trust<'static> {
    Trust {
        root_sha256: FIXTURE_ROOT,
        team_id: FIXTURE_TEAM,
    }
}

#[test]
fn garbage_is_malformed_not_a_panic() {
    for bytes in [
        &b""[..],
        &[0x30, 0x00],
        &[0x30, 0x84, 0xff, 0xff, 0xff, 0xff],
        &[0xff; 64],
    ] {
        assert!(verify_cms(bytes, b"x", &Trust::ROBLOX).is_err());
    }
}

#[test]
fn the_fixture_chain_verifies_to_its_pinned_root_and_team() {
    let signer = verify_cms(CMS, CD, &fixture()).expect("fixture verifies");
    assert_eq!(signer.team_id, FIXTURE_TEAM);
    assert!(signer.common_name.contains("TESTTEAM01"));
}

#[test]
fn each_thing_that_is_pinned_or_signed_is_refused_when_it_differs() {
    let mut other_cd = CD.to_vec();
    other_cd[10] ^= 1;
    assert_eq!(
        verify_cms(CMS, &other_cd, &fixture()),
        Err(Failure::DigestMismatch)
    );
    let team = Trust {
        team_id: "OTHERTEAM1",
        ..fixture()
    };
    assert_eq!(
        verify_cms(CMS, CD, &team),
        Err(Failure::WrongTeam {
            found: FIXTURE_TEAM.into()
        })
    );
    let root = Trust {
        root_sha256: [7; 32],
        ..fixture()
    };
    assert_eq!(verify_cms(CMS, CD, &root), Err(Failure::NotPinnedRoot));
    // The real Apple root is not the fixture's, so Apple's pin refuses it: a
    // chain that merely looks right does not pass.
    assert!(verify_cms(
        CMS,
        CD,
        &Trust {
            team_id: FIXTURE_TEAM,
            ..Trust::ROBLOX
        }
    )
    .is_err());
}

#[test]
fn a_flipped_byte_in_any_certificate_or_in_the_signature_fails() {
    // The fixture is detached with no unsigned attributes, so past the front
    // matter every byte is covered: certificate bytes by a signature or the root
    // pin, the rest by the signed attributes.
    let mut quiet = Vec::new();
    for i in (60..CMS.len()).step_by(7) {
        let mut m = CMS.to_vec();
        m[i] ^= 1;
        if verify_cms(&m, CD, &fixture()).is_ok() {
            quiet.push(i);
        }
    }
    // Two-byte ASN.1 NULL parameters are the one thing that goes unnoticed.
    assert!(quiet.len() <= 4, "{quiet:?}");
}

#[test]
fn the_pinned_root_is_a_sha256() {
    assert_eq!(APPLE_ROOT_SHA256.len(), 32);
    assert_eq!(ROBLOX_TEAM_ID.len(), 10);
}

#[test]
#[ignore = "needs the real Roblox Player executable, via CORDIAL_MAC_EXE"]
fn live_signature_verifies_and_every_mutation_fails() {
    let exe = std::env::var("CORDIAL_MAC_EXE").expect("CORDIAL_MAC_EXE");
    let bytes = std::fs::read(exe).unwrap();
    let (cd, cms) = super::super::codesign::signature_parts(&bytes).expect("signature parts");
    let signer = verify_cms(&cms, &cd, &Trust::ROBLOX).expect("real signature verifies");
    assert_eq!(signer.team_id, ROBLOX_TEAM_ID);
    println!("{signer:?}");

    // Control: each of these must fail, or the check above proves nothing.
    let mut other_cd = cd.clone();
    other_cd[40] ^= 1;
    assert_eq!(
        verify_cms(&cms, &other_cd, &Trust::ROBLOX),
        Err(Failure::DigestMismatch)
    );
    let wrong_team = Trust {
        root_sha256: APPLE_ROOT_SHA256,
        team_id: "AAAAAAAAAA",
    };
    assert!(matches!(
        verify_cms(&cms, &cd, &wrong_team),
        Err(Failure::WrongTeam { .. })
    ));
    let wrong_root = Trust {
        root_sha256: [0; 32],
        team_id: ROBLOX_TEAM_ID,
    };
    assert!(verify_cms(&cms, &cd, &wrong_root).is_err());
    // Which bytes can change without the signature failing? Anything that is
    // neither a certificate (signature-checked or hash-pinned), the signed
    // attributes, nor the signature itself is not read, and must be harmless
    // framing: the SignedData version and digest-algorithm list at the front, and
    // the Player's ~4 KB timestamp token after the signature (unsigned
    // attributes, ignored: the signing time relied on is the signer's own
    // claim, said so in the module).
    let mut ignored: Vec<std::ops::Range<usize>> = Vec::new();
    for i in (0..cms.len()).step_by(2) {
        let mut m = cms.clone();
        m[i] ^= 0x01;
        if verify_cms(&m, &cd, &Trust::ROBLOX).is_ok() {
            match ignored.last_mut() {
                Some(r) if r.end + 2 >= i => r.end = i + 1,
                _ => ignored.push(i..i + 1),
            }
        }
    }
    println!(
        "bytes whose change goes unnoticed, of {}: {ignored:?}",
        cms.len()
    );
    // What may go unnoticed: the front matter (version, digest list), one- and
    // two-byte spots (an ASN.1 NULL parameter, a version integer), and the
    // trailing timestamp token. A byte of a certificate, the signed attributes or
    // the signature is none of those, so it must have failed.
    let harmless = |r: &std::ops::Range<usize>| {
        r.start < 52 || r.end - r.start <= 3 || r.start >= cms.len() / 2
    };
    assert!(ignored.iter().all(harmless), "{ignored:?}");
}
