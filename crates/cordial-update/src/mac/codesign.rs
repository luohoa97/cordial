//! What can be said about a macOS executable's code signature without running
//! it: where its code directory is, whom it names, and whether every page of
//! the file hashes as the directory records.
//!
//! **This is not yet a verification, and the type says so.** A code directory is
//! only evidence once the CMS signature over it chains to a root Cordial trusts,
//! and that step is not written: [`Report::chain`] is [`Chain::NotChecked`] and
//! [`Report::trusted`] is `false` whatever the pages say. Page hashes alone
//! catch a damaged or truncated download and nothing more, because whoever can
//! alter the bytes can alter the directory beside them. A caller that treated
//! "pages match" as "Roblox signed this" would be the stub that lies
//! (AGENTS.md), so there is no constructor that sets `trusted` yet.
//!
//! The formats are Apple's published ones (`mach-o/loader.h`, `cs_blobs.h`);
//! every integer in a signature blob is big-endian, in a Mach-O header it is the
//! file's own order, little-endian for the x86-64 and arm64 slices that exist.

use sha2::{Digest, Sha256};
use std::fmt;

const FAT_MAGIC: u32 = 0xcafe_babe;
const MH_MAGIC_64: u32 = 0xfeed_facf;
const LC_CODE_SIGNATURE: u32 = 0x1d;
const CSMAGIC_EMBEDDED_SIGNATURE: u32 = 0xfade_0cc0;
const CSMAGIC_CODEDIRECTORY: u32 = 0xfade_0c02;
const CSSLOT_CODEDIRECTORY: u32 = 0;
/// `CS_HASHTYPE_SHA256`. SHA-1 directories exist for old systems and are not
/// something to trust a new check to; a build that carries only one is refused.
const HASH_SHA256: u8 = 2;
const VERSION_TEAM_ID: u32 = 0x20200;

/// Why a file could not be read as a signed executable, or did not hash as
/// recorded. Each names what it found so a report can say more than "invalid".
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    NotMachO,
    /// No slice of the requested architecture in a universal file.
    NoSuchSlice(u32),
    Truncated(&'static str),
    Unsigned,
    NoCodeDirectory,
    /// Only a hash this check will not rely on (SHA-1, truncated SHA-256).
    UnsupportedHash(u8),
    BadLayout(&'static str),
    /// Page `index` does not hash as the directory records.
    PageMismatch { index: u32 },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NotMachO => write!(f, "not a 64-bit Mach-O file"),
            Error::NoSuchSlice(cpu) => write!(f, "no slice for cpu type {cpu:#x}"),
            Error::Truncated(what) => write!(f, "truncated: {what}"),
            Error::Unsigned => write!(f, "the executable carries no code signature"),
            Error::NoCodeDirectory => write!(f, "the signature has no code directory"),
            Error::UnsupportedHash(t) => write!(f, "code directory hash type {t} is not accepted"),
            Error::BadLayout(what) => write!(f, "inconsistent signature: {what}"),
            Error::PageMismatch { index } => write!(f, "page {index} does not hash as recorded"),
        }
    }
}

impl std::error::Error for Error {}

/// Whether the signature's certificate chain was checked. Only one answer exists
/// today, deliberately.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Chain {
    NotChecked,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Report {
    pub identifier: String,
    /// The team the directory *claims*. Unauthenticated until the chain is
    /// checked, which is why nothing should compare it and then trust it.
    pub team_id: Option<String>,
    pub pages_checked: u32,
    pub chain: Chain,
}

impl Report {
    /// Always `false` until the CMS chain is verified. See the module comment.
    pub fn trusted(&self) -> bool {
        false
    }
}

fn be32(b: &[u8], at: usize) -> Result<u32, Error> {
    b.get(at..at + 4).map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]])).ok_or(Error::Truncated("a big-endian word"))
}

fn le32(b: &[u8], at: usize) -> Result<u32, Error> {
    b.get(at..at + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]])).ok_or(Error::Truncated("a header word"))
}

/// The bytes of the slice for `cpu_type` in a universal file, or the whole file
/// when it is a single-architecture one of that type.
pub fn slice_for(file: &[u8], cpu_type: u32) -> Result<&[u8], Error> {
    if be32(file, 0).ok() == Some(FAT_MAGIC) {
        let count = be32(file, 4)?;
        for i in 0..count as usize {
            let entry = 8 + i * 20;
            if be32(file, entry)? == cpu_type {
                let (off, size) = (be32(file, entry + 8)? as usize, be32(file, entry + 12)? as usize);
                return file.get(off..off.checked_add(size).ok_or(Error::BadLayout("fat slice overflows"))?).ok_or(Error::Truncated("a fat slice"));
            }
        }
        return Err(Error::NoSuchSlice(cpu_type));
    }
    if le32(file, 0).ok() != Some(MH_MAGIC_64) {
        return Err(Error::NotMachO);
    }
    match le32(file, 4)? == cpu_type {
        true => Ok(file),
        false => Err(Error::NoSuchSlice(cpu_type)),
    }
}

fn c_string(b: &[u8], at: usize) -> Result<String, Error> {
    let tail = b.get(at..).ok_or(Error::Truncated("a string offset"))?;
    let end = tail.iter().position(|&c| c == 0).ok_or(Error::Truncated("an unterminated string"))?;
    String::from_utf8(tail[..end].to_vec()).map_err(|_| Error::BadLayout("a non-UTF-8 identifier"))
}

/// Read the code directory of one 64-bit Mach-O slice and check every page of
/// the slice against it.
pub fn check_slice(slice: &[u8]) -> Result<Report, Error> {
    if le32(slice, 0)? != MH_MAGIC_64 {
        return Err(Error::NotMachO);
    }
    let (ncmds, sizeofcmds) = (le32(slice, 16)?, le32(slice, 20)? as usize);
    let cmds = slice.get(32..32 + sizeofcmds).ok_or(Error::Truncated("load commands"))?;
    let mut at = 0;
    let mut sig = None;
    for _ in 0..ncmds {
        let (cmd, size) = (le32(cmds, at)?, le32(cmds, at + 4)? as usize);
        if size < 8 || at + size > cmds.len() {
            return Err(Error::BadLayout("a load command overruns the table"));
        }
        if cmd == LC_CODE_SIGNATURE {
            sig = Some((le32(cmds, at + 8)? as usize, le32(cmds, at + 12)? as usize));
            break;
        }
        at += size;
    }
    let (off, len) = sig.ok_or(Error::Unsigned)?;
    let blob = slice.get(off..off.checked_add(len).ok_or(Error::BadLayout("signature overflows"))?).ok_or(Error::Truncated("the signature"))?;
    if be32(blob, 0)? != CSMAGIC_EMBEDDED_SIGNATURE {
        return Err(Error::BadLayout("not an embedded signature"));
    }
    let count = be32(blob, 8)? as usize;
    let mut dir = None;
    for i in 0..count {
        let (slot, at) = (be32(blob, 12 + i * 8)?, be32(blob, 16 + i * 8)? as usize);
        if slot == CSSLOT_CODEDIRECTORY {
            dir = Some(at);
        }
    }
    let dir_at = dir.ok_or(Error::NoCodeDirectory)?;
    let dir = blob.get(dir_at..).ok_or(Error::Truncated("the code directory"))?;
    if be32(dir, 0)? != CSMAGIC_CODEDIRECTORY {
        return Err(Error::BadLayout("the directory slot is not a code directory"));
    }
    let length = be32(dir, 4)? as usize;
    let dir = dir.get(..length).ok_or(Error::Truncated("the code directory body"))?;
    let version = be32(dir, 8)?;
    let (hash_off, ident_off) = (be32(dir, 16)? as usize, be32(dir, 20)? as usize);
    let (n_code, code_limit) = (be32(dir, 28)?, be32(dir, 32)? as usize);
    let (hash_size, hash_type, page_log) = (*dir.get(36).ok_or(Error::Truncated("hash size"))?, *dir.get(37).ok_or(Error::Truncated("hash type"))?, *dir.get(39).ok_or(Error::Truncated("page size"))?);
    if hash_type != HASH_SHA256 || hash_size != 32 {
        return Err(Error::UnsupportedHash(hash_type));
    }
    if page_log == 0 || page_log > 20 {
        return Err(Error::BadLayout("a page size outside 2..1M"));
    }
    if code_limit > slice.len() {
        return Err(Error::BadLayout("the code limit is past the end of the file"));
    }
    let page = 1usize << page_log;
    if (n_code as usize) != code_limit.div_ceil(page) {
        return Err(Error::BadLayout("the page count does not cover the code limit"));
    }
    let identifier = c_string(dir, ident_off)?;
    let team_id = match version >= VERSION_TEAM_ID {
        true => match be32(dir, 48)? as usize {
            0 => None,
            t => Some(c_string(dir, t)?),
        },
        false => None,
    };
    for i in 0..n_code {
        let from = i as usize * page;
        let to = (from + page).min(code_limit);
        let want = dir.get(hash_off + i as usize * 32..hash_off + i as usize * 32 + 32).ok_or(Error::Truncated("a page hash"))?;
        if Sha256::digest(&slice[from..to]).as_slice() != want {
            return Err(Error::PageMismatch { index: i });
        }
    }
    Ok(Report { identifier, team_id, pages_checked: n_code, chain: Chain::NotChecked })
}

#[cfg(test)]
mod tests;
