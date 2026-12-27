//! Proving Roblox signed the archive, which is what makes an untrusted source acceptable
//! ([ADR-025](../../../docs/adr/ADR-025-fetching-from-a-third-party-mirror.md)). A file the user
//! supplies by hand takes the same check.
//!
//! APK Signature Scheme v2 and v3, written from Google's published specification. The signing
//! block sits between the ZIP entries and the central directory and is found by walking back from
//! the End of Central Directory record (which may be followed by a comment) to the central
//! directory offset, then reading the block's trailing size and magic.
//!
//! The digest covers three pieces: everything before the signing block, the central directory,
//! and the EOCD **with its central-directory offset replaced by the signing block's**. Without the
//! substitution every valid archive looks bad. Each 1 MiB chunk is digested with a `0xa5` prefix
//! and the concatenation with `0x5a`, so the two cannot collide.
//!
//! A v1-only archive is refused: v1 signs individual entries, not the file, so content can be
//! added, lost or reordered and still verify. A block that merely parses proves nothing, because
//! whoever supplied the archive supplied it: the signature over the signed data is verified with
//! the signer's key, that key must be the certificate's, **and** the content digest is recomputed
//! and compared.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// `APK Sig Block 42`, the eight-byte magic ending the signing block, twice
/// over. Sixteen bytes in total.
const BLOCK_MAGIC: &[u8; 16] = b"APK Sig Block 42";

/// The v2 signature scheme's block id, and v3's. v3.1 (`0x1b93ad61`) carries
/// rotation information for newer platforms; a build signed with it also
/// carries v2 or v3 for older ones, and this verifies those.
const BLOCK_ID_V2: u32 = 0x7109_871a;
const BLOCK_ID_V3: u32 = 0xf053_68c0;

/// The stripping-protection attribute, carried in v2 signed data and holding the highest scheme
/// version the same signer also applied.
///
/// This is the only downgrade protection. An archive signed with v2 and v3 verifies under either,
/// so deleting the v3 block leaves a genuinely v2-signed file, and preferring v3 does not help
/// once it is gone. The signed v2 data saying "I also signed with 3" cannot be edited without
/// breaking the v2 signature.
const ATTR_STRIPPING_PROTECTION: u32 = 0xbeef_f00d;

/// Signature algorithm ids, from the specification, which also name the content digest each one
/// signs. Only those with the chunked SHA-256 digest are accepted: SHA-512 is permitted by the
/// scheme, Android builds do not use it, and no real archive has tested it here.
const SIG_RSA_PSS_SHA256: u32 = 0x0101;
const SIG_RSA_PKCS1_SHA256: u32 = 0x0103;
const SIG_ECDSA_SHA256: u32 = 0x0201;

/// The chunk size the scheme fixes. Not tunable; it is part of the digest.
const CHUNK: usize = 1024 * 1024;

/// Why an archive was not accepted. Every variant names something a person can act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// Not a ZIP, or truncated below the smallest possible one.
    NotAnArchive,
    /// No End of Central Directory record. Truncated download, usually.
    NoEndOfCentralDirectory,
    /// A ZIP, but with no APK signing block: signed with v1 only, or not signed.
    NoSigningBlock,
    /// The block is there and does not parse. Corrupt, or not what it claims.
    MalformedSigningBlock(&'static str),
    /// Present, parsed, and the signature does not check out. This is the one
    /// that means somebody changed the file.
    SignatureInvalid(&'static str),
    /// The archive is properly signed, by a certificate Cordial does not trust.
    UntrustedCertificate { fingerprint: String },
    /// The v2 signature is valid and says the signer also applied a newer
    /// scheme, which is not in the file. Somebody removed it.
    SchemeStripped { claimed: u32 },
    /// Reading the file failed.
    Io(String),
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::NotAnArchive => write!(f, "this file is not a ZIP archive"),
            Refusal::NoEndOfCentralDirectory => {
                write!(f, "the archive has no end-of-central-directory record; it is truncated")
            }
            Refusal::NoSigningBlock => write!(
                f,
                "the archive carries no APK signing block, so it is unsigned or signed only with \
                 the v1 scheme, which cannot establish where it came from"
            ),
            Refusal::MalformedSigningBlock(why) => {
                write!(f, "the archive's signing block does not parse: {why}")
            }
            Refusal::SignatureInvalid(why) => {
                write!(f, "the archive's signature does not verify: {why}")
            }
            Refusal::UntrustedCertificate { fingerprint } => write!(
                f,
                "the archive is correctly signed, but by a certificate Cordial does not trust \
                 ({fingerprint})"
            ),
            Refusal::SchemeStripped { claimed } => write!(
                f,
                "the archive's v2 signature is valid and states that it was also signed with \
                 scheme v{claimed}, but no v{claimed} block is present; somebody removed it to \
                 force this verifier onto the weaker scheme"
            ),
            Refusal::Io(e) => write!(f, "could not read the archive: {e}"),
        }
    }
}

/// What a verified archive turned out to be signed by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signer {
    /// SHA-256 over the signing certificate's DER bytes, lowercase hex. This is
    /// what a pin is compared against, and what an error message quotes so that
    /// somebody adding a new pin can copy it.
    pub certificate_sha256: String,
}

/// A byte reader that cannot run off the end. Every length in a signing block is attacker-chosen,
/// so this returns an error where a slice index would panic.
struct Reader<'a> {
    buf: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Reader { buf, at: 0 }
    }
    fn remaining(&self) -> usize {
        self.buf.len() - self.at
    }
    fn u32(&mut self) -> Option<u32> {
        let b = self.take(4)?;
        Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn u64(&mut self) -> Option<u64> {
        let b = self.take(8)?;
        Some(u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
    }
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.at.checked_add(n)?;
        if end > self.buf.len() {
            return None;
        }
        let s = &self.buf[self.at..end];
        self.at = end;
        Some(s)
    }
    /// A length-prefixed sub-sequence, which is how the whole format is built.
    fn sized(&mut self) -> Option<Reader<'a>> {
        let n = self.u32()? as usize;
        Some(Reader::new(self.take(n)?))
    }
}

/// Where the interesting offsets are in a ZIP.
struct Layout {
    signing_block: (u64, u64),
    central_directory: u64,
    eocd: u64,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Find the End of Central Directory record, then the signing block before it.
fn locate(file: &mut File, len: u64) -> Result<Layout, Refusal> {
    if len < 22 {
        return Err(Refusal::NotAnArchive);
    }
    // The EOCD is last, but may be followed by a comment of up to 65535 bytes,
    // so it is searched for backwards rather than assumed to be at the end.
    let window = std::cmp::min(len, 22 + 65535) as usize;
    let start = len - window as u64;
    let mut tail = vec![0u8; window];
    file.seek(SeekFrom::Start(start)).map_err(|e| Refusal::Io(e.to_string()))?;
    file.read_exact(&mut tail).map_err(|e| Refusal::Io(e.to_string()))?;

    let eocd_rel = (0..=window.saturating_sub(22))
        .rev()
        .find(|&i| tail[i..i + 4] == [0x50, 0x4b, 0x05, 0x06])
        .ok_or(Refusal::NoEndOfCentralDirectory)?;
    let eocd = start + eocd_rel as u64;
    let cd_offset =
        u32::from_le_bytes([tail[eocd_rel + 16], tail[eocd_rel + 17], tail[eocd_rel + 18], tail[eocd_rel + 19]]) as u64;
    if cd_offset >= eocd {
        return Err(Refusal::NotAnArchive);
    }

    // The block ends immediately before the central directory: its last 24 bytes
    // are an 8-byte size and the 16-byte magic.
    if cd_offset < 24 {
        return Err(Refusal::NoSigningBlock);
    }
    let mut foot = [0u8; 24];
    file.seek(SeekFrom::Start(cd_offset - 24)).map_err(|e| Refusal::Io(e.to_string()))?;
    file.read_exact(&mut foot).map_err(|e| Refusal::Io(e.to_string()))?;
    if &foot[8..24] != BLOCK_MAGIC {
        return Err(Refusal::NoSigningBlock);
    }
    let size_at_end = u64::from_le_bytes(foot[0..8].try_into().expect("8 bytes"));
    // The block is `size` plus the leading 8-byte size field, and both size
    // fields must agree — the leading one is read during parsing.
    let block_start = cd_offset
        .checked_sub(size_at_end + 8)
        .ok_or(Refusal::MalformedSigningBlock("the block claims to be larger than the file"))?;
    Ok(Layout { signing_block: (block_start, cd_offset), central_directory: cd_offset, eocd })
}

/// One chunk's digest: `H(0xa5 || uint32le(len) || chunk)`.
fn chunk_digest(chunk: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update([0xa5u8]);
    h.update((chunk.len() as u32).to_le_bytes());
    h.update(chunk);
    h.finalize().into()
}

/// The scheme's chunked content digest over the three covered regions, with the EOCD's
/// central-directory offset replaced by the signing block's (see the module doc).
fn content_digest(file: &mut File, layout: &Layout, len: u64) -> Result<[u8; 32], Refusal> {
    use sha2::{Digest, Sha256};
    let mut chunks: Vec<[u8; 32]> = Vec::new();
    let mut buf = vec![0u8; CHUNK];

    let mut region = |file: &mut File, from: u64, to: u64, chunks: &mut Vec<[u8; 32]>| -> Result<(), Refusal> {
        let mut at = from;
        while at < to {
            let n = std::cmp::min(CHUNK as u64, to - at) as usize;
            file.seek(SeekFrom::Start(at)).map_err(|e| Refusal::Io(e.to_string()))?;
            file.read_exact(&mut buf[..n]).map_err(|e| Refusal::Io(e.to_string()))?;
            chunks.push(chunk_digest(&buf[..n]));
            at += n as u64;
        }
        Ok(())
    };

    region(file, 0, layout.signing_block.0, &mut chunks)?;
    region(file, layout.central_directory, layout.eocd, &mut chunks)?;

    let mut eocd = vec![0u8; (len - layout.eocd) as usize];
    file.seek(SeekFrom::Start(layout.eocd)).map_err(|e| Refusal::Io(e.to_string()))?;
    file.read_exact(&mut eocd).map_err(|e| Refusal::Io(e.to_string()))?;
    if eocd.len() < 20 {
        return Err(Refusal::NoEndOfCentralDirectory);
    }
    eocd[16..20].copy_from_slice(&(layout.signing_block.0 as u32).to_le_bytes());
    for piece in eocd.chunks(CHUNK) {
        chunks.push(chunk_digest(piece));
    }

    let mut top = Sha256::new();
    top.update([0x5au8]);
    top.update((chunks.len() as u32).to_le_bytes());
    for c in &chunks {
        top.update(c);
    }
    Ok(top.finalize().into())
}

/// Pull the public key and algorithm out of a DER SubjectPublicKeyInfo. Deliberately not a full
/// X.509 parser: less parsing of attacker-supplied DER is better.
fn spki(der: &[u8]) -> Option<(Vec<u8>, bool)> {
    fn tlv(b: &[u8]) -> Option<(u8, &[u8], &[u8])> {
        let tag = *b.first()?;
        let first = *b.get(1)? as usize;
        let (len, rest) = if first < 0x80 {
            (first, &b[2..])
        } else {
            let n = first & 0x7f;
            if n == 0 || n > 4 || b.len() < 2 + n {
                return None;
            }
            let mut v = 0usize;
            for &byte in &b[2..2 + n] {
                v = (v << 8) | byte as usize;
            }
            (v, &b[2 + n..])
        };
        if rest.len() < len {
            return None;
        }
        Some((tag, &rest[..len], &rest[len..]))
    }
    let (_, seq, _) = tlv(der)?;
    let (_, alg, after_alg) = tlv(seq)?;
    let (_, oid, _) = tlv(alg)?;
    // 1.2.840.113549.1.1.1 rsaEncryption, and 1.2.840.10045.2.1 id-ecPublicKey.
    let is_rsa = oid == [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];
    let (_, bits, _) = tlv(after_alg)?;
    // A BIT STRING's first content byte is the count of unused trailing bits.
    let key = bits.get(1..)?.to_vec();
    Some((key, is_rsa))
}

fn verify_signature(alg: u32, key_der: &[u8], signed: &[u8], sig: &[u8]) -> Result<(), Refusal> {
    use ring::signature;
    let (key, is_rsa) = spki(key_der).ok_or(Refusal::SignatureInvalid("the signer's public key does not parse"))?;
    let result = match (alg, is_rsa) {
        // Roblox signs with a 1104-bit RSA key, below the 2048-bit floor of `ring`'s ordinary
        // verifier, which refuses the genuine APK with "the signature does not match". Hence the
        // legacy-sized variant. This check is only as strong as Roblox's key; the certificate pin
        // carries the weight
        // ([ADR-025](../../../docs/adr/ADR-025-fetching-from-a-third-party-mirror.md)).
        (SIG_RSA_PKCS1_SHA256, true) => {
            signature::UnparsedPublicKey::new(&signature::RSA_PKCS1_1024_8192_SHA256_FOR_LEGACY_USE_ONLY, &key)
                .verify(signed, sig)
        }
        (SIG_RSA_PSS_SHA256, true) => {
            signature::UnparsedPublicKey::new(&signature::RSA_PSS_2048_8192_SHA256, &key).verify(signed, sig)
        }
        (SIG_ECDSA_SHA256, false) => {
            signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_ASN1, &key).verify(signed, sig)
        }
        // Deliberately not a catch-all "try them all". An algorithm this does
        // not know is one nobody has checked it against, and guessing would
        // turn an unsupported archive into a silently unverified one.
        _ => return Err(Refusal::SignatureInvalid("the archive is signed with an algorithm Cordial does not verify")),
    };
    result.map_err(|_| Refusal::SignatureInvalid("the signature does not match the signed data"))
}

/// The highest scheme version the v2 signer says it also applied, if it said.
///
/// `sd` must be positioned just past the certificate sequence. A missing or malformed attribute
/// is `None`, not an error: it is optional and older signers omit it. Present and naming a higher
/// scheme than the block here is [`Refusal::SchemeStripped`].
fn stripping_protection(sd: &mut Reader<'_>) -> Option<u32> {
    let mut attributes = sd.sized()?;
    while attributes.remaining() > 0 {
        let mut a = attributes.sized()?;
        let id = a.u32()?;
        if id == ATTR_STRIPPING_PROTECTION {
            return a.u32();
        }
    }
    None
}

/// Verify `path` and report who signed it.
///
/// Consults no pin: it establishes that the archive is intact and self-consistent. Whether the
/// certificate is Roblox's is [`verify_signed_by`]'s job, so that an error can tell "tampered
/// with" from "fine, but not Roblox's".
pub fn verify(path: &Path) -> Result<Signer, Refusal> {
    use sha2::{Digest, Sha256};
    let mut file = File::open(path).map_err(|e| Refusal::Io(e.to_string()))?;
    let len = file.metadata().map_err(|e| Refusal::Io(e.to_string()))?.len();
    let layout = locate(&mut file, len)?;

    let (start, end) = layout.signing_block;
    let size = (end - start) as usize;
    if size > 64 * 1024 * 1024 {
        return Err(Refusal::MalformedSigningBlock("the block is implausibly large"));
    }
    let mut block = vec![0u8; size];
    file.seek(SeekFrom::Start(start)).map_err(|e| Refusal::Io(e.to_string()))?;
    file.read_exact(&mut block).map_err(|e| Refusal::Io(e.to_string()))?;

    let mut r = Reader::new(&block);
    let declared = r.u64().ok_or(Refusal::MalformedSigningBlock("no leading size"))?;
    if declared + 8 != size as u64 {
        return Err(Refusal::MalformedSigningBlock("the two size fields disagree"));
    }

    // Walk the id-value pairs looking for v3 first, then v2: a build carrying
    // both is verified against the newer scheme, which is what the platform
    // does.
    let mut v2: Option<&[u8]> = None;
    let mut v3: Option<&[u8]> = None;
    while r.remaining() > 24 {
        let pair_len = r.u64().ok_or(Refusal::MalformedSigningBlock("a truncated pair"))? as usize;
        if pair_len < 4 {
            return Err(Refusal::MalformedSigningBlock("a pair shorter than its own id"));
        }
        let id = r.u32().ok_or(Refusal::MalformedSigningBlock("a pair with no id"))?;
        let value = r.take(pair_len - 4).ok_or(Refusal::MalformedSigningBlock("a pair longer than the block"))?;
        match id {
            BLOCK_ID_V2 => v2 = Some(value),
            BLOCK_ID_V3 => v3 = Some(value),
            _ => {}
        }
    }
    let scheme = v3.or(v2).ok_or(Refusal::NoSigningBlock)?;

    let mut signers =
        Reader::new(Reader::new(scheme).sized().ok_or(Refusal::MalformedSigningBlock("no signer sequence"))?.buf);
    let signer = signers.sized().ok_or(Refusal::MalformedSigningBlock("no signers in the block"))?;

    let mut s = signer;
    let signed_data = s.sized().ok_or(Refusal::MalformedSigningBlock("no signed data"))?;
    let signed_bytes = signed_data.buf;
    // v3 carries a min and max SDK between the signed data and the signatures;
    // v2 does not. Both are u32, and skipping them when present is what makes
    // one parser serve both.
    let mut after = s;
    let mut sdk_range = None;
    if v3.is_some() {
        let min = after.u32().ok_or(Refusal::MalformedSigningBlock("no minSdk"))?;
        let max = after.u32().ok_or(Refusal::MalformedSigningBlock("no maxSdk"))?;
        sdk_range = Some((min, max));
    }
    let mut signatures = after.sized().ok_or(Refusal::MalformedSigningBlock("no signatures"))?;
    let public_key = after.sized().ok_or(Refusal::MalformedSigningBlock("no public key"))?.buf;

    // The first signature whose algorithm is one this verifies. The scheme
    // permits several; one that checks out is proof, and an algorithm this does
    // not know is skipped rather than treated as a pass. Every algorithm is
    // still listed, to be compared with the signed list below.
    let mut verified = false;
    let mut signature_algorithms = Vec::new();
    let mut last = Refusal::SignatureInvalid("no signature used a supported algorithm");
    while signatures.remaining() > 0 {
        let mut one = signatures.sized().ok_or(Refusal::MalformedSigningBlock("a truncated signature"))?;
        let alg = one.u32().ok_or(Refusal::MalformedSigningBlock("a signature with no algorithm"))?;
        let sig = one.sized().ok_or(Refusal::MalformedSigningBlock("a truncated signature"))?.buf;
        signature_algorithms.push(alg);
        if verified {
            continue;
        }
        if std::env::var_os("CORDIAL_APKSIG_DEBUG").is_some() {
            tracing::info!(
                target: "update",
                "scheme={} alg={alg:#06x} sig={} key={} signed={}",
                if v3.is_some() { "v3" } else { "v2" },
                sig.len(),
                public_key.len(),
                signed_bytes.len()
            );
        }
        match verify_signature(alg, public_key, signed_bytes, sig) {
            Ok(()) => verified = true,
            Err(e) => last = e,
        }
    }
    if !verified {
        return Err(last);
    }

    // The signed data holds the digests, the certificates and the attributes.
    let mut sd = Reader::new(signed_bytes);
    let mut digests = sd.sized().ok_or(Refusal::MalformedSigningBlock("no digests"))?;
    let mut certificates = sd.sized().ok_or(Refusal::MalformedSigningBlock("no certificates"))?;

    // The signature above was checked with a key the block supplies beside it, so it says nothing
    // about the certificate until the certificate is shown to hold that same key.
    let certificate = certificates.sized().ok_or(Refusal::MalformedSigningBlock("no signing certificate"))?.buf;
    let certified_key = crate::mac::chain::subject_public_key_info(certificate)
        .map_err(|_| Refusal::MalformedSigningBlock("the signing certificate does not parse"))?;
    if certified_key != public_key {
        return Err(Refusal::SignatureInvalid("the signing certificate is for a different key"));
    }

    let mut expected: Option<&[u8]> = None;
    let mut digest_algorithms = Vec::new();
    while digests.remaining() > 0 {
        let mut d = digests.sized().ok_or(Refusal::MalformedSigningBlock("a truncated digest"))?;
        let alg = d.u32().ok_or(Refusal::MalformedSigningBlock("a digest with no algorithm"))?;
        let value = d.sized().ok_or(Refusal::MalformedSigningBlock("a truncated digest"))?.buf;
        digest_algorithms.push(alg);
        // The signature algorithm implies its digest; the chunked SHA-256 form
        // is the one this computes.
        if expected.is_none() && matches!(alg, SIG_RSA_PKCS1_SHA256 | SIG_RSA_PSS_SHA256 | SIG_ECDSA_SHA256) {
            expected = Some(value);
        }
    }
    // As the platform requires: the unsigned list of signatures must be the one that was signed.
    if digest_algorithms != signature_algorithms {
        return Err(Refusal::SignatureInvalid("the signed algorithms are not the ones the archive is signed with"));
    }
    // v3 repeats its SDK range inside the signed data, and only that copy is protected.
    if let Some(outside) = sdk_range {
        let inside = sd.u32().zip(sd.u32()).ok_or(Refusal::MalformedSigningBlock("no signed SDK range"))?;
        if inside != outside {
            return Err(Refusal::SignatureInvalid("the SDK range is not the one that was signed"));
        }
    }
    let expected = expected.ok_or(Refusal::SignatureInvalid("the signed data carries no SHA-256 content digest"))?;

    let actual = content_digest(&mut file, &layout, len)?;
    if expected != actual {
        // **This is the one that means the file was changed after signing.**
        return Err(Refusal::SignatureInvalid("the archive's contents do not match the digest that was signed"));
    }

    // The additional attributes come after the certificates. They are read for one field, for the
    // reason at [`ATTR_STRIPPING_PROTECTION`].
    if v3.is_none() {
        if let Some(claimed) = stripping_protection(&mut sd) {
            if claimed > 2 {
                return Err(Refusal::SchemeStripped { claimed });
            }
        }
    }

    let fingerprint: [u8; 32] = Sha256::digest(certificate).into();
    Ok(Signer { certificate_sha256: hex(&fingerprint) })
}

/// The certificates Cordial accepts Roblox builds from, compiled in from
/// `packaging/trust/roblox-signing-certificates.json` so a shipped binary carries its own trust
/// and the list can be audited. The file's header says why adding a digest is a decision.
///
/// `CORDIAL_TRUSTED_CERTIFICATES` names a file to use instead, for auditing or a key rotation
/// that cannot wait for a release. Only someone already running Cordial as this user can set it,
/// and they could replace the binary anyway.
///
/// An unreadable or empty list yields an empty set, and [`verify_signed_by`] refuses everything
/// against that: trusting nothing stops a download, trusting everything installs whatever a
/// mirror serves.
pub fn pinned() -> Vec<String> {
    pinned_under("certificates")
}

/// The certificates Cordial accepts a Quest build from.
///
/// The Quest build is signed with a key of its own (measured on 2.740.0.927), kept in a separate
/// list because a digest in `certificates` is one every mirror download is accepted against. Only
/// [`crate::quest::import`] reads this, for a file the user supplied from their own headset.
pub fn pinned_quest() -> Vec<String> {
    pinned_under("quest_certificates")
}

fn pinned_under(key: &str) -> Vec<String> {
    const BUILT_IN: &str = include_str!("../../../packaging/trust/roblox-signing-certificates.json");

    let owned;
    let text = match std::env::var_os("CORDIAL_TRUSTED_CERTIFICATES") {
        Some(path) => match std::fs::read_to_string(&path) {
            Ok(t) => {
                owned = t;
                owned.as_str()
            }
            Err(e) => {
                tracing::warn!(
                    target: "update",
                    "could not read the certificate list at {}: {e}",
                    Path::new(&path).display()
                );
                return Vec::new();
            }
        },
        None => BUILT_IN,
    };

    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(text) else {
        tracing::warn!(target: "update", "the trusted-certificate list is not valid JSON");
        return Vec::new();
    };

    parsed
        .get(key)
        .and_then(|c| c.as_array())
        .map(|list| {
            list.iter()
                .filter_map(|entry| entry.get("sha256").and_then(|v| v.as_str()))
                .map(|d| d.trim().to_ascii_lowercase())
                // Anything but 64 hex characters is a typo and is dropped, so it fails closed
                // rather than becoming a trusted value.
                .filter(|d| d.len() == 64 && d.chars().all(|c| c.is_ascii_hexdigit()))
                .collect()
        })
        .unwrap_or_default()
}

/// Verify `path` and require that the certificate is one of `trusted`.
pub fn verify_signed_by(path: &Path, trusted: &[String]) -> Result<Signer, Refusal> {
    let signer = verify(path)?;
    if trusted.iter().any(|t| t.eq_ignore_ascii_case(&signer.certificate_sha256)) {
        return Ok(signer);
    }
    Err(Refusal::UntrustedCertificate { fingerprint: signer.certificate_sha256 })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// The APK a developer's machine already has, if any. Cordial ships none, and the tests that
    /// matter are skipped rather than faked: a synthetic archive with a made-up key would not
    /// show that Roblox's real 1104-bit signature is accepted.
    pub(super) fn shipping_apk() -> Option<std::path::PathBuf> {
        let p = std::env::var_os("HOME")
            .map(std::path::PathBuf::from)?
            .join(".var/app/org.vinegarhq.Sober/data/sober/packages/x86_64/com.roblox.client/base.apk");
        p.is_file().then_some(p)
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        crate::scratch("apksig").join(name)
    }

    #[test]
    fn a_file_that_is_not_an_archive_is_refused_as_one() {
        let p = scratch("not-a-zip");
        std::fs::write(&p, b"this is not a ZIP file, it is a sentence").expect("write");
        assert_eq!(verify(&p), Err(Refusal::NoEndOfCentralDirectory));
    }

    #[test]
    fn an_empty_file_is_refused_without_panicking() {
        let p = scratch("empty");
        std::fs::write(&p, b"").expect("write");
        assert_eq!(verify(&p), Err(Refusal::NotAnArchive));
    }

    /// An ordinary ZIP has an end-of-central-directory record and no signing
    /// block, which is exactly the shape of a v1-only or unsigned archive.
    #[test]
    fn an_archive_with_no_signing_block_is_refused_and_says_so() {
        let p = scratch("plain.zip");
        // The smallest legal ZIP: an EOCD with no entries.
        let mut eocd = vec![0x50, 0x4b, 0x05, 0x06];
        eocd.extend_from_slice(&[0u8; 18]);
        std::fs::write(&p, &eocd).expect("write");
        assert!(matches!(verify(&p), Err(Refusal::NotAnArchive) | Err(Refusal::NoSigningBlock)));
    }

    #[test]
    fn the_shipping_build_verifies_and_names_its_certificate() {
        let Some(apk) = shipping_apk() else {
            eprintln!("skipped: no Roblox APK on this machine");
            return;
        };
        let signer = verify(&apk).expect("the shipping Roblox APK must verify");
        // Cross-checked against an independent implementation on 2026-08-26.
        assert_eq!(signer.certificate_sha256.len(), 64);
        assert!(signer.certificate_sha256.chars().all(|c| c.is_ascii_hexdigit()));
    }

    /// The downgrade attack on the real file: delete the v3 pair from the signing block. The v2
    /// signature still verifies, since the digest substitutes the block's offset and is blind to
    /// its size, and only the signed `0xbeeff00d = 3` attribute catches it.
    ///
    /// Asserts the exact refusal, not merely that one occurred: with the offset substitution wrong,
    /// the stripped archive would fail on the digest and pass for the wrong reason.
    #[test]
    fn stripping_the_v3_block_is_caught_by_the_attribute_that_survives_it() {
        let Some(apk) = shipping_apk() else {
            eprintln!("skipped: no Roblox APK on this machine");
            return;
        };
        let mut d = std::fs::read(&apk).expect("read the shipping APK");

        // Locate the block the same way the verifier does.
        let eocd = d.windows(4).rposition(|w| w == b"PK\x05\x06").expect("EOCD");
        let cd = u32::from_le_bytes(d[eocd + 16..eocd + 20].try_into().unwrap()) as usize;
        let magic = d[..cd].windows(16).rposition(|w| w == BLOCK_MAGIC).expect("signing block magic");
        let trailing = u64::from_le_bytes(d[magic - 8..magic].try_into().unwrap()) as usize;
        let start = magic + 16 - trailing - 8;

        // Rebuild the pair list without v3.
        let mut pairs: Vec<u8> = Vec::new();
        let mut removed = false;
        let mut at = start + 8;
        while at < magic - 8 {
            let len = u64::from_le_bytes(d[at..at + 8].try_into().unwrap()) as usize;
            let id = u32::from_le_bytes(d[at + 8..at + 12].try_into().unwrap());
            if id == BLOCK_ID_V3 {
                removed = true;
            } else {
                pairs.extend_from_slice(&d[at..at + 8 + len]);
            }
            at += 8 + len;
        }
        assert!(removed, "the shipping APK must carry a v3 block for this test to mean anything");

        // Reassemble: leading size, pairs, trailing size, magic. The size
        // counts everything after the leading field, magic included.
        let size = (pairs.len() + 8 + 16) as u64;
        let mut block = Vec::with_capacity(8 + size as usize);
        block.extend_from_slice(&size.to_le_bytes());
        block.extend_from_slice(&pairs);
        block.extend_from_slice(&size.to_le_bytes());
        block.extend_from_slice(BLOCK_MAGIC);

        let tail = d[cd..].to_vec();
        d.truncate(start);
        let new_cd = start + block.len();
        d.extend_from_slice(&block);
        d.extend_from_slice(&tail);
        // The central directory moved, so the EOCD must say where it is now.
        let new_eocd = d.len() - (tail.len() - (eocd - cd));
        d[new_eocd + 16..new_eocd + 20].copy_from_slice(&(new_cd as u32).to_le_bytes());

        let p = scratch("v3-stripped.apk");
        std::fs::write(&p, &d).expect("write the stripped archive");

        assert_eq!(
            verify(&p),
            Err(Refusal::SchemeStripped { claimed: 3 }),
            "a stripped archive must be refused for being stripped, not for anything else"
        );
        let _ = std::fs::remove_file(&p);
    }

    /// **The test this module exists for.** One byte changed in the middle of
    /// the archive must be caught by the content digest, not by luck.
    #[test]
    fn one_flipped_byte_is_caught() {
        let Some(apk) = shipping_apk() else {
            eprintln!("skipped: no Roblox APK on this machine");
            return;
        };
        let p = scratch("tampered.apk");
        let mut bytes = std::fs::read(&apk).expect("read");
        // Well inside the entry data, far from the signing block and the
        // directory, so this is the digest catching it rather than a parser
        // noticing a broken structure.
        let at = bytes.len() / 3;
        bytes[at] ^= 0xff;
        let mut f = std::fs::File::create(&p).expect("create");
        f.write_all(&bytes).expect("write");
        drop(f);
        assert_eq!(
            verify(&p),
            Err(Refusal::SignatureInvalid("the archive's contents do not match the digest that was signed"))
        );
    }

    /// A correctly signed archive by the wrong signer is a different answer from
    /// a tampered one, and the caller has to be able to tell them apart.
    #[test]
    fn a_certificate_that_is_not_pinned_is_refused_distinctly() {
        let Some(apk) = shipping_apk() else {
            eprintln!("skipped: no Roblox APK on this machine");
            return;
        };
        let wrong = ["0".repeat(64)];
        match verify_signed_by(&apk, &wrong) {
            Err(Refusal::UntrustedCertificate { fingerprint }) => {
                assert_eq!(fingerprint.len(), 64);
            }
            other => panic!("expected an untrusted-certificate refusal, got {other:?}"),
        }
    }

    #[test]
    fn the_real_certificate_is_accepted_when_pinned() {
        let Some(apk) = shipping_apk() else {
            eprintln!("skipped: no Roblox APK on this machine");
            return;
        };
        let signer = verify(&apk).expect("verify");
        let pinned = [signer.certificate_sha256.to_uppercase()];
        // Case-insensitive on purpose: a fingerprint copied out of `keytool` or
        // a browser arrives in either case, and refusing one of them would be a
        // refusal nobody could debug from the message.
        assert!(verify_signed_by(&apk, &pinned).is_ok());
    }
}

/// Archives made here, so that each binding inside the signing block can be broken by itself. They
/// run everywhere; that Roblox's own archives pass is what `tests` and `pin_tests` check.
#[cfg(test)]
mod binding_tests {
    use super::*;
    use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};

    fn new_key() -> EcdsaKeyPair {
        let rng = ring::rand::SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).expect("generate");
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng).expect("load")
    }

    fn der(tag: u8, parts: &[&[u8]]) -> Vec<u8> {
        let content = parts.concat();
        assert!(content.len() < 0x80, "only the short length form is written here");
        [&[tag, content.len() as u8], content.as_slice()].concat()
    }

    fn spki_of(key: &EcdsaKeyPair) -> Vec<u8> {
        let ec_public_key = der(0x06, &[&[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01]]);
        let p256 = der(0x06, &[&[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07]]);
        der(0x30, &[&der(0x30, &[&ec_public_key, &p256]), &der(0x03, &[&[0], key.public_key().as_ref()])])
    }

    /// Only the shape of a certificate: empty names, no validity, no signature.
    fn certificate_for(key: &EcdsaKeyPair) -> Vec<u8> {
        let empty = der(0x30, &[]);
        let (version, serial) = (der(0xa0, &[&[0x02, 1, 2]]), der(0x02, &[&[1]]));
        let tbs = der(0x30, &[&version, &serial, &empty, &empty, &empty, &empty, &spki_of(key)]);
        der(0x30, &[&tbs, &empty, &der(0x03, &[&[0]])])
    }

    fn sized(parts: &[&[u8]]) -> Vec<u8> {
        let content = parts.concat();
        [(content.len() as u32).to_le_bytes().as_slice(), &content].concat()
    }

    struct Recipe {
        certificate: Vec<u8>,
        digest_algorithms: Vec<u32>,
        /// `Some((signed, unsigned))` makes a v3 block.
        sdk_ranges: Option<([u32; 2], [u32; 2])>,
    }

    /// A small archive with a valid signature by `key`, laid out as `recipe` says.
    fn verdict(name: &str, key: &EcdsaKeyPair, recipe: &Recipe) -> Result<Signer, Refusal> {
        let path = crate::scratch("apksig-binding").join(name);
        let (entries, directory) = (b"entries".as_slice(), b"directory".as_slice());
        let block_at = entries.len() as u64;
        let mut eocd = [0u8; 22];
        eocd[..4].copy_from_slice(b"PK\x05\x06");

        std::fs::write(&path, [entries, directory, &eocd].concat()).expect("write");
        let layout = Layout {
            signing_block: (block_at, block_at),
            central_directory: block_at,
            eocd: block_at + directory.len() as u64,
        };
        let len = layout.eocd + eocd.len() as u64;
        let digest = content_digest(&mut File::open(&path).expect("open"), &layout, len).expect("digest");

        let range = |r: [u32; 2]| r.map(u32::to_le_bytes).concat();
        let digests: Vec<u8> =
            recipe.digest_algorithms.iter().flat_map(|a| sized(&[&a.to_le_bytes(), &sized(&[&digest])])).collect();
        let signed = [
            sized(&[&digests]),
            sized(&[&sized(&[&recipe.certificate])]),
            recipe.sdk_ranges.map(|(inside, _)| range(inside)).unwrap_or_default(),
            sized(&[]),
        ]
        .concat();
        let signature = key.sign(&ring::rand::SystemRandom::new(), &signed).expect("sign");
        let signer = [
            sized(&[&signed]),
            recipe.sdk_ranges.map(|(_, outside)| range(outside)).unwrap_or_default(),
            sized(&[&sized(&[&SIG_ECDSA_SHA256.to_le_bytes(), &sized(&[signature.as_ref()])])]),
            sized(&[&spki_of(key)]),
        ]
        .concat();
        let value = sized(&[&sized(&[&signer])]);
        let id = if recipe.sdk_ranges.is_some() { BLOCK_ID_V3 } else { BLOCK_ID_V2 };
        let size = (8 + 4 + value.len() + 24) as u64;
        let block = [
            size.to_le_bytes().as_slice(),
            &(4 + value.len() as u64).to_le_bytes(),
            &id.to_le_bytes(),
            &value,
            &size.to_le_bytes(),
            BLOCK_MAGIC,
        ]
        .concat();
        eocd[16..20].copy_from_slice(&((entries.len() + block.len()) as u32).to_le_bytes());
        std::fs::write(&path, [entries, &block, directory, &eocd].concat()).expect("write");
        let verdict = verify(&path);
        let _ = std::fs::remove_file(&path);
        verdict
    }

    #[test]
    fn the_certificate_must_hold_the_key_that_signed() {
        let key = new_key();
        let own =
            Recipe { certificate: certificate_for(&key), digest_algorithms: vec![SIG_ECDSA_SHA256], sdk_ranges: None };
        let signer = verdict("own.apk", &key, &own).expect("a certificate for the signing key is accepted");
        assert_eq!(signer.certificate_sha256, hex(&<sha2::Sha256 as sha2::Digest>::digest(&own.certificate)));

        let other = Recipe { certificate: certificate_for(&new_key()), ..own };
        assert_eq!(
            verdict("other.apk", &key, &other),
            Err(Refusal::SignatureInvalid("the signing certificate is for a different key"))
        );
    }

    #[test]
    fn a_certificate_that_does_not_parse_is_refused() {
        let key = new_key();
        let recipe =
            Recipe { certificate: vec![0x30, 0x7f], digest_algorithms: vec![SIG_ECDSA_SHA256], sdk_ranges: None };
        assert_eq!(
            verdict("unparsable.apk", &key, &recipe),
            Err(Refusal::MalformedSigningBlock("the signing certificate does not parse"))
        );
    }

    #[test]
    fn the_signed_algorithms_must_be_the_ones_used() {
        let key = new_key();
        let recipe = Recipe {
            certificate: certificate_for(&key),
            digest_algorithms: vec![SIG_ECDSA_SHA256, SIG_RSA_PSS_SHA256],
            sdk_ranges: None,
        };
        assert_eq!(
            verdict("algorithms.apk", &key, &recipe),
            Err(Refusal::SignatureInvalid("the signed algorithms are not the ones the archive is signed with"))
        );
    }

    #[test]
    fn the_v3_sdk_range_must_be_the_signed_one() {
        let key = new_key();
        let with = |outside| Recipe {
            certificate: certificate_for(&key),
            digest_algorithms: vec![SIG_ECDSA_SHA256],
            sdk_ranges: Some(([28, 40], outside)),
        };
        assert!(verdict("range.apk", &key, &with([28, 40])).is_ok());
        assert_eq!(
            verdict("other-range.apk", &key, &with([24, 40])),
            Err(Refusal::SignatureInvalid("the SDK range is not the one that was signed"))
        );
    }
}

#[cfg(test)]
mod pin_tests {
    use super::*;

    /// An empty list refuses every download and a malformed digest is silently dropped, so neither
    /// shows until somebody cannot install.
    #[test]
    fn the_shipped_list_parses_and_holds_real_digests() {
        let pins = pinned();
        assert!(!pins.is_empty(), "the shipped certificate list is empty, so nothing installs");
        for p in &pins {
            assert_eq!(p.len(), 64, "{p} is not a SHA-256 digest");
            assert!(p.chars().all(|c| c.is_ascii_hexdigit()), "{p} is not hex");
            assert_eq!(p, &p.to_ascii_lowercase());
        }
    }

    /// An empty set refuses rather than accepts. Stated as a test because the
    /// opposite is a natural thing to write by accident and would turn a
    /// missing config file into "trust anybody".
    #[test]
    fn an_empty_trust_list_refuses_a_genuine_archive() {
        let Some(apk) = tests::shipping_apk() else {
            eprintln!("skipped: no Roblox APK on this machine");
            return;
        };
        assert!(matches!(verify_signed_by(&apk, &[]), Err(Refusal::UntrustedCertificate { .. })));
    }

    /// The build on this machine must be accepted by the list Cordial ships,
    /// or the list is wrong. This is the end-to-end statement the pin exists
    /// to make.
    #[test]
    fn the_shipped_list_accepts_the_build_on_this_machine() {
        let Some(apk) = tests::shipping_apk() else {
            eprintln!("skipped: no Roblox APK on this machine");
            return;
        };
        let signer = verify_signed_by(&apk, &pinned()).expect("the shipped pins must accept it");
        eprintln!("accepted: {}", signer.certificate_sha256);
    }
}
