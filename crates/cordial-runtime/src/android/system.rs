//! Android's `/system` tree, built from what the host has.
//!
//! Roblox asks for `/system/fonts/NotoSansCJK-Regular.ttc` at app startup.
//! Where the lookup fails the engine throws `Path does not exist: ""`, which
//! names nothing. The redirect is at the libc boundary, in
//! `native/system_paths.cpp`, because `/` may be read-only; this module builds
//! the directory it points at.

use std::collections::BTreeMap;
use std::ffi::CString;
use std::path::{Path, PathBuf};

unsafe extern "C" {
    fn cordial_set_system_root(root: *const std::ffi::c_char);
    fn cordial_set_files_dir(dir: *const std::ffi::c_char);
}

/// Tell the framework layer which files directory this profile uses. Pass the
/// same path as to `nativeSetFilesDirectory`, and do it before anything asks,
/// because the C++ side caches on first use (ADR-012).
pub fn set_files_dir(dir: &Path) {
    if let Ok(c) = CString::new(dir.to_string_lossy().as_bytes()) {
        // SAFETY: the callee copies the string; `c` need not outlive the call.
        unsafe { cordial_set_files_dir(c.as_ptr()) };
    }
}

/// Where the host's fonts live. Searched in order; later entries do not
/// override earlier ones, so a user font never shadows a system one by accident.
const FONT_DIRS: &[&str] = &["/usr/share/fonts", "/usr/local/share/fonts", "/run/host/usr/share/fonts"];

/// Android font file names worth answering for, with host fonts to stand in.
/// Only the first is known to be requested; the rest of the AOSP set costs a
/// symlink each and turns a hard failure into a slightly wrong glyph.
const ALIASES: &[(&str, &[&str])] = &[
    ("NotoSansCJK-Regular.ttc", &["NotoSansCJK-Regular.ttc", "NotoSansCJKjp-Regular.otf"]),
    ("Roboto-Regular.ttf", &["NotoSans-Regular.ttf", "DejaVuSans.ttf"]),
    ("Roboto-Bold.ttf", &["NotoSans-Bold.ttf", "DejaVuSans-Bold.ttf"]),
    ("DroidSans.ttf", &["NotoSans-Regular.ttf", "DejaVuSans.ttf"]),
    ("DroidSansMono.ttf", &["NotoSansMono-Regular.ttf", "DejaVuSansMono.ttf"]),
    ("DroidSansFallback.ttf", &["NotoSansCJK-Regular.ttc", "DejaVuSans.ttf"]),
    ("NotoColorEmoji.ttf", &["NotoColorEmoji.ttf"]),
];

fn cache_root() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .unwrap_or_else(std::env::temp_dir)
        .join("cordial/system")
}

/// Every font file the host has, by file name. First writer wins.
fn host_fonts() -> BTreeMap<String, PathBuf> {
    let mut found = BTreeMap::new();
    let mut roots: Vec<PathBuf> = FONT_DIRS.iter().map(PathBuf::from).collect();
    if let Some(home) = std::env::var_os("HOME") {
        roots.push(PathBuf::from(&home).join(".local/share/fonts"));
        roots.push(PathBuf::from(&home).join(".fonts"));
    }
    for root in roots {
        walk(&root, &mut found, 0);
    }
    found
}

fn walk(dir: &Path, out: &mut BTreeMap<String, PathBuf>, depth: usize) {
    // Font trees are shallow. The bound is against a symlink loop, not against
    // any real directory layout.
    if depth > 6 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(&p, out, depth + 1);
        } else if is_font(&p) {
            if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                out.entry(name.to_string()).or_insert(p.clone());
            }
        }
    }
}

fn is_font(p: &Path) -> bool {
    matches!(
        p.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref(),
        Some("ttf" | "ttc" | "otf" | "otc")
    )
}

/// Pick the host file that should answer for an Android font name.
fn resolve<'a>(candidates: &[&str], fonts: &'a BTreeMap<String, PathBuf>) -> Option<&'a PathBuf> {
    candidates.iter().find_map(|c| fonts.get(*c))
}

/// Build the tree and arm the redirect, returning the directory serving
/// `/system`. Never fails the launch: wrong glyphs beat refusing to start, and
/// with the redirect armed a miss shows under `linker::paths` tracing.
pub fn install() -> PathBuf {
    let root = cache_root();
    let fonts_dir = root.join("fonts");
    let _ = std::fs::create_dir_all(&fonts_dir);

    let fonts = host_fonts();
    let mut linked = 0usize;

    // Every host font under its own name first, so an exact request for a font
    // the host happens to have resolves to the real thing rather than a stand-in.
    for (name, path) in &fonts {
        if link(path, &fonts_dir.join(name)) {
            linked += 1;
        }
    }
    linked += link_aliases(&fonts, &fonts_dir);

    if std::env::var_os("CORDIAL_ANDROID_TRACE").is_some() {
        tracing::debug!(target: "fonts", "/system served from {} ({linked} fonts)", root.display());
    }

    if let Ok(c) = CString::new(root.to_string_lossy().as_bytes()) {
        // SAFETY: `cordial_set_system_root` copies the string; `c` need not
        // outlive the call.
        unsafe { cordial_set_system_root(c.as_ptr()) };
    }
    root
}

/// Link the AOSP names the host does not have. Each is looked up again on every
/// start, so a better stand-in installed since then takes over.
fn link_aliases(fonts: &BTreeMap<String, PathBuf>, fonts_dir: &Path) -> usize {
    ALIASES
        .iter()
        .filter(|(android, _)| !fonts.contains_key(*android))
        .filter_map(|(android, candidates)| Some((android, resolve(candidates, fonts)?)))
        .filter(|(android, src)| link(src, &fonts_dir.join(android)))
        .count()
}

/// Symlink `src` to `dest`, replacing a stale link. Returns whether `dest` names
/// a usable font afterwards.
fn link(src: &Path, dest: &Path) -> bool {
    if let Ok(existing) = std::fs::read_link(dest) {
        if existing == src {
            return true;
        }
        let _ = std::fs::remove_file(dest);
    } else if dest.exists() {
        return true;
    }
    std::os::unix::fs::symlink(src, dest).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_font_files_are_indexed() {
        assert!(is_font(Path::new("/x/NotoSansCJK-Regular.ttc")));
        assert!(is_font(Path::new("/x/DejaVuSans.TTF")));
        assert!(!is_font(Path::new("/x/fonts.dir")));
        assert!(!is_font(Path::new("/x/README")));
    }

    #[test]
    fn an_alias_prefers_the_exact_name_over_a_stand_in() {
        let mut fonts = BTreeMap::new();
        fonts.insert("DejaVuSans.ttf".to_string(), PathBuf::from("/h/DejaVuSans.ttf"));
        fonts.insert("NotoSans-Regular.ttf".to_string(), PathBuf::from("/h/NotoSans-Regular.ttf"));
        // Roboto-Regular's candidate list puts NotoSans first, so it wins even
        // though DejaVu is also present.
        let got = resolve(&["NotoSans-Regular.ttf", "DejaVuSans.ttf"], &fonts);
        assert_eq!(got, Some(&PathBuf::from("/h/NotoSans-Regular.ttf")));
    }

    #[test]
    fn a_better_stand_in_installed_later_takes_over() {
        let dir = std::env::temp_dir().join(format!("cordial-font-aliases-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut fonts = BTreeMap::new();
        for (name, linked) in [("DejaVuSans.ttf", 3), ("NotoSans-Regular.ttf", 3), ("Roboto-Regular.ttf", 2)] {
            let file = dir.join(format!("host-{name}"));
            std::fs::write(&file, "").unwrap();
            fonts.insert(name.to_string(), file.clone());
            assert_eq!(link_aliases(&fonts, &dir), linked);
            // A font the host has under the name itself is `install`'s to link.
            if name != "Roboto-Regular.ttf" {
                assert_eq!(std::fs::read_link(dir.join("Roboto-Regular.ttf")).unwrap(), file);
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_gives_up_rather_than_guessing() {
        let fonts = BTreeMap::new();
        assert!(resolve(&["NotoColorEmoji.ttf"], &fonts).is_none());
    }
}
