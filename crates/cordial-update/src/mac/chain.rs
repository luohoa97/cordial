//! Checking that a code directory was signed by the team it claims, under a root pinned by hash.
//!
//! The CMS `SignedData` in the signature blob's `0x10000` slot carries the signer's chain.
//! Established: the signed attributes name the code directory's SHA-256; the signer's
//! key signed those attributes; each certificate was signed by the next; the chain ends at the
//! pinned root; and the signer is a Developer ID Application certificate for the expected team
//! under a Developer ID CA, each valid at the signing time the signature states.
//!
//! **Not established:** revocation (nobody asks Apple, so a revoked signature passes) and the
//! signing time, which is the signer's own claim and not a trusted timestamp. Only RSA-SHA256,
//! which Roblox's chain uses, is accepted.

use super::der::{self, Bad, Reader, Tlv};
use ring::signature::{UnparsedPublicKey, RSA_PKCS1_2048_8192_SHA256};
use sha2::{Digest, Sha256};
use std::fmt;

const OID_SIGNED_DATA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x02];
const OID_RSA_ENCRYPTION: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];
const OID_SHA256_WITH_RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b];
const OID_SHA256: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01];
const OID_MESSAGE_DIGEST: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x09, 0x04];
const OID_SIGNING_TIME: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x09, 0x05];
const OID_BASIC_CONSTRAINTS: &[u8] = &[0x55, 0x1d, 0x13];
const OID_COMMON_NAME: &[u8] = &[0x55, 0x04, 0x03];
const OID_ORG_UNIT: &[u8] = &[0x55, 0x04, 0x0b];
/// 1.2.840.113635.100.6.1.13, the Developer ID Application marker on a leaf.
const OID_DEVELOPER_ID_APPLICATION: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x63, 0x64, 0x06, 0x01, 0x0d];
/// 1.2.840.113635.100.6.2.6, the Developer ID CA marker on the intermediate.
const OID_DEVELOPER_ID_CA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x63, 0x64, 0x06, 0x02, 0x06];

/// Apple Root CA, by the SHA-256 of its DER. The certificate travels in every signature, so its
/// identity is what is pinned. INFERRED: read from a real Roblox Player signature and agrees with
/// Apple's published fingerprint as recalled, not re-fetched.
pub const APPLE_ROOT_SHA256: [u8; 32] = [
    0xb0, 0xb1, 0x73, 0x0e, 0xcb, 0xc7, 0xff, 0x45, 0x05, 0x14, 0x2c, 0x49, 0xf1, 0x29, 0x5e, 0x6e, 0xda, 0x6b, 0xca,
    0xed, 0x7e, 0x2c, 0x68, 0xc5, 0xbe, 0x91, 0xb5, 0xa1, 0x10, 0x01, 0xf0, 0x24,
];

/// Roblox Corporation's Apple team.
pub const ROBLOX_TEAM_ID: &str = "2CFABCH843";

pub struct Trust<'a> {
    pub root_sha256: [u8; 32],
    pub team_id: &'a str,
}

impl Trust<'static> {
    pub const ROBLOX: Trust<'static> = Trust { root_sha256: APPLE_ROOT_SHA256, team_id: ROBLOX_TEAM_ID };
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signer {
    pub common_name: String,
    pub team_id: String,
    /// `YYYYMMDDHHMMSS` UTC, the signer's own claim.
    pub signed_at: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    Malformed(&'static str),
    /// Something the checker does not implement, refused rather than skipped.
    Unsupported(&'static str),
    NoSigner,
    DigestMismatch,
    BadSignature(&'static str),
    ChainBroken(&'static str),
    NotPinnedRoot,
    WrongTeam {
        found: String,
    },
    NotDeveloperId(&'static str),
    OutsideValidity(&'static str),
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Failure::Malformed(w) => write!(f, "malformed signature: {w}"),
            Failure::Unsupported(w) => write!(f, "unsupported: {w}"),
            Failure::NoSigner => write!(f, "the signer's certificate is not in the signature"),
            Failure::DigestMismatch => {
                write!(f, "the signature does not cover this code directory")
            }
            Failure::BadSignature(w) => write!(f, "a signature does not verify: {w}"),
            Failure::ChainBroken(w) => write!(f, "certificate chain: {w}"),
            Failure::NotPinnedRoot => write!(f, "the chain does not end at the pinned Apple root"),
            Failure::WrongTeam { found } => {
                write!(f, "signed by team {found:?}, not the expected one")
            }
            Failure::NotDeveloperId(w) => write!(f, "not a Developer ID certificate: {w}"),
            Failure::OutsideValidity(w) => {
                write!(f, "{w} was not valid when the signature says it was made")
            }
        }
    }
}

impl std::error::Error for Failure {}

impl From<Bad> for Failure {
    fn from(b: Bad) -> Self {
        Failure::Malformed(b.0)
    }
}

struct Cert<'a> {
    der: &'a [u8],
    tbs: &'a [u8],
    sig_alg: &'a [u8],
    sig: &'a [u8],
    issuer: &'a [u8],
    subject: &'a [u8],
    serial: &'a [u8],
    not_before: u64,
    not_after: u64,
    rsa_key: &'a [u8],
    ext_oids: Vec<&'a [u8]>,
    is_ca: bool,
}

fn oid_of(seq_content: &[u8]) -> Result<&[u8], Bad> {
    Ok(Reader::new(seq_content).expect(der::OID)?.content)
}

pub(crate) fn bit_string_body(t: Tlv<'_>) -> Result<&[u8], Bad> {
    match t.content.split_first() {
        Some((0, rest)) => Ok(rest),
        _ => Err(Bad("bit string with unused bits")),
    }
}

/// The fields every certificate has, read in order from the start of its `TBSCertificate`.
pub(crate) struct Head<'a> {
    serial: &'a [u8],
    issuer: &'a [u8],
    pub(crate) validity: &'a [u8],
    subject: &'a [u8],
    /// The whole SubjectPublicKeyInfo element, header included.
    pub(crate) spki: Tlv<'a>,
}

/// Leaves `t` at the optional fields that follow the key.
pub(crate) fn head<'a>(t: &mut Reader<'a>) -> Result<Head<'a>, Bad> {
    t.optional(der::CONTEXT_0)?;
    let serial = t.expect(der::INTEGER)?.content;
    t.expect(der::SEQUENCE)?;
    let issuer = t.expect(der::SEQUENCE)?.full;
    let validity = t.expect(der::SEQUENCE)?.content;
    let subject = t.expect(der::SEQUENCE)?.full;
    let spki = t.expect(der::SEQUENCE)?;
    Ok(Head { serial, issuer, validity, subject, spki })
}

/// The SubjectPublicKeyInfo of certificate `full`, whole and of any key type.
pub(crate) fn subject_public_key_info(full: &[u8]) -> Result<&[u8], Bad> {
    let outer = Reader::new(full).expect(der::SEQUENCE)?;
    let tbs = Reader::new(outer.content).expect(der::SEQUENCE)?;
    Ok(head(&mut Reader::new(tbs.content))?.spki.full)
}

fn parse_cert(full: &[u8]) -> Result<Cert<'_>, Bad> {
    let outer = Reader::new(full).expect(der::SEQUENCE)?;
    let mut r = Reader::new(outer.content);
    let tbs = r.expect(der::SEQUENCE)?;
    let sig_alg = oid_of(r.expect(der::SEQUENCE)?.content)?;
    let sig = bit_string_body(r.expect(der::BIT_STRING)?)?;
    let mut t = Reader::new(tbs.content);
    let Head { serial, issuer, validity, subject, spki } = head(&mut t)?;
    let mut validity = Reader::new(validity);
    let (not_before, not_after) = (der::time(validity.next()?)?, der::time(validity.next()?)?);
    let mut spki = Reader::new(spki.content);
    if oid_of(spki.expect(der::SEQUENCE)?.content)? != OID_RSA_ENCRYPTION {
        return Err(Bad("a key that is not RSA"));
    }
    let rsa_key = bit_string_body(spki.expect(der::BIT_STRING)?)?;
    t.optional(0xa1)?;
    t.optional(0xa2)?;
    let mut ext_oids = Vec::new();
    let mut is_ca = false;
    if let Some(exts) = t.optional(der::CONTEXT_3)? {
        let mut list = Reader::new(Reader::new(exts.content).expect(der::SEQUENCE)?.content);
        while !list.is_empty() {
            let mut e = Reader::new(list.expect(der::SEQUENCE)?.content);
            let oid = e.expect(der::OID)?.content;
            e.optional(0x01)?;
            let value = e.expect(der::OCTET_STRING)?.content;
            if oid == OID_BASIC_CONSTRAINTS {
                let mut bc = Reader::new(Reader::new(value).expect(der::SEQUENCE)?.content);
                is_ca = bc.optional(0x01)?.is_some_and(|b| b.content == [0xff]);
            }
            ext_oids.push(oid);
        }
    }
    Ok(Cert {
        der: full,
        tbs: tbs.full,
        sig_alg,
        sig,
        issuer,
        subject,
        serial,
        not_before,
        not_after,
        rsa_key,
        ext_oids,
        is_ca,
    })
}

/// The first attribute of Name `name` with `oid`, as text.
fn name_attr(name: &[u8], oid: &[u8]) -> Option<String> {
    let mut rdns = Reader::new(Reader::new(name).expect(der::SEQUENCE).ok()?.content);
    while !rdns.is_empty() {
        let mut set = Reader::new(rdns.expect(der::SET).ok()?.content);
        while !set.is_empty() {
            let mut atv = Reader::new(set.expect(der::SEQUENCE).ok()?.content);
            let (o, v) = (atv.expect(der::OID).ok()?, atv.next().ok()?);
            if o.content == oid {
                return std::str::from_utf8(v.content).ok().map(str::to_string);
            }
        }
    }
    None
}

fn verify_rsa_sha256(key: &[u8], message: &[u8], sig: &[u8]) -> bool {
    UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, key).verify(message, sig).is_ok()
}

struct SignerInfo<'a> {
    issuer: &'a [u8],
    serial: &'a [u8],
    attrs_full: &'a [u8],
    message_digest: &'a [u8],
    signing_time: u64,
    signature: &'a [u8],
}

fn parse_signer_info(full: Tlv<'_>) -> Result<SignerInfo<'_>, Failure> {
    let mut r = Reader::new(full.content);
    r.expect(der::INTEGER)?;
    let mut sid = Reader::new(r.expect(der::SEQUENCE)?.content);
    let issuer = sid.expect(der::SEQUENCE)?.full;
    let serial = sid.expect(der::INTEGER)?.content;
    if oid_of(r.expect(der::SEQUENCE)?.content)? != OID_SHA256 {
        return Err(Failure::Unsupported("a digest other than SHA-256"));
    }
    let attrs = r.optional(der::CONTEXT_0)?.ok_or(Failure::Malformed("no signed attributes"))?;
    let alg = oid_of(r.expect(der::SEQUENCE)?.content)?;
    if alg != OID_RSA_ENCRYPTION && alg != OID_SHA256_WITH_RSA {
        return Err(Failure::Unsupported("a signature algorithm other than RSA with SHA-256"));
    }
    let signature = r.expect(der::OCTET_STRING)?.content;
    let (mut digest, mut time) = (None, None);
    let mut list = Reader::new(attrs.content);
    while !list.is_empty() {
        let mut a = Reader::new(list.expect(der::SEQUENCE)?.content);
        let oid = a.expect(der::OID)?.content;
        let mut values = Reader::new(a.expect(der::SET)?.content);
        if oid == OID_MESSAGE_DIGEST {
            digest = Some(values.expect(der::OCTET_STRING)?.content);
        } else if oid == OID_SIGNING_TIME {
            time = Some(der::time(values.next()?)?);
        }
    }
    Ok(SignerInfo {
        issuer,
        serial,
        attrs_full: attrs.full,
        message_digest: digest.ok_or(Failure::Malformed("no messageDigest attribute"))?,
        signing_time: time.ok_or(Failure::Malformed("no signingTime attribute"))?,
        signature,
    })
}

/// Verify `cms` (the DER inside the `0x10000` blob) as a signature over
/// `code_directory` (the whole directory blob, header included).
pub fn verify_cms(cms: &[u8], code_directory: &[u8], trust: &Trust<'_>) -> Result<Signer, Failure> {
    let mut content_info = Reader::new(Reader::new(cms).expect(der::SEQUENCE)?.content);
    if content_info.expect(der::OID)?.content != OID_SIGNED_DATA {
        return Err(Failure::Malformed("not a SignedData"));
    }
    let signed = Reader::new(content_info.expect(der::CONTEXT_0)?.content).expect(der::SEQUENCE)?;
    let mut sd = Reader::new(signed.content);
    sd.expect(der::INTEGER)?;
    sd.expect(der::SET)?;
    sd.expect(der::SEQUENCE)?;
    let certs_tlv = sd.optional(der::CONTEXT_0)?.ok_or(Failure::NoSigner)?;
    sd.optional(0xa1)?;
    let mut signer_infos = Reader::new(sd.expect(der::SET)?.content);
    let info = parse_signer_info(signer_infos.expect(der::SEQUENCE)?)?;
    if !signer_infos.is_empty() {
        return Err(Failure::Unsupported("more than one signer"));
    }

    let mut certs = Vec::new();
    let mut list = Reader::new(certs_tlv.content);
    while !list.is_empty() {
        certs.push(parse_cert(list.expect(der::SEQUENCE)?.full)?);
    }
    let leaf = certs.iter().find(|c| c.issuer == info.issuer && c.serial == info.serial).ok_or(Failure::NoSigner)?;

    // 1. The signed attributes name this code directory.
    if info.message_digest != Sha256::digest(code_directory).as_slice() {
        return Err(Failure::DigestMismatch);
    }
    // 2. The leaf's key signed those attributes. The signature is over the
    // attributes as a SET OF, which on the wire carry the context tag.
    let mut attrs = info.attrs_full.to_vec();
    attrs[0] = der::SET;
    if !verify_rsa_sha256(leaf.rsa_key, &attrs, info.signature) {
        return Err(Failure::BadSignature("the signed attributes"));
    }
    // 3. Each certificate up to a pinned root.
    let at = info.signing_time;
    let mut current = leaf;
    let mut depth = 0;
    loop {
        if !(current.not_before..=current.not_after).contains(&at) {
            return Err(Failure::OutsideValidity("a certificate"));
        }
        if Sha256::digest(current.der).as_slice() == trust.root_sha256 {
            break;
        }
        depth += 1;
        if depth > 4 {
            return Err(Failure::ChainBroken("longer than expected"));
        }
        if current.sig_alg != OID_SHA256_WITH_RSA {
            return Err(Failure::Unsupported("a certificate signed with something other than RSA with SHA-256"));
        }
        let issuer =
            certs.iter().find(|c| c.subject == current.issuer && c.der != current.der).ok_or(Failure::NotPinnedRoot)?;
        if !issuer.is_ca {
            return Err(Failure::ChainBroken("an issuer that is not a CA"));
        }
        if !verify_rsa_sha256(issuer.rsa_key, current.tbs, current.sig) {
            return Err(Failure::BadSignature("a certificate"));
        }
        current = issuer;
    }
    // 4. The leaf is Roblox's Developer ID Application certificate, issued under
    // a Developer ID CA that is in the chain.
    if !leaf.ext_oids.contains(&OID_DEVELOPER_ID_APPLICATION) {
        return Err(Failure::NotDeveloperId("the signer lacks the Developer ID Application marker"));
    }
    let intermediate = certs.iter().find(|c| c.subject == leaf.issuer).ok_or(Failure::NotPinnedRoot)?;
    if !intermediate.ext_oids.contains(&OID_DEVELOPER_ID_CA) {
        return Err(Failure::NotDeveloperId("the issuing CA lacks the Developer ID CA marker"));
    }
    let team = name_attr(leaf.subject, OID_ORG_UNIT).unwrap_or_default();
    if team != trust.team_id {
        return Err(Failure::WrongTeam { found: team });
    }
    Ok(Signer {
        common_name: name_attr(leaf.subject, OID_COMMON_NAME).unwrap_or_default(),
        team_id: team,
        signed_at: at,
    })
}

#[cfg(test)]
mod tests;
