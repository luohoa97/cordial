//! Synthetic Mach-O files, built here, because no Roblox binary may be
//! committed (AGENTS.md) and none can be downloaded where these run. They prove
//! the parser and the page hashing against the layout Apple documents; they do
//! not prove it against a real signed Roblox client, which has not been run.

use super::*;

const PAGE_LOG: u8 = 12;

fn put_be(v: &mut Vec<u8>, x: u32) {
    v.extend_from_slice(&x.to_be_bytes());
}

/// A thin 64-bit Mach-O of `code` bytes followed by an embedded signature whose
/// directory hashes `code` in 4 KiB pages, or `tamper`ed afterwards.
fn build(code: &[u8], ident: &str, team: Option<&str>) -> Vec<u8> {
    // Code directory.
    let fixed = 52usize;
    let ident_off = fixed;
    let team_off = ident_off + ident.len() + 1;
    let hash_off = team_off + team.map_or(0, |t| t.len() + 1);
    let pages = code.len().div_ceil(1 << PAGE_LOG);
    let mut dir = Vec::new();
    put_be(&mut dir, CSMAGIC_CODEDIRECTORY);
    put_be(&mut dir, (hash_off + pages * 32) as u32);
    put_be(&mut dir, VERSION_TEAM_ID);
    put_be(&mut dir, 0); // flags
    put_be(&mut dir, hash_off as u32);
    put_be(&mut dir, ident_off as u32);
    put_be(&mut dir, 0); // special slots
    put_be(&mut dir, pages as u32);
    put_be(&mut dir, code.len() as u32);
    dir.extend_from_slice(&[32, HASH_SHA256, 0, PAGE_LOG]);
    put_be(&mut dir, 0); // spare2
    put_be(&mut dir, 0); // scatter
    put_be(&mut dir, if team.is_some() { team_off as u32 } else { 0 });
    assert_eq!(dir.len(), fixed);
    dir.extend_from_slice(ident.as_bytes());
    dir.push(0);
    if let Some(t) = team {
        dir.extend_from_slice(t.as_bytes());
        dir.push(0);
    }
    for chunk in code.chunks(1 << PAGE_LOG) {
        dir.extend_from_slice(&Sha256::digest(chunk));
    }
    // SuperBlob with one index entry.
    let mut sig = Vec::new();
    put_be(&mut sig, CSMAGIC_EMBEDDED_SIGNATURE);
    put_be(&mut sig, (20 + dir.len()) as u32);
    put_be(&mut sig, 1);
    put_be(&mut sig, CSSLOT_CODEDIRECTORY);
    put_be(&mut sig, 20);
    sig.extend_from_slice(&dir);
    // Mach-O: header (32) + LC_CODE_SIGNATURE (16), then code, then signature.
    // The hashed region is the whole file up to the signature, so the header is
    // part of `code` here: build the header first and hash header + padding.
    let mut file = Vec::new();
    file.extend_from_slice(&MH_MAGIC_64.to_le_bytes());
    file.extend_from_slice(&0x0100_0007u32.to_le_bytes()); // x86_64
    file.extend_from_slice(&[0; 4]);
    file.extend_from_slice(&2u32.to_le_bytes());
    file.extend_from_slice(&1u32.to_le_bytes()); // ncmds
    file.extend_from_slice(&16u32.to_le_bytes());
    file.extend_from_slice(&[0; 8]);
    file.extend_from_slice(&LC_CODE_SIGNATURE.to_le_bytes());
    file.extend_from_slice(&16u32.to_le_bytes());
    file.extend_from_slice(&((48 + code.len()) as u32).to_le_bytes());
    file.extend_from_slice(&(sig.len() as u32).to_le_bytes());
    file.extend_from_slice(code);
    file.extend_from_slice(&sig);
    file
}

/// Re-hash the file's first `limit` bytes into the directory, so a test can
/// build a file whose pages match without hand-computing the header's share.
fn signed(code_body: &[u8], ident: &str, team: Option<&str>) -> Vec<u8> {
    // Pass one learns the size; pass two hashes the real prefix.
    let probe = build(code_body, ident, team);
    let sig_off = 48 + code_body.len();
    let prefix = probe[..sig_off].to_vec();
    let mut file = build(&prefix[48..], ident, team);
    // `build` hashed `prefix[48..]` alone; recompute over the full prefix.
    let dir_at = file.len() - (file.len() - sig_off) + 20;
    let pages = prefix.len().div_ceil(1 << PAGE_LOG);
    let hash_off = u32::from_be_bytes(file[dir_at + 16..dir_at + 20].try_into().unwrap()) as usize;
    file[dir_at + 32..dir_at + 36].copy_from_slice(&(prefix.len() as u32).to_be_bytes());
    file[dir_at + 28..dir_at + 32].copy_from_slice(&(pages as u32).to_be_bytes());
    let mut hashes = Vec::new();
    for chunk in prefix.chunks(1 << PAGE_LOG) {
        hashes.extend_from_slice(&Sha256::digest(chunk));
    }
    let end = dir_at + hash_off;
    file.truncate(end);
    file.extend_from_slice(&hashes);
    let dir_len = (hash_off + hashes.len()) as u32;
    file[dir_at + 4..dir_at + 8].copy_from_slice(&dir_len.to_be_bytes());
    let sb_len = 20 + dir_len;
    file[sig_off + 4..sig_off + 8].copy_from_slice(&sb_len.to_be_bytes());
    file[32 + 8 + 4..32 + 8 + 8].copy_from_slice(&sb_len.to_le_bytes());
    file
}

fn body(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i * 7 % 251) as u8).collect()
}

#[test]
fn a_consistent_file_reports_its_identifier_team_and_pages() {
    let file = signed(&body(10_000), "com.roblox.RobloxPlayer", Some("TEAM123456"));
    let report = check_slice(&file).expect("the pages match");
    assert_eq!(report.identifier, "com.roblox.RobloxPlayer");
    assert_eq!(report.team_id.as_deref(), Some("TEAM123456"));
    assert_eq!(report.pages_checked, 3);
}

#[test]
fn a_report_is_never_trusted_while_the_chain_is_unchecked() {
    let file = signed(&body(100), "x", None);
    let report = check_slice(&file).unwrap();
    assert_eq!(report.chain, Chain::NotChecked);
    assert!(!report.trusted());
}

#[test]
fn one_flipped_byte_names_the_page_it_is_in() {
    let mut file = signed(&body(10_000), "x", None);
    file[48 + 5000] ^= 1;
    assert_eq!(check_slice(&file), Err(Error::PageMismatch { index: 1 }));
}

#[test]
fn an_unsigned_file_is_refused_as_unsigned() {
    let mut file = signed(&body(100), "x", None);
    // Turn the one load command into something else.
    file[32..36].copy_from_slice(&0x19u32.to_le_bytes());
    assert_eq!(check_slice(&file), Err(Error::Unsigned));
}

#[test]
fn garbage_and_truncation_are_errors_and_not_panics() {
    assert_eq!(check_slice(b"not a macho"), Err(Error::NotMachO));
    let file = signed(&body(5000), "x", None);
    for cut in [0, 3, 31, 40, 60, file.len() - 40, file.len() - 1] {
        assert!(check_slice(&file[..cut]).is_err(), "cut at {cut}");
    }
}

#[test]
fn a_universal_file_is_searched_for_its_slice() {
    let thin = signed(&body(300), "x", None);
    let mut fat = Vec::new();
    put_be(&mut fat, FAT_MAGIC);
    put_be(&mut fat, 1);
    for w in [0x0100_0007u32, 3, 28, thin.len() as u32, 4] {
        put_be(&mut fat, w);
    }
    fat.extend_from_slice(&thin);
    let slice = slice_for(&fat, 0x0100_0007).unwrap();
    assert_eq!(check_slice(slice).unwrap().identifier, "x");
    assert_eq!(slice_for(&fat, 0x0100_000c), Err(Error::NoSuchSlice(0x0100_000c)));
    assert_eq!(slice_for(&thin, 0x0100_0007).unwrap().len(), thin.len());
}

/// Against a real unpacked Player, never committed: set `CORDIAL_MAC_EXE` to its
/// `Contents/MacOS/RobloxPlayer`.
#[test]
#[ignore = "needs a downloaded Roblox Player"]
fn live_real_executable_hashes_as_its_directory_records() {
    let path = std::env::var("CORDIAL_MAC_EXE").expect("set CORDIAL_MAC_EXE");
    let file = std::fs::read(path).unwrap();
    let cpu = u32::from_le_bytes(file[4..8].try_into().unwrap());
    let report = check_slice(slice_for(&file, cpu).unwrap()).expect("every page hashes as recorded");
    println!("cpu {cpu:#x} {report:?}");
    assert!(!report.trusted());
}

#[test]
fn trusted_needs_a_verified_chain_and_agreement_with_the_directory_s_own_claim() {
    let signer = Signer { common_name: "x".into(), team_id: "TEAM000001".into(), signed_at: 20260101000000 };
    let mut report = Report {
        identifier: "a".into(),
        team_id: Some("TEAM000001".into()),
        pages_checked: 1,
        chain: Chain::Verified(signer.clone()),
    };
    assert!(report.trusted());
    report.team_id = Some("TEAM000002".into());
    assert!(!report.trusted(), "a directory naming another team than the signer is not trusted");
    report.team_id = None;
    assert!(!report.trusted());
    report.team_id = Some("TEAM000001".into());
    report.chain = Chain::NotChecked;
    assert!(!report.trusted());
}

#[test]
#[ignore = "needs the real Roblox Player executable, via CORDIAL_MAC_EXE"]
fn live_verify_slice_trusts_the_real_player_and_refuses_it_for_another_team() {
    let bytes = std::fs::read(std::env::var("CORDIAL_MAC_EXE").unwrap()).unwrap();
    let slice = slice_for(&bytes, 0x0100_0007).unwrap();
    let report = verify_slice(slice, &Trust::ROBLOX).expect("the real Player verifies");
    assert!(report.trusted());
    assert_eq!(report.identifier, "com.roblox.RobloxPlayer");
    let other = Trust { team_id: "AAAAAAAAAA", ..Trust::ROBLOX };
    assert!(verify_slice(slice, &other).is_err());
    let mut damaged = slice.to_vec();
    damaged[4096 * 3 + 5] ^= 1;
    assert!(matches!(verify_slice(&damaged, &Trust::ROBLOX), Err(VerifyError::Layout(Error::PageMismatch { .. }))));
}
