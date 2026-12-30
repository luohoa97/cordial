//! Draw the text editor in the font the engine asked for.
//!
//! The editor is a `gtk::Text` over a box the engine drew, and the engine stops
//! drawing that box's own text while it is focused, so these glyphs are the
//! visible text: family and size have to match. The font id is the `font` int of
//! `NativeTextBoxInfo` (slot order taken from mocktail,
//! `src/jnivm/jnivm.cc:4016-4024`, Apache-2.0), mapped to a file by
//! `assets/android/fonts/font-mappings.json`.
//!
//! **Nothing here vendors a Roblox asset and nothing may**, the id table
//! included: fonts and table are read from the APK the *user* supplied, and the
//! only id-to-file literals are [`SOURCE_SANS_FALLBACKS`].
//!
//! The shipped table does not cover every `Enum.Font`, so a fallback is
//! mandatory, and slant is allowed only to ids that mean it ([`ITALIC_IDS`]).
//! Family, weight and slant come from `FcFreeTypeQuery` on the extracted file,
//! not from `content/fonts/families/*.json`, whose names and weights disagree
//! with what Pango resolves (`docs/analysis/log-text-entry.md`).
//!
//! [`install`] registers one font at window creation; the rest are registered on
//! first lookup, so a launch does not pay for them. fontconfig is reached through
//! `dlsym`, so it is not a build-time dependency.

use std::collections::{BTreeMap, HashSet};
use std::ffi::{c_char, c_int, c_uint, c_void, CStr, CString};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

/// What fontconfig calls Roblox's UI font, and therefore what Pango wants.
pub const FAMILY: &str = "Builder Sans";

const ASSET: &str = "content/fonts/BuilderSans-Regular.otf";
const MAPPINGS: &str = "android/fonts/font-mappings.json";
const FONT_ASSET_DIR: &str = "content/fonts/";

/// The `Enum.Font` ids whose manifest row is genuinely slanted: only
/// `SourceSansItalic`, 6. Any other id resolving to a slanted file is a wrong
/// answer (a renumbered manifest, or a bad family match) and is refused, since
/// drawing upright when unsure is the harmless failure.
const ITALIC_IDS: [i32; 1] = [6];

/// Ids the APK's manifest has no row for although each is a Source Sans Pro face
/// the archive ships, as `(id, file, OpenType weight)`: `SourceSans` (3), Bold
/// (4) and Light (5), the engine's default family for an unstyled box.
/// Unanswered they drew in another typeface. The weight is only what the file as
/// fontconfig reads it is checked against; a mismatch is not used.
const SOURCE_SANS_FALLBACKS: [(i32, &str, i32); 3] =
    [(3, "SourceSansPro-Regular.ttf", 400), (4, "SourceSansPro-Bold.ttf", 700), (5, "SourceSansPro-Light.ttf", 300)];

/// The id whose size ratio the [`SOURCE_SANS_FALLBACKS`] ids borrow.
/// `INFERRED`: the manifest gives 6 and 16 different ratios, so this is a guess
/// for ids 3 to 5, not a measurement.
const SOURCE_SANS_RATIO_ID: i32 = 6;

/// One shipped font file, as Pango can ask for it. Family alone is not enough:
/// several files share one (ids 46 to 49 are all `Builder Sans`), so setting
/// only the family would draw Medium and Bold boxes in Regular.
#[derive(Clone, Debug, PartialEq)]
pub struct Face {
    /// The family string as fontconfig reads it out of the file.
    pub family: String,
    /// OpenType/CSS weight, 400 regular and 700 bold, which is what Pango's
    /// `Weight` takes. fontconfig's own scale differs (80 is Regular there and
    /// Thin here).
    pub weight: i32,
    pub italic: bool,
    /// The manifest's `fromRbxFontRatio` for this id, or `1.0` when nothing
    /// closer to the truth is known (see [`parse_mappings`]).
    pub from_rbx_font_ratio: f32,
}

impl Face {
    /// The face to draw with when nothing better is known: Roblox's UI font at
    /// regular weight. The ratio is `1.0` because there is no id row to read one
    /// from.
    fn default_face() -> Face {
        Face { family: FAMILY.to_owned(), weight: 400, italic: false, from_rbx_font_ratio: 1.0 }
    }
}

/// Register Roblox's UI font, returning the family name for the editor to ask
/// for. On `None` the caller uses whatever Pango would: a mismatched font is
/// cosmetic, but no editor would make typing invisible.
pub fn install() -> Option<&'static str> {
    let path = stage(ASSET)?;
    if !register(&path) {
        return None;
    }
    DEFAULT_REGISTERED.store(true, std::sync::atomic::Ordering::Release);
    tracing::debug!(target: "fonts", "editor font: registered {FAMILY} from the APK");
    Some(FAMILY)
}

/// Whether [`install`] actually got [`FAMILY`] into fontconfig. Read by
/// [`registered_default`]: Pango substitutes silently for an unregistered
/// family, so a face naming it would only look resolved.
static DEFAULT_REGISTERED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The face for a font id the engine named. `None` means this build ships no
/// file for it, as for a marketplace font (see [`log_unresolved`]); the caller
/// draws the default face.
pub fn face_for_id(id: i32) -> Option<&'static Face> {
    let face = table().by_id.get(&id);
    if let Some(face) = face {
        log_resolved(id, face);
    }
    face
}

/// Say once per id which face it was drawn in. Not behind `input::text` tracing:
/// a bug report from the launcher has to carry the id without anybody setting a
/// variable. Names the id and face, never anything typed.
fn log_resolved(id: i32, face: &Face) {
    static SEEN: OnceLock<Mutex<HashSet<i32>>> = OnceLock::new();
    let seen = SEEN.get_or_init(|| Mutex::new(HashSet::new()));
    let mut seen = seen.lock().unwrap_or_else(|e| e.into_inner());
    if seen.insert(id) {
        tracing::info!(target: "fonts", "editor font: {}", describe_resolved(id, face));
    }
}

/// The words for [`log_resolved`], split out so the wording is testable
/// without a process-wide set that only ever answers once.
fn describe_resolved(id: i32, face: &Face) -> String {
    format!("id {id} is drawn in {} weight {}{}", face.family, face.weight, if face.italic { " italic" } else { "" })
}

/// The face for an id that resolved to nothing. Prefers the archive's own row
/// for [`FAMILY`], else the constant if [`install`] registered it, else `None`,
/// which leaves the caller on the process-wide family.
pub fn default_face() -> Option<&'static Face> {
    table().default.as_ref()
}

/// Every candidate slot, in the order the trace prints them. Slot 8 is
/// `textColor` and 0 to 4 are floats. Slot 10 (`textInputType` in
/// `RawTextBoxInfo`) stays listed so that reading can be tested.
pub const CANDIDATE_SLOTS: [u8; 5] = [6, 7, 9, 10, 11];

/// The slot `native/android_classes.cpp` guesses, and this module's default.
///
/// **`INFERRED`**: slot 9 read 46 (`BuilderSans-Regular.otf`) on two login-screen
/// boxes, and mocktail's constructor order agrees (see `RawTextBoxInfo`).
const DEFAULT_FONT_SLOT: u8 = 9;

/// Which constructor slot to read the font id out of.
///
/// `CORDIAL_TEXTBOX_FONT_SLOT=<6|7|9|10|11>` overrides it and `none` turns
/// per-box fonts off, so the unknown slot can be settled in a game without a
/// rebuild. A rejected value is logged, not quietly ignored.
pub fn font_slot() -> Option<u8> {
    static SLOT: OnceLock<Option<u8>> = OnceLock::new();
    *SLOT.get_or_init(|| {
        let raw = std::env::var("CORDIAL_TEXTBOX_FONT_SLOT").ok();
        match parse_font_slot(raw.as_deref()) {
            Ok(slot) => slot,
            Err(bad) => {
                tracing::warn!(
                    target: "fonts",
                    "CORDIAL_TEXTBOX_FONT_SLOT={bad} is not one of \
                     {CANDIDATE_SLOTS:?} or \"none\"; using slot {DEFAULT_FONT_SLOT}"
                );
                Some(DEFAULT_FONT_SLOT)
            }
        }
    })
}

/// `Ok(Some(slot))` for a candidate, `Ok(None)` for "off", `Err(the input)` for
/// anything else. Split out from [`font_slot`] because the `OnceLock` and the
/// environment make that one untestable and this one pure.
fn parse_font_slot(raw: Option<&str>) -> Result<Option<u8>, String> {
    let Some(raw) = raw else {
        return Ok(Some(DEFAULT_FONT_SLOT));
    };
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("none") || trimmed.eq_ignore_ascii_case("off") {
        return Ok(None);
    }
    match trimmed.parse::<u8>() {
        Ok(slot) if CANDIDATE_SLOTS.contains(&slot) => Ok(Some(slot)),
        _ => Err(raw.to_owned()),
    }
}

/// The value of one constructor slot, by number. A match rather than an index,
/// so that a slot that cannot carry an id returns `None` and not a float read as
/// an integer.
pub fn slot_value(info: &cordial_linker_sys::game_activity::RawTextBoxInfo, slot: u8) -> Option<i32> {
    match slot {
        6 => Some(info.x_alignment),
        7 => Some(info.y_alignment),
        9 => Some(info.font),
        10 => Some(info.text_input_type),
        11 => Some(info.return_key_type),
        _ => None,
    }
}

/// The font id this spec carries, under whichever slot is currently selected,
/// or `None` when per-box fonts are switched off.
pub fn font_id(info: &cordial_linker_sys::game_activity::RawTextBoxInfo) -> Option<i32> {
    slot_value(info, font_slot()?)
}

/// Say once per id that it could not be resolved. Once, because the editor is
/// restyled on every keystroke. Said at all because a custom or marketplace font
/// reads as `Enum.Font.Unknown` (100), and the number is all a bug report has to
/// go on.
pub fn log_unresolved(id: i32, drawn: Option<&Face>) {
    static SEEN: OnceLock<Mutex<HashSet<i32>>> = OnceLock::new();
    let seen = SEEN.get_or_init(|| Mutex::new(HashSet::new()));
    let mut seen = seen.lock().unwrap_or_else(|e| e.into_inner());
    if !seen.insert(id) {
        return;
    }
    match drawn {
        Some(face) => tracing::warn!(
            target: "fonts",
            "editor font: id {id} has no row in the APK's font-mappings.json; \
             drawing {} instead",
            face.family
        ),
        None => tracing::warn!(
            target: "fonts",
            "editor font: id {id} has no row in the APK's font-mappings.json \
             and no shipped face could be registered; the editor keeps whatever family \
             the process already had"
        ),
    }
}

// ------------------------------------------------------------- the table

struct Table {
    by_id: BTreeMap<i32, Face>,
    /// `None` when nothing this process can name was registered -- see
    /// [`default_face`].
    default: Option<Face>,
}

/// The table that means "the archive told us nothing", which is not the same as
/// "this build ships no fonts" and must not draw as though it were.
fn empty_table() -> Table {
    Table { by_id: BTreeMap::new(), default: registered_default() }
}

/// The constant face, but only if it is really in fontconfig.
fn registered_default() -> Option<Face> {
    DEFAULT_REGISTERED.load(std::sync::atomic::Ordering::Acquire).then(Face::default_face)
}

/// Build the id-to-face table once, on first use. Failures leave it short rather
/// than failing the launch. A font that would not register is absent, never
/// present under a guessed family.
fn table() -> &'static Table {
    static TABLE: OnceLock<Table> = OnceLock::new();
    TABLE.get_or_init(build_table)
}

fn build_table() -> Table {
    let started = std::time::Instant::now();
    let Some(bytes) = super::asset::read_asset(MAPPINGS) else {
        tracing::warn!(
            target: "fonts",
            "editor font: assets/{MAPPINGS} is not in this APK; \
             every box keeps the process-wide family"
        );
        return empty_table();
    };
    let entries = match parse_mappings(bytes) {
        Ok(entries) => entries,
        Err(why) => {
            tracing::warn!(
                target: "fonts",
                "editor font: assets/{MAPPINGS} did not parse ({why}); \
                 every box keeps the process-wide family"
            );
            return empty_table();
        }
    };

    // Each file is staged and registered once, failures remembered too: ids
    // share files (`Arimo-Regular.ttf` is 1 and 50), so a failure would
    // otherwise be retried and counted twice.
    let mut faces: BTreeMap<String, Option<Face>> = BTreeMap::new();
    let load = |file: &str| -> Option<Face> {
        stage(&format!("{FONT_ASSET_DIR}{file}")).filter(|path| register(path)).and_then(|path| query_face(&path))
    };
    for (_, file, _) in &entries {
        if !faces.contains_key(file) {
            let face = load(file);
            faces.insert(file.clone(), face);
        }
    }
    let mut by_id = rows_to_faces(&entries, &faces);
    add_missing_source_sans(&mut by_id, |file| {
        // Same per-file cache as the rows, so a build that does add a row for
        // one of these files does not stage it twice.
        if !faces.contains_key(file) {
            let face = load(file);
            faces.insert(file.to_owned(), face);
        }
        faces.get(file).cloned().flatten()
    });
    let failed = faces.values().filter(|f| f.is_none()).count();

    // The default follows the archive where the archive has an opinion. If a
    // future build renumbers Builder Sans or ships it at a different weight,
    // this tracks it; the constant is only reached when the table is unusable.
    let default = pick_default(&by_id);

    tracing::debug!(
        target: "fonts",
        "editor font: {} ids resolved ({} manifest rows) to {} faces in {} ms{}",
        by_id.len(),
        entries.len(),
        faces.len() - failed,
        started.elapsed().as_millis(),
        if failed == 0 { String::new() } else { format!(", {failed} file(s) unusable") }
    );
    Table { by_id, default }
}

/// Join the manifest's rows with what fontconfig read from each file. A row whose
/// file would not register is absent, and a slanted file for an id outside
/// [`ITALIC_IDS`] is dropped with a log line.
fn rows_to_faces(entries: &[(i32, String, f32)], faces: &BTreeMap<String, Option<Face>>) -> BTreeMap<i32, Face> {
    let mut by_id = BTreeMap::new();
    for (id, file, ratio) in entries {
        // Faces are cached per file but the ratio is per id, so it is stamped on
        // this id's own copy.
        let Some(Some(face)) = faces.get(file) else { continue };
        if !admit(*id, face) {
            tracing::warn!(
                target: "fonts",
                "editor font: id {id} maps to {file}, which is italic, and id {id} \
                 is not an italic font; drawing the default face for it instead"
            );
            continue;
        }
        let mut face = face.clone();
        face.from_rbx_font_ratio = *ratio;
        by_id.insert(*id, face);
    }
    by_id
}

/// Whether `face` may stand for `id`: slanted faces only for italic ids.
fn admit(id: i32, face: &Face) -> bool {
    !face.italic || ITALIC_IDS.contains(&id)
}

/// Give ids 3, 4 and 5 their face from [`SOURCE_SANS_FALLBACKS`]. A row the
/// archive supplies always wins. `load` is a parameter so the choice can be
/// tested without fontconfig.
fn add_missing_source_sans(by_id: &mut BTreeMap<i32, Face>, mut load: impl FnMut(&str) -> Option<Face>) {
    let ratio = by_id.get(&SOURCE_SANS_RATIO_ID).map_or(1.0, |f| f.from_rbx_font_ratio);
    for (id, file, weight) in SOURCE_SANS_FALLBACKS {
        if by_id.contains_key(&id) {
            continue;
        }
        let Some(mut face) = load(file) else { continue };
        // Check the file against what the id means: a slanted or differently
        // weighted face is not this id's.
        if face.italic || face.weight != weight {
            tracing::warn!(
                target: "fonts",
                "editor font: {file} reads as weight {} italic {}, not the upright \
                 weight {weight} that id {id} names; id {id} keeps the default face",
                face.weight, face.italic
            );
            continue;
        }
        face.from_rbx_font_ratio = ratio;
        by_id.insert(id, face);
    }
}

/// The face an id with no face of its own is drawn in: upright, regular, in the
/// UI family. Never a neighbour's face, which could be slanted.
fn pick_default(by_id: &BTreeMap<i32, Face>) -> Option<Face> {
    by_id.values().find(|f| f.family == FAMILY && f.weight == 400 && !f.italic).cloned().or_else(registered_default)
}

/// Read `font-mappings.json` into id, filename and `fromRbxFontRatio` rows.
/// Parsed as a `serde_json::Value` because this crate has no `serde` derive.
///
/// `host_window/text_overlay.rs` multiplies `font_size` by the ratio; without it the editor's
/// text is visibly larger than the engine's (`docs/analysis/log-text-entry.md`).
fn parse_mappings(bytes: &[u8]) -> Result<Vec<(i32, String, f32)>, String> {
    let value: serde_json::Value = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    let array = value.as_array().ok_or("top level is not an array")?;
    let mut out = Vec::with_capacity(array.len());
    for entry in array {
        let Some(id) = entry.get("enum").and_then(serde_json::Value::as_i64) else {
            continue;
        };
        let Some(file) = entry.get("font").and_then(serde_json::Value::as_str) else {
            continue;
        };
        // `font` is a bare filename, joined onto both an asset name and a cache
        // path below, so a row with a separator or `..` is dropped.
        if file.is_empty() || file.contains('/') || file.contains('\\') || file.contains("..") {
            continue;
        }
        let Ok(id) = i32::try_from(id) else { continue };
        // A row without a usable ratio still names a font; 1.0 draws it at the
        // size the engine said.
        let ratio = entry.get("fromRbxFontRatio").and_then(serde_json::Value::as_f64).map(|r| r as f32).unwrap_or(1.0);
        out.push((id, file.to_owned(), ratio));
    }
    if out.is_empty() {
        return Err("no usable rows".into());
    }
    Ok(out)
}

// ------------------------------------------------------- fontconfig, by dlsym

/// Extract one asset to the font cache and return where it landed.
fn stage(asset: &str) -> Option<PathBuf> {
    let bytes = super::asset::read_asset(asset)?;
    let name = asset.rsplit('/').next()?;
    let path = cache_dir()?.join(name);
    std::fs::create_dir_all(path.parent()?).ok()?;
    // Comparing size only is enough for a versioned asset from a signed APK, and
    // hashing every font at launch is not worth the startup cost.
    let stale = std::fs::metadata(&path).map(|m| m.len() != bytes.len() as u64).unwrap_or(true);
    if stale {
        std::fs::write(&path, bytes).ok()?;
    }
    Some(path)
}

/// Hand one file to the process's fontconfig. `false` if it would not take it.
fn register(path: &std::path::Path) -> bool {
    let Some(add) = fc_sym::<fc::AddFile>("FcConfigAppFontAddFile") else {
        return false;
    };
    let Some(c_path) = path.to_str().and_then(|p| CString::new(p).ok()) else {
        return false;
    };
    // SAFETY: the signature matches fontconfig's public declaration, the path
    // is NUL-terminated and outlives the call, and a null config means "the
    // current configuration", which is what GTK built.
    unsafe { add(std::ptr::null_mut(), c_path.as_ptr()) != 0 }
}

/// The family, weight and slant fontconfig reads out of a file. Filenames cannot
/// be trusted: `HWYGOTH.ttf` is `Highway Gothic`, and the families manifest
/// calls a bold `Comic Neue Angular` Regular.
fn query_face(path: &std::path::Path) -> Option<Face> {
    let query = fc_sym::<fc::Query>("FcFreeTypeQuery")?;
    let get_string = fc_sym::<fc::GetString>("FcPatternGetString")?;
    let get_integer = fc_sym::<fc::GetInteger>("FcPatternGetInteger")?;
    let destroy = fc_sym::<fc::Destroy>("FcPatternDestroy")?;
    let to_opentype = fc_sym::<fc::WeightToOpenType>("FcWeightToOpenType")?;

    let c_path = path.to_str().and_then(|p| CString::new(p).ok())?;
    let mut count: c_int = 0;
    // SAFETY: the path outlives the call; a null `blanks` is what fontconfig's
    // own callers pass; `count` is a live out-parameter. The returned pattern
    // is owned here and destroyed below on every path out.
    let pattern = unsafe { query(c_path.as_ptr(), 0, std::ptr::null_mut(), &mut count) };
    if pattern.is_null() {
        return None;
    }
    let mut family: *mut c_char = std::ptr::null_mut();
    let mut weight: c_int = -1;
    let mut slant: c_int = 0;
    // SAFETY: object names are NUL-terminated literals and every out-parameter
    // is live. `FcResultMatch` is 0. The string belongs to the pattern, so it
    // is copied before the pattern is destroyed.
    unsafe {
        let ok_family = get_string(pattern, c"family".as_ptr(), 0, &mut family) == 0;
        let ok_weight = get_integer(pattern, c"weight".as_ptr(), 0, &mut weight) == 0;
        let _ = get_integer(pattern, c"slant".as_ptr(), 0, &mut slant);
        let family = if ok_family && !family.is_null() {
            CStr::from_ptr(family).to_string_lossy().into_owned()
        } else {
            String::new()
        };
        let out = if family.is_empty() {
            None
        } else {
            Some(Face {
                // fontconfig's weight scale is not Pango's; see `Face::weight`.
                weight: if ok_weight { to_opentype(weight) } else { 400 },
                // FC_SLANT_ROMAN is 0; italic is 100 and oblique 110.
                italic: slant != 0,
                family,
                // Per file, and the ratio is per id: `build_table` overwrites it.
                from_rbx_font_ratio: 1.0,
            })
        };
        destroy(pattern);
        out
    }
}

/// fontconfig's entry points, resolved out of whatever already loaded it.
mod fc {
    use super::{c_char, c_int, c_uint, c_void};

    pub type AddFile = unsafe extern "C" fn(*mut c_void, *const c_char) -> c_int;
    pub type Query = unsafe extern "C" fn(*const c_char, c_uint, *mut c_void, *mut c_int) -> *mut c_void;
    pub type GetString = unsafe extern "C" fn(*mut c_void, *const c_char, c_int, *mut *mut c_char) -> c_int;
    pub type GetInteger = unsafe extern "C" fn(*mut c_void, *const c_char, c_int, *mut c_int) -> c_int;
    pub type Destroy = unsafe extern "C" fn(*mut c_void);
    pub type WeightToOpenType = unsafe extern "C" fn(c_int) -> c_int;
}

/// One fontconfig symbol out of the process, or `None` if fontconfig is not in
/// it -- which is handled rather than assumed away, because a headless unit
/// test process has no GTK in it and must not abort here.
fn fc_sym<T: Copy>(symbol: &str) -> Option<T> {
    let name = CString::new(symbol).ok()?;
    let sym = crate::bionic::host_symbol(&name)?;
    // SAFETY: every `T` this is instantiated with is a function pointer type
    // declared to match fontconfig's public header.
    unsafe { crate::ffi_util::fn_from_address(sym as *const c_void) }
}

/// Beside the extracted libraries, for the same reason they are there: it came
/// out of the APK and is reproducible from it, so it belongs in a cache the
/// user can delete rather than in their data directory.
fn cache_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))?;
    Some(base.join("cordial").join("fonts"))
}

#[cfg(test)]
mod tests;
