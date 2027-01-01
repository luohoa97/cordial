//! What Cordial does only when the GPU is NVIDIA's.
//!
//! This project has no NVIDIA hardware, so behaviour here is either true of any
//! host or a reaction to a reported failure, labelled `INFERRED` where nothing
//! shows it fixes it. See `docs/analysis/nvidia-support.md` and
//! `docs/adr/ADR-046-nvidia-is-gated-on-the-vendor-id.md`.
//!
//! The gate is the rendering device's `vendorID`, never "an NVIDIA kernel module
//! is loaded": a hybrid laptop has the module and may render on the other GPU.
//! `CORDIAL_FORCE_GPU_VENDOR` changes what the gate says, and nothing the engine
//! sees, to exercise this path on other hardware.
//!
//! No Vulkan calls here: the unsafe ones that feed this are in `cordial-runtime`.

use crate::i18n::{fill, noop, tr};
use std::path::Path;

/// NVIDIA's PCI vendor id, which is also what `VkPhysicalDeviceProperties.vendorID`
/// carries for their proprietary driver.
pub const VENDOR_ID: u32 = 0x10DE;

/// The environment variable that overrides the gate. Test-only.
pub const FORCE_VENDOR_ENV: &str = "CORDIAL_FORCE_GPU_VENDOR";

/// Test-only: make the first N present-modes queries fail with
/// `VK_ERROR_UNKNOWN`, to watch [`retry`] recover. It says nothing about whether
/// a retry cures the real failure.
pub const FAIL_PRESENT_MODES_ENV: &str = "CORDIAL_TEST_FAIL_PRESENT_MODES";

/// Where the maintainers' write-up lives, for the hints this module prints.
pub const DOC_URL: &str = "https://github.com/luohoa97/cordial/blob/main/docs/nvidia.md";

pub fn is_nvidia(vendor_id: u32) -> bool {
    vendor_id == VENDOR_ID
}

// ------------------------------------------------------------ driver version

/// Whether `driverVersion` is in NVIDIA's own packing. Mesa's NVK reports
/// NVIDIA's vendor id too, but packs as Vulkan does, and its major is Mesa's
/// (26), where the proprietary driver has been past 300 since before Vulkan. The
/// major sits in the same bits either way. The Switch's Tegra driver is series 32
/// and packs as NVIDIA does: read the Vulkan way, 32.7.04 logged as 32.28.256.
fn nvidia_packed(vendor_id: u32, major: u32) -> bool {
    is_nvidia(vendor_id) && (major >= 100 || major == 32)
}

/// A driver version as NVIDIA packs it into
/// `VkPhysicalDeviceProperties.driverVersion`.
///
/// **Not `VK_MAKE_VERSION`**: 10 bits of major, 8 of minor, 8 of patch, 6 of
/// tail. Roblox's log prints it 10/10/12, so its `550.652.64` is really
/// `550.163.01`. The minor wraps at 256 (535.309.01 does not fit), so only the
/// major is trusted: the advisory keys on it alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DriverVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl DriverVersion {
    pub fn from_packed(packed: u32) -> Self {
        DriverVersion { major: packed >> 22, minor: (packed >> 14) & 0xff, patch: (packed >> 6) & 0xff }
    }

    /// The ordinary Vulkan packing, 10 bits, 10 and 12, which Mesa uses.
    pub fn from_vulkan(packed: u32) -> Self {
        DriverVersion { major: packed >> 22, minor: (packed >> 12) & 0x3ff, patch: packed & 0xfff }
    }

    /// `major.minor` alone when there is no patch, as NVIDIA prints `550.120`,
    /// and `major.minor.NN` with the patch zero-padded to two digits otherwise,
    /// as it prints `550.163.01` and `580.82.09`.
    pub fn text(&self) -> String {
        if self.patch == 0 {
            format!("{}.{}", self.major, self.minor)
        } else {
            format!("{}.{}.{:02}", self.major, self.minor, self.patch)
        }
    }

    /// Parses the same text back, for the override.
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.trim().split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next()?.parse().ok()?;
        let patch = match parts.next() {
            Some(p) => p.parse().ok()?,
            None => 0,
        };
        if parts.next().is_some() {
            return None;
        }
        Some(DriverVersion { major, minor, patch })
    }
}

/// Driver series reported to crash Roblox's Vulkan renderer at the first
/// render-target resize (Sober #2180 and others, see
/// `docs/analysis/nvidia-support.md`).
///
/// `INFERRED` that it applies to Cordial, which nobody has run on these drivers,
/// and not every 535 or 550 release is known to do it. So this warns and does
/// not refuse.
pub fn driver_advisory(major: u32) -> Option<&'static str> {
    match major {
        535 | 550 => Some(
            "NVIDIA driver series 535 and 550 have been reported to crash Roblox's Vulkan \
             renderer as the window is first resized, on Roblox builds from June 2026. \
             Reporters fixed it by moving to driver 580 or newer, or by switching the \
             Renderer to OpenGL ES in Settings.",
        ),
        _ => None,
    }
}

/// Whether this driver crashes compiling shaders that use `RelaxedPrecision`.
///
/// The Tegra X1 driver of the Nintendo Switch, 32.7.x, dereferences null on a
/// GLSL `Pow` whose base is an arithmetic result with that decoration: 29 of
/// the 1837 shaders in Roblox 2.749 (issue #485). Measured with NVIDIA's own
/// compiler under qemu; `INFERRED` that it lets a Switch play. The whole 32
/// series is gated, though only 32.7.4 and 32.7.6 were tested.
pub fn relaxed_precision_crashes(g: &Gate) -> bool {
    g.nvidia() && g.driver.major == 32
}

/// `code` without its `RelaxedPrecision` decorations, and how many there were.
/// The decoration only permits lower precision, so removing it is always valid.
///
/// `None` when there is nothing to remove, or when this is not SPIR-V this can
/// walk to its end: the driver then gets the engine's own bytes.
pub fn strip_relaxed_precision(code: &[u32]) -> Option<(Vec<u32>, usize)> {
    const MAGIC: u32 = 0x0723_0203;
    const HEADER_WORDS: usize = 5;
    const OP_DECORATE: u32 = 71;
    const OP_MEMBER_DECORATE: u32 = 72;
    const RELAXED_PRECISION: u32 = 0;

    if code.len() < HEADER_WORDS || code[0] != MAGIC {
        return None;
    }
    let (header, mut rest) = code.split_at(HEADER_WORDS);
    let mut out = Vec::with_capacity(code.len());
    out.extend_from_slice(header);
    let mut removed = 0;
    while let Some(&first) = rest.first() {
        let words = (first >> 16) as usize;
        if words == 0 || words > rest.len() {
            return None;
        }
        let (op, tail) = rest.split_at(words);
        rest = tail;
        let decoration = match first & 0xffff {
            OP_DECORATE => op.get(2),
            OP_MEMBER_DECORATE => op.get(3),
            _ => None,
        };
        if decoration == Some(&RELAXED_PRECISION) {
            removed += 1;
        } else {
            out.extend_from_slice(op);
        }
    }
    (removed > 0).then_some((out, removed))
}

// ----------------------------------------------------------------- the gate

/// What the override asked for: a vendor id to gate as, and optionally a driver
/// version to gate the advisory as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VendorOverride {
    pub vendor_id: u32,
    pub driver: Option<DriverVersion>,
}

/// `CORDIAL_FORCE_GPU_VENDOR=0x10de`, `10de`, `4318` or `nvidia`, optionally
/// followed by `@550.163.01`. Anything else is ignored rather than guessed at,
/// so a typo leaves the gate reading the real device.
pub fn parse_override(text: &str) -> Option<VendorOverride> {
    let (vendor, driver) = match text.split_once('@') {
        Some((v, d)) => (v, Some(DriverVersion::parse(d)?)),
        None => (text, None),
    };
    let v = vendor.trim().to_ascii_lowercase();
    let vendor_id = if v == "nvidia" {
        VENDOR_ID
    } else if let Some(hex) = v.strip_prefix("0x") {
        u32::from_str_radix(hex, 16).ok()?
    } else if v.len() == 4 && v.chars().all(|c| c.is_ascii_hexdigit()) && v.chars().any(|c| c.is_ascii_alphabetic()) {
        // `10de` has letters in it; `4318` does not and is decimal, which is why
        // this arm requires one, or a four-digit decimal would be read as hex.
        u32::from_str_radix(&v, 16).ok()?
    } else {
        v.parse::<u32>().ok()?
    };
    Some(VendorOverride { vendor_id, driver })
}

/// The override for this process, read once by the caller.
pub fn override_from_env() -> Option<VendorOverride> {
    parse_override(&std::env::var(FORCE_VENDOR_ENV).ok()?)
}

/// What the runtime gates on for one physical device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gate {
    pub vendor_id: u32,
    pub driver: DriverVersion,
    /// Whether the override changed either value. The identity line says so,
    /// because a log that read as a real NVIDIA device when it was a test
    /// would be the broken instrument this project keeps retracting.
    pub overridden: bool,
}

impl Gate {
    pub fn nvidia(&self) -> bool {
        is_nvidia(self.vendor_id)
    }
}

pub fn gate(real_vendor_id: u32, real_packed_driver: u32, over: Option<VendorOverride>) -> Gate {
    let real = if nvidia_packed(real_vendor_id, real_packed_driver >> 22) {
        DriverVersion::from_packed(real_packed_driver)
    } else {
        DriverVersion::from_vulkan(real_packed_driver)
    };
    match over {
        None => Gate { vendor_id: real_vendor_id, driver: real, overridden: false },
        Some(o) => Gate {
            vendor_id: o.vendor_id,
            driver: o.driver.unwrap_or(real),
            overridden: o.vendor_id != real_vendor_id || o.driver.is_some_and(|d| d != real),
        },
    }
}

/// The one line the client prints for the device it renders on.
///
/// **A contract with [`crash_hint`]**, which reads it back through
/// [`vendor_from_identity_line`]: the launcher then speaks about NVIDIA only if
/// the runtime gated on it, rather than guessing in another process which GPU was
/// used.
pub fn identity_line(name: &str, real_vendor_id: u32, device_id: u32, g: &Gate) -> String {
    let mut line = format!("physical device \"{name}\" vendor 0x{real_vendor_id:04x} device 0x{device_id:04x}");
    if g.overridden {
        line.push_str(&format!(
            " -- gating as vendor 0x{:04x} driver {} ({FORCE_VENDOR_ENV}, test only)",
            g.vendor_id,
            g.driver.text()
        ));
    } else if nvidia_packed(real_vendor_id, g.driver.major) {
        line.push_str(&format!(
            " driver {} (packed; see the kernel module's version for the exact one)",
            g.driver.text()
        ));
    } else {
        line.push_str(&format!(" driver {}.{}.{}", g.driver.major, g.driver.minor, g.driver.patch));
    }
    line
}

/// The vendor id the gate used, read back out of an [`identity_line`].
pub fn vendor_from_identity_line(line: &str) -> Option<u32> {
    let rest = line.split("physical device \"").nth(1)?;
    // A test override, when there is one, is what the runtime gated on.
    if let Some(after) = rest.split(" -- gating as vendor 0x").nth(1) {
        let hex: String = after.chars().take_while(|c| c.is_ascii_hexdigit()).collect();
        return u32::from_str_radix(&hex, 16).ok();
    }
    let after = rest.split(" vendor 0x").nth(1)?;
    let hex: String = after.chars().take_while(|c| c.is_ascii_hexdigit()).collect();
    u32::from_str_radix(&hex, 16).ok()
}

/// The line the client prints when the advisory applies. Its own marker so the
/// launcher does not have to re-derive the driver series from text.
pub const ADVISORY_MARKER: &str = "NVIDIA advisory:";

/// The line the client prints when the present-modes retry gave up.
pub const PRESENT_MODES_GAVE_UP_MARKER: &str = "NVIDIA present-modes query still failing";

/// What the engine itself prints when that same call fails (Sober #171, #289),
/// so a Cordial log carries it too when the failure reaches the engine.
pub const PRESENT_MODES_ENGINE_ERROR: &str = "VULKAN ERROR: vkGetPhysicalDeviceSurfacePresentModesKHR";

// ------------------------------------------------------------------- retry

/// `VK_ERROR_UNKNOWN`, `VK_ERROR_INITIALIZATION_FAILED`,
/// `VK_ERROR_SURFACE_LOST_KHR`: reported for the present-modes query on hybrid
/// NVIDIA laptops and its neighbouring WSI calls. Out-of-memory and device-lost
/// are left alone: a retry cannot help and would only delay a real failure.
pub fn retryable_present_modes_error(rc: i32) -> bool {
    matches!(rc, -13 | -3 | -1_000_000_000)
}

/// Delays before each retry, in milliseconds. About 1.85 seconds in the worst
/// case, spent only when the engine is about to exit on a fatal error anyway.
pub const RETRY_DELAYS_MS: [u64; 4] = [100, 250, 500, 1000];

/// What [`retry`] did.
#[derive(Debug, PartialEq, Eq)]
pub struct Retried {
    pub rc: i32,
    /// Calls made, including the first.
    pub attempts: u32,
}

/// Call `call`; while it returns a retryable error, wait and call again.
///
/// On some hybrid laptops under Wayland the first present-modes query of a boot
/// fails until something else has run on the GPU
/// (`docs/analysis/nvidia-support.md`). A dGPU still waking is `INFERRED` as the
/// cause. The caller only uses this when the gate says NVIDIA.
///
/// Generic over the sleep so a test can watch the schedule without waiting.
pub fn retry(mut call: impl FnMut() -> i32, mut sleep: impl FnMut(u64), retryable: impl Fn(i32) -> bool) -> Retried {
    let mut rc = call();
    let mut attempts = 1;
    for delay in RETRY_DELAYS_MS {
        if !retryable(rc) {
            break;
        }
        sleep(delay);
        rc = call();
        attempts += 1;
    }
    Retried { rc, attempts }
}

// ------------------------------------------------ the host's NVIDIA driver

/// The version out of `/proc/driver/nvidia/version`.
///
/// The first line is `NVRM version: NVIDIA UNIX x86_64 Kernel Module  550.163.01  Tue ...`,
/// and `NVIDIA UNIX Open Kernel Module for x86_64  580.65.06  Release Build ...`
/// for the open modules. The version is the first token that has the shape of
/// one, which is more robust than counting words across both spellings.
pub fn parse_kernel_module_version(text: &str) -> Option<String> {
    for token in text.lines().next()?.split_whitespace() {
        let mut parts = token.split('.');
        let (Some(a), Some(b)) = (parts.next(), parts.next()) else { continue };
        let rest: Vec<&str> = parts.collect();
        let numeric = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
        if numeric(a) && a.len() >= 3 && numeric(b) && rest.len() <= 1 && rest.iter().all(|r| numeric(r)) {
            return Some(token.to_string());
        }
    }
    None
}

/// The kernel module's version, or `None` when no NVIDIA module is loaded.
///
/// `/proc/driver/nvidia/version` first because it is what is visible inside a
/// Flatpak sandbox's own `/proc`; `/sys/module/nvidia/version` second because it
/// is what Flatpak itself reads to choose the extension, and a plain version
/// string with no prefix.
pub fn host_driver_version() -> Option<String> {
    if let Ok(text) = std::fs::read_to_string("/proc/driver/nvidia/version")
        && let Some(v) = parse_kernel_module_version(&text)
    {
        return Some(v);
    }
    let text = std::fs::read_to_string("/sys/module/nvidia/version").ok()?;
    parse_kernel_module_version(text.trim())
}

/// Where the kernel exposes whether `nvidia-drm` was loaded with `modeset=1`.
/// `Y` or `N` on current kernels; `1` and `0` are accepted too, since the
/// parameter is a boolean and older text has been seen written either way.
pub const MODESET_PATH: &str = "/sys/module/nvidia_drm/parameters/modeset";

/// Reads a boolean module parameter's text. `None` for anything else, so an
/// unfamiliar value is reported as unfamiliar and not as "off".
pub fn parse_modeset(text: &str) -> Option<bool> {
    match text.trim() {
        "Y" | "y" | "1" => Some(true),
        "N" | "n" | "0" => Some(false),
        _ => None,
    }
}

/// `550.163.01` becomes `550-163-01`, which is how Flatpak names the extension.
pub fn dashed(version: &str) -> String {
    version.replace('.', "-")
}

/// The extension a Flatpak needs for a host driver.
pub fn extension_ref(version: &str) -> String {
    format!("org.freedesktop.Platform.GL.nvidia-{}", dashed(version))
}

/// Where a Flatpak sandbox mounts its GL extensions. The runtime declares the
/// extension point with `subdirectories = true`, so `GL.nvidia-550-163-01` shows
/// up as a directory `nvidia-550-163-01` here, beside `default` for Mesa.
pub const SANDBOX_GL_DIR: &str = "/usr/lib/x86_64-linux-gnu/GL";

/// The driver versions the sandbox carries, read off directory names like
/// `nvidia-550-163-01`. Empty when there are none, or the directory is absent.
pub fn sandbox_extension_versions(gl_dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(gl_dir) else { return Vec::new() };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let Some(rest) = name.strip_prefix("nvidia-").filter(|_| entry.path().is_dir()) else { continue };
        let parts: Vec<&str> = rest.split('-').collect();
        if (2..=3).contains(&parts.len())
            && parts.iter().all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
        {
            found.push(parts.join("."));
        }
    }
    found.sort();
    found
}

/// Whether a Flatpak has the userspace half of the driver that is loaded.
#[derive(Debug, PartialEq, Eq)]
pub enum FlatpakGl {
    /// Not running in a Flatpak. The host's own libraries are used, so there is
    /// no second copy to disagree.
    NotFlatpak,
    /// No NVIDIA kernel module is loaded; there is nothing to match.
    NoNvidiaModule,
    /// The sandbox carries exactly the version the host runs.
    Matches(String),
    /// The sandbox carries no NVIDIA GL extension at all.
    Missing { host: String },
    /// The sandbox carries some, and not the one the host runs.
    Different { host: String, found: Vec<String> },
}

/// The pure decision. [`flatpak_gl_here`] reads the machine; this is what a test
/// drives.
pub fn flatpak_gl(in_flatpak: bool, host: Option<&str>, found: &[String]) -> FlatpakGl {
    if !in_flatpak {
        return FlatpakGl::NotFlatpak;
    }
    let Some(host) = host else { return FlatpakGl::NoNvidiaModule };
    if found.iter().any(|f| dashed(f) == dashed(host)) {
        return FlatpakGl::Matches(host.to_string());
    }
    if found.is_empty() {
        FlatpakGl::Missing { host: host.to_string() }
    } else {
        FlatpakGl::Different { host: host.to_string(), found: found.to_vec() }
    }
}

/// [`flatpak_gl`] for this machine.
pub fn flatpak_gl_here() -> FlatpakGl {
    flatpak_gl(
        Path::new("/.flatpak-info").exists(),
        host_driver_version().as_deref(),
        &sandbox_extension_versions(Path::new(SANDBOX_GL_DIR)),
    )
}

impl FlatpakGl {
    /// What to tell the user, or `None` when there is nothing to tell.
    ///
    /// Sober users hit this mismatch often and fixed it with `flatpak update`
    /// (`docs/analysis/nvidia-support.md`). **That this text appears on a real
    /// mismatch is `INFERRED`**: the mount layout was read from the runtime's
    /// metadata, not from an NVIDIA machine.
    pub fn advice(&self) -> Option<String> {
        self.advice_in(str::to_owned)
    }

    /// The same in the user's language. [`Self::advice`] is for `--doctor`, which is not
    /// translated.
    pub fn translated_advice(&self) -> Option<String> {
        self.advice_in(tr)
    }

    fn advice_in(&self, language: fn(&str) -> String) -> Option<String> {
        match self {
            FlatpakGl::Missing { host } | FlatpakGl::Different { host, .. } => {
                let text = noop(
                    "The NVIDIA driver on this machine is {host}, but this Flatpak has no matching \
                     GL extension. Run `flatpak update`, or install {extension} (and the GL32 one). Flathub \
                     can be a day behind a new driver; until it catches up the game will run on \
                     another GPU or find none.",
                );
                Some(fill(&language(text), &[("host", host), ("extension", &extension_ref(host))]))
            }
            _ => None,
        }
    }
}

/// The `Graphics` row of `cordial --diagnostics`.
pub fn graphics_line() -> String {
    graphics_line_for(host_driver_version().as_deref(), &flatpak_gl_here())
}

pub fn graphics_line_for(host: Option<&str>, flatpak: &FlatpakGl) -> String {
    let Some(host) = host else {
        return "no NVIDIA kernel module loaded".into();
    };
    let mut line = format!("NVIDIA {host} (kernel module)");
    match flatpak {
        FlatpakGl::Matches(_) => line.push_str("; Flatpak GL extension matches"),
        FlatpakGl::Missing { .. } => line.push_str("; Flatpak has NO matching GL extension"),
        FlatpakGl::Different { found, .. } => {
            line.push_str(&format!("; Flatpak GL extension is {} and does not match", found.join(", ")))
        }
        FlatpakGl::NotFlatpak | FlatpakGl::NoNvidiaModule => {}
    }
    if let Some(v) = DriverVersion::parse(host)
        && driver_advisory(v.major).is_some()
    {
        line.push_str("; a series reported to crash Roblox's Vulkan renderer (docs/nvidia.md)");
    }
    line
}

// -------------------------------------------------------------- crash hints

/// A sentence for the launcher's crash page, when the client's output warrants one.
///
/// **Gated on the client's identity line**, so NVIDIA-shaped words elsewhere in a
/// log say nothing about another renderer. Each signature is a line Cordial or
/// the engine printed. `INFERRED` that a given crash has the cause named, hence
/// "may".
pub fn crash_hint(output: &str) -> Option<String> {
    let vendor = output.lines().find_map(vendor_from_identity_line)?;
    if !is_nvidia(vendor) {
        return None;
    }
    if output.contains(ADVISORY_MARKER) {
        return Some(format!(
            "{} {DOC_URL}",
            tr("This may be the NVIDIA driver: series 535 and 550 have been reported to crash \
                 Roblox's Vulkan renderer. A newer driver (580 or later) or Settings > Graphics > \
                 Renderer > OpenGL ES fixed it for people who reported it.",)
        ));
    }
    if output.contains(PRESENT_MODES_GAVE_UP_MARKER) || output.contains(PRESENT_MODES_ENGINE_ERROR) {
        return Some(format!(
            "{} {DOC_URL}",
            tr("The NVIDIA driver kept refusing to list the display's present modes. On laptops \
                 with two GPUs, running `vulkaninfo` once after boot has got past it.",)
        ));
    }
    if output.contains("RBXCRASH: OutOfMemory") {
        return Some(format!(
            "{} {DOC_URL}",
            tr("Roblox ran out of graphics memory. NVIDIA's proprietary driver is known to \
                 run out sooner than other drivers do, and lowering the quality level or using \
                 OpenGL ES may help.",)
        ));
    }
    None
}

#[cfg(test)]
mod tests;
