//! Ask the Vulkan loader what GPUs it can actually drive.
//!
//! A loader and a manifest on disk do not mean a driver works, and the engine
//! then falls back to GLES without a word. Listing physical devices shows it,
//! llvmpipe included.
//!
//! It runs in a child process ([`probe`] runs `--vulkan-probe` on this binary
//! with a deadline), because enumerating loads every installed driver into the
//! caller, and one that faults or hangs would take the launcher with it.
//!
//! The FFI is hand-written through a `dlopen`ed loader, so nothing links against
//! Vulkan. `VkPhysicalDeviceProperties` is read as an opaque 8-aligned block, at
//! offsets the specification fixes.

use std::ffi::{c_char, c_void, CString};
use std::io::Read;
use std::time::{Duration, Instant};

/// `VkPhysicalDeviceType`, the four the specification names besides "other".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Other,
    Integrated,
    Discrete,
    Virtual,
    /// A software renderer: llvmpipe, SwiftShader, lavapipe. Vulkan works and
    /// the GPU is not being used.
    Cpu,
}

impl Kind {
    fn from_raw(raw: u32) -> Kind {
        match raw {
            1 => Kind::Integrated,
            2 => Kind::Discrete,
            3 => Kind::Virtual,
            4 => Kind::Cpu,
            _ => Kind::Other,
        }
    }

    fn word(self) -> &'static str {
        match self {
            Kind::Other => "other",
            Kind::Integrated => "integrated",
            Kind::Discrete => "discrete",
            Kind::Virtual => "virtual",
            Kind::Cpu => "cpu",
        }
    }

    fn from_word(word: &str) -> Kind {
        [Kind::Integrated, Kind::Discrete, Kind::Virtual, Kind::Cpu]
            .into_iter()
            .find(|k| k.word() == word)
            .unwrap_or(Kind::Other)
    }
}

/// One physical device, as Vulkan describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    pub vendor_id: u32,
    pub device_id: u32,
    pub kind: Kind,
    pub name: String,
    /// `VkPhysicalDeviceDriverProperties::driverName`, when the driver
    /// answers it (Vulkan 1.2 or `VK_KHR_driver_properties`). `None` is "the
    /// driver did not say", not "unknown driver".
    pub driver_name: Option<String>,
    pub driver_info: Option<String>,
    /// The raw `driverVersion`, which each vendor packs its own way; use
    /// [`Device::driver_version_text`].
    pub driver_version: u32,
    pub api_version: u32,
    /// `0000:01:00.0`, from `VK_EXT_pci_bus_info`. `None` for a device with no
    /// PCI address (a software one) or a driver without the extension.
    pub pci: Option<String>,
}

impl Device {
    /// The vendor by name, from the PCI ids the specification says
    /// `vendorID` carries. Anything unlisted is its hex id rather than a guess.
    pub fn vendor_name(&self) -> String {
        match self.vendor_id {
            0x10de => "NVIDIA".into(),
            0x1002 | 0x1022 => "AMD".into(),
            0x8086 => "Intel".into(),
            0x13b5 => "ARM".into(),
            0x5143 => "Qualcomm".into(),
            0x106b => "Apple".into(),
            // The Khronos-assigned ids `VkVendorId` reserves for drivers that
            // are not a PCI vendor's: Mesa's software rasterisers and friends.
            0x10001 => "Vivante".into(),
            0x10002 => "VeriSilicon".into(),
            0x10003 => "Kazan".into(),
            0x10004 => "Codeplay".into(),
            0x10005 => "Mesa".into(),
            other => format!("vendor {other:#06x}"),
        }
    }

    /// The driver version in the way its driver writes it. NVIDIA's own packs
    /// 10.8.8.6 bits (the number its installer prints). Every other one here
    /// uses Vulkan's 7.10.12 encoding, Mesa included, so Mesa's drivers for an
    /// NVIDIA card (NVK, or Venus in a virtual machine) are told apart by
    /// name. A driver that gave no name is taken to be NVIDIA's.
    pub fn driver_version_text(&self) -> String {
        let v = self.driver_version;
        let nvidias_own = self.driver_name.as_deref().is_none_or(|name| name == "NVIDIA");
        if self.vendor_id == 0x10de && nvidias_own {
            crate::nvidia::DriverVersion::from_packed(v).text()
        } else {
            format!("{}.{}.{}", v >> 22, (v >> 12) & 0x3ff, v & 0xfff)
        }
    }

    /// `1.3.296`-style text for `apiVersion`.
    pub fn api_version_text(&self) -> String {
        format!("{}.{}.{}", (self.api_version >> 22) & 0x7f, (self.api_version >> 12) & 0x3ff, self.api_version & 0xfff)
    }

    /// One line, for the doctor: `NVIDIA GeForce RTX 4060, NVIDIA 555.58.02`.
    pub fn summary(&self) -> String {
        let driver = match &self.driver_name {
            Some(name) => format!("{name} {}", self.driver_version_text()),
            None => format!("driver {}", self.driver_version_text()),
        };
        format!("{} ({}), {driver}, Vulkan {}", self.name, self.vendor_name(), self.api_version_text())
    }
}

/// Why no device list came back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// `libvulkan.so.1` could not be loaded.
    NoLoader,
    /// The loader is there and `vkCreateInstance` failed. `-9` is
    /// `VK_ERROR_INCOMPATIBLE_DRIVER`: the loader found no working driver.
    Instance(i32),
    /// The loader created an instance and listed no device.
    NoDevices,
    /// The probe process did not answer in time.
    TimedOut,
    /// The probe process died, or could not be started. Carries what it said.
    Crashed(String),
}

/// Whether Cordial should ask Mesa RADV to emulate ETC2/EAC on the GPU with
/// `vk_require_etc2=true`. Desktop AMD GPUs lack ETC2 in hardware, which
/// otherwise puts `etc_emulation` on CPU decoding; other drivers ignore the
/// variable.
///
/// No if the user set `vk_require_etc2` to anything, or set
/// `CORDIAL_NO_GPU_ETC2`, `CORDIAL_NO_ETC_EMULATION` or
/// `CORDIAL_FORCE_ETC_EMULATION` to something other than `0`, so that each
/// control keeps working. `CORDIAL_FORCE_ETC_BC` counts too unless
/// `CORDIAL_NO_ETC_BC` overrides it: only `etc_emulation` makes BC, and it has
/// nothing to do once the driver reports ETC2.
pub fn should_enable_radv_gpu_etc2(
    vk_require_etc2: Option<&str>,
    no_gpu_etc2: Option<&str>,
    no_etc_emu: Option<&str>,
    force_etc_emu: Option<&str>,
    force_etc_bc: Option<&str>,
    no_etc_bc: Option<&str>,
) -> bool {
    let active = |v: Option<&str>| v.is_some_and(|s| !s.trim().is_empty() && s.trim() != "0");
    vk_require_etc2.is_none_or(|s| s.trim().is_empty())
        && !active(no_gpu_etc2)
        && !active(no_etc_emu)
        && !active(force_etc_emu)
        && (!active(force_etc_bc) || active(no_etc_bc))
}

/// Read the process environment once to decide [`should_enable_radv_gpu_etc2`].
pub fn radv_gpu_etc2_wanted() -> bool {
    let get = |name: &str| std::env::var(name).ok();
    should_enable_radv_gpu_etc2(
        get("vk_require_etc2").as_deref(),
        get("CORDIAL_NO_GPU_ETC2").as_deref(),
        get("CORDIAL_NO_ETC_EMULATION").as_deref(),
        get("CORDIAL_FORCE_ETC_EMULATION").as_deref(),
        get("CORDIAL_FORCE_ETC_BC").as_deref(),
        get("CORDIAL_NO_ETC_BC").as_deref(),
    )
}

// ---------------------------------------------------------------------------
// The probe itself. Runs in the child.

type VkInstance = *mut c_void;
type VkPhysicalDevice = *mut c_void;
type VkResult = i32;
pub type PfnVoid = Option<unsafe extern "C" fn()>;

#[repr(C)]
struct ApplicationInfo {
    s_type: u32,
    p_next: *const c_void,
    application_name: *const c_char,
    application_version: u32,
    engine_name: *const c_char,
    engine_version: u32,
    api_version: u32,
}

#[repr(C)]
struct InstanceCreateInfo {
    s_type: u32,
    p_next: *const c_void,
    flags: u32,
    application_info: *const ApplicationInfo,
    enabled_layer_count: u32,
    enabled_layer_names: *const *const c_char,
    enabled_extension_count: u32,
    enabled_extension_names: *const *const c_char,
}

/// `VkPhysicalDeviceProperties` is 824 bytes on every 64-bit target and has
/// `u64` members, so 8-aligned. Read by offset; see the module comment.
#[repr(C)]
struct Properties {
    raw: [u64; 103],
}

#[repr(C)]
struct Properties2 {
    s_type: u32,
    p_next: *mut c_void,
    properties: Properties,
}

#[repr(C)]
struct DriverProperties {
    s_type: u32,
    p_next: *mut c_void,
    driver_id: u32,
    driver_name: [c_char; 256],
    driver_info: [c_char; 256],
    conformance: [u8; 4],
}

#[repr(C)]
struct PciBusInfo {
    s_type: u32,
    p_next: *mut c_void,
    domain: u32,
    bus: u32,
    device: u32,
    function: u32,
}

const STRUCTURE_TYPE_APPLICATION_INFO: u32 = 0;
const STRUCTURE_TYPE_INSTANCE_CREATE_INFO: u32 = 1;
const STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2: u32 = 1_000_059_001;
const STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES: u32 = 1_000_196_000;
const STRUCTURE_TYPE_PHYSICAL_DEVICE_PCI_BUS_INFO_PROPERTIES: u32 = 1_000_212_000;
/// `VK_MAKE_API_VERSION(0, 1, 1, 0)`: the version that made
/// `vkGetPhysicalDeviceProperties2` core.
const API_1_1: u32 = (1 << 22) | (1 << 12);

fn text_of(buf: &[c_char]) -> Option<String> {
    // Ends at the buffer if a driver leaves out the NUL, rather than reading on.
    let bytes: Vec<u8> = buf.iter().map(|&c| c as u8).take_while(|&b| b != 0).collect();
    let s = String::from_utf8_lossy(&bytes).trim().to_string();
    (!s.is_empty()).then_some(s)
}

/// Create an instance and list the devices, in this process.
///
/// Public only for the `--vulkan-probe` mode of the shell binary; everything
/// else should call [`probe`], which does not risk the caller on a bad driver.
pub fn enumerate_here() -> Result<Vec<Device>, Failure> {
    let name = CString::new("libvulkan.so.1").expect("no NUL in a literal");
    // SAFETY: `name` is NUL-terminated and outlives the call. The handle is
    // deliberately never closed: the child exits straight afterwards, and
    // `dlclose` on a Vulkan loader with drivers loaded is a known way to fault.
    let lib = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    if lib.is_null() {
        return Err(Failure::NoLoader);
    }
    let sym = |lib: *mut c_void, name: &str| -> *mut c_void {
        let c = CString::new(name).expect("no NUL in a literal");
        // SAFETY: `lib` is a live handle and `c` is NUL-terminated.
        unsafe { libc::dlsym(lib, c.as_ptr()) }
    };
    let get_proc = sym(lib, "vkGetInstanceProcAddr");
    if get_proc.is_null() {
        return Err(Failure::NoLoader);
    }
    // SAFETY: `vkGetInstanceProcAddr` has exactly this signature.
    let get_proc: unsafe extern "C" fn(VkInstance, *const c_char) -> PfnVoid = unsafe { std::mem::transmute(get_proc) };
    let load = |instance: VkInstance, name: &str| -> PfnVoid {
        let c = CString::new(name).expect("no NUL in a literal");
        // SAFETY: `c` is NUL-terminated; a null instance is valid for the
        // three global commands, and a real one for the rest.
        unsafe { get_proc(instance, c.as_ptr()) }
    };

    let app_name = c"cordial doctor";
    let app = ApplicationInfo {
        s_type: STRUCTURE_TYPE_APPLICATION_INFO,
        p_next: std::ptr::null(),
        application_name: app_name.as_ptr(),
        application_version: 1,
        engine_name: std::ptr::null(),
        engine_version: 0,
        api_version: API_1_1,
    };
    let info = InstanceCreateInfo {
        s_type: STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
        p_next: std::ptr::null(),
        flags: 0,
        application_info: &app,
        enabled_layer_count: 0,
        enabled_layer_names: std::ptr::null(),
        enabled_extension_count: 0,
        enabled_extension_names: std::ptr::null(),
    };
    let Some(create) = load(std::ptr::null_mut(), "vkCreateInstance") else {
        return Err(Failure::NoLoader);
    };
    // SAFETY: `vkCreateInstance` has this signature; `info` and `app` live
    // through the call; the out-pointer is a valid local.
    let create: unsafe extern "C" fn(*const InstanceCreateInfo, *const c_void, *mut VkInstance) -> VkResult =
        unsafe { std::mem::transmute(create) };
    let mut instance: VkInstance = std::ptr::null_mut();
    // SAFETY: as above.
    let made = unsafe { create(&info, std::ptr::null(), &mut instance) };
    if made != 0 || instance.is_null() {
        return Err(Failure::Instance(made));
    }

    let result = list_devices(instance, &load);

    if let Some(destroy) = load(instance, "vkDestroyInstance") {
        // SAFETY: `vkDestroyInstance(instance, allocator)`; `instance` is the
        // one created above and is not used again.
        let destroy: unsafe extern "C" fn(VkInstance, *const c_void) = unsafe { std::mem::transmute(destroy) };
        // SAFETY: as above; a null allocator is the specified default.
        unsafe { destroy(instance, std::ptr::null()) };
    }
    result
}

fn list_devices(instance: VkInstance, load: &dyn Fn(VkInstance, &str) -> PfnVoid) -> Result<Vec<Device>, Failure> {
    let Some(enumerate) = load(instance, "vkEnumeratePhysicalDevices") else {
        return Err(Failure::NoLoader);
    };
    // SAFETY: the documented signature of `vkEnumeratePhysicalDevices`.
    let enumerate: unsafe extern "C" fn(VkInstance, *mut u32, *mut VkPhysicalDevice) -> VkResult =
        unsafe { std::mem::transmute(enumerate) };
    let mut count = 0u32;
    // SAFETY: a null device array with a count out-parameter is the
    // specified way to ask how many there are.
    let r = unsafe { enumerate(instance, &mut count, std::ptr::null_mut()) };
    if r != 0 {
        return Err(Failure::Instance(r));
    }
    if count == 0 {
        return Err(Failure::NoDevices);
    }
    let mut devices: Vec<VkPhysicalDevice> = vec![std::ptr::null_mut(); count as usize];
    // SAFETY: `devices` holds `count` slots, which is what `count` says.
    let r = unsafe { enumerate(instance, &mut count, devices.as_mut_ptr()) };
    // VK_INCOMPLETE (5) is a list that grew between the two calls; what fit
    // is still real devices.
    if r != 0 && r != 5 {
        return Err(Failure::Instance(r));
    }
    devices.truncate(count as usize);

    let props2 = load(instance, "vkGetPhysicalDeviceProperties2");
    let props1 = load(instance, "vkGetPhysicalDeviceProperties");
    // SAFETY: `devices` came from the enumeration above, and the two commands are
    // this instance's own or null.
    let out: Vec<Device> = devices.into_iter().filter_map(|d| unsafe { describe(d, props2, props1) }).collect();
    if out.is_empty() {
        return Err(Failure::NoDevices);
    }
    Ok(out)
}

/// What one physical device says it is, through whichever properties command
/// resolved. Also how `cordial-run` finds the chosen card among the engine's own.
///
/// # Safety
///
/// `device` is a live `VkPhysicalDevice`, and `props2` and `props1` are each null
/// or that instance's `vkGetPhysicalDeviceProperties2` and
/// `vkGetPhysicalDeviceProperties`.
pub unsafe fn describe(device: *mut c_void, props2: PfnVoid, props1: PfnVoid) -> Option<Device> {
    // All ones until a driver writes it, which one without the extension never
    // does: unknown structures in a `pNext` chain are skipped.
    let mut pci = PciBusInfo {
        s_type: STRUCTURE_TYPE_PHYSICAL_DEVICE_PCI_BUS_INFO_PROPERTIES,
        p_next: std::ptr::null_mut(),
        domain: u32::MAX,
        bus: u32::MAX,
        device: u32::MAX,
        function: u32::MAX,
    };
    let mut driver = DriverProperties {
        s_type: STRUCTURE_TYPE_PHYSICAL_DEVICE_DRIVER_PROPERTIES,
        p_next: (&mut pci as *mut PciBusInfo).cast(),
        driver_id: 0,
        driver_name: [0; 256],
        driver_info: [0; 256],
        conformance: [0; 4],
    };
    let mut props = Properties2 {
        s_type: STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,
        p_next: (&mut driver as *mut DriverProperties).cast(),
        properties: Properties { raw: [0; 103] },
    };
    if let Some(f) = props2 {
        // SAFETY: the documented signature; `props` is a full-sized,
        // correctly typed out-structure whose `pNext` chain is `driver`.
        let f: unsafe extern "C" fn(VkPhysicalDevice, *mut Properties2) = unsafe { std::mem::transmute(f) };
        // SAFETY: `device` came from the enumeration above and `props` is
        // valid for the call.
        unsafe { f(device, &mut props) };
    } else {
        let f = props1?;
        // SAFETY: as above, for the Vulkan 1.0 command.
        let f: unsafe extern "C" fn(VkPhysicalDevice, *mut Properties) = unsafe { std::mem::transmute(f) };
        // SAFETY: as above.
        unsafe { f(device, &mut props.properties) };
    }
    let bytes: Vec<u8> = props.properties.raw.iter().flat_map(|w| w.to_ne_bytes()).collect();
    let word = |at: usize| u32::from_ne_bytes(bytes[at..at + 4].try_into().expect("four bytes"));
    // Offsets from `VkPhysicalDeviceProperties`: apiVersion, driverVersion,
    // vendorID, deviceID, deviceType, then deviceName[256].
    let name_bytes = &bytes[20..20 + 256];
    let name = name_bytes.split(|&b| b == 0).next().map(|b| String::from_utf8_lossy(b).trim().to_string());
    let answered_driver = props2.is_some() && driver.driver_name[0] != 0;
    let address = (props2.is_some() && pci.domain != u32::MAX)
        .then(|| format!("{:04x}:{:02x}:{:02x}.{}", pci.domain, pci.bus, pci.device, pci.function));
    Some(Device {
        api_version: word(0),
        driver_version: word(4),
        vendor_id: word(8),
        device_id: word(12),
        kind: Kind::from_raw(word(16)),
        name: name.filter(|n| !n.is_empty()).unwrap_or_else(|| "unnamed device".into()),
        driver_name: answered_driver.then(|| text_of(&driver.driver_name)).flatten(),
        driver_info: answered_driver.then(|| text_of(&driver.driver_info)).flatten(),
        pci: address,
    })
}

// ---------------------------------------------------------------------------
// The wire between the child and the caller: one tab-separated line per device.

/// What the child prints for one device. Tabs and newlines in a driver's own
/// strings are replaced, so a device is always exactly one line.
pub fn to_line(d: &Device) -> String {
    let clean = |s: &str| s.replace(['\t', '\n', '\r'], " ");
    format!(
        "device\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
        d.vendor_id,
        d.device_id,
        d.kind.word(),
        d.api_version,
        d.driver_version,
        clean(&d.name),
        clean(d.driver_name.as_deref().unwrap_or("")),
        clean(d.driver_info.as_deref().unwrap_or("")),
        clean(d.pci.as_deref().unwrap_or("")),
    )
}

pub fn from_line(line: &str) -> Option<Device> {
    let mut f = line.split('\t');
    if f.next()? != "device" {
        return None;
    }
    let mut num = || f.next()?.parse::<u32>().ok();
    let vendor_id = num()?;
    let device_id = num()?;
    let kind = Kind::from_word(f.next()?);
    let mut num = || f.next()?.parse::<u32>().ok();
    let api_version = num()?;
    let driver_version = num()?;
    let name = f.next()?.to_string();
    let some = |s: Option<&str>| s.map(str::to_string).filter(|s| !s.is_empty());
    let driver_name = some(f.next());
    let driver_info = some(f.next());
    let pci = some(f.next());
    Some(Device { vendor_id, device_id, kind, name, driver_name, driver_info, driver_version, api_version, pci })
}

/// The whole of `--vulkan-probe`: print one line per device, or one `failure`
/// line. Returns the exit status.
pub fn run_probe_mode() -> u8 {
    match enumerate_here() {
        Ok(devices) => {
            for d in &devices {
                println!("{}", to_line(d));
            }
            0
        }
        Err(Failure::NoLoader) => {
            println!("failure\tno-loader");
            0
        }
        Err(Failure::Instance(code)) => {
            println!("failure\tinstance\t{code}");
            0
        }
        Err(Failure::NoDevices) => {
            println!("failure\tno-devices");
            0
        }
        Err(other) => {
            println!("failure\tother\t{other:?}");
            0
        }
    }
}

/// Parse what the child printed.
pub fn parse_output(text: &str) -> Result<Vec<Device>, Failure> {
    let mut devices = Vec::new();
    for line in text.lines() {
        if let Some(d) = from_line(line) {
            devices.push(d);
            continue;
        }
        if let Some(rest) = line.strip_prefix("failure\t") {
            let mut parts = rest.split('\t');
            return Err(match parts.next() {
                Some("no-loader") => Failure::NoLoader,
                Some("no-devices") => Failure::NoDevices,
                Some("instance") => Failure::Instance(parts.next().and_then(|c| c.parse().ok()).unwrap_or(-1)),
                _ => Failure::Crashed(rest.to_string()),
            });
        }
    }
    if devices.is_empty() {
        Err(Failure::Crashed("the probe printed nothing".into()))
    } else {
        Ok(devices)
    }
}

/// Run the probe in a child of this binary, giving up after `limit`.
pub fn probe(limit: Duration) -> Result<Vec<Device>, Failure> {
    let exe = std::env::current_exe().map_err(|e| Failure::Crashed(format!("cannot find this program: {e}")))?;
    probe_with(&exe, limit)
}

/// [`probe`] against an explicit program, so the timeout and crash paths are
/// testable with something that misbehaves on purpose.
pub fn probe_with(exe: &std::path::Path, limit: Duration) -> Result<Vec<Device>, Failure> {
    let mut child = std::process::Command::new(exe)
        .arg("--vulkan-probe")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        // A driver's own complaints go to stderr and are not the answer.
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| Failure::Crashed(format!("could not start the probe: {e}")))?;
    let mut stdout = child.stdout.take().expect("stdout was piped");
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stdout.read_to_string(&mut text);
        text
    });
    let deadline = Instant::now() + limit;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                // Our own child, by handle: nothing else is touched.
                let _ = child.kill();
                let _ = child.wait();
                return Err(Failure::TimedOut);
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return Err(Failure::Crashed(format!("could not wait for the probe: {e}"))),
        }
    };
    let text = reader.join().unwrap_or_default();
    if !status.success() {
        return Err(Failure::Crashed(format!("the probe ended with {status}")));
    }
    parse_output(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn driver_text_stops_at_the_nul_or_at_the_buffer() {
        let text = |s: &[u8]| text_of(&s.iter().map(|&b| b as c_char).collect::<Vec<_>>());
        assert_eq!(text(b" RADV \0junk").as_deref(), Some("RADV"));
        assert_eq!(text(b"\0junk"), None);
        // No NUL at all, which `CStr::from_ptr` would have read past.
        assert_eq!(text(b"RADV").as_deref(), Some("RADV"));
    }

    fn nvidia() -> Device {
        Device {
            vendor_id: 0x10de,
            device_id: 0x2882,
            kind: Kind::Discrete,
            name: "NVIDIA GeForce RTX 4060".into(),
            driver_name: Some("NVIDIA".into()),
            driver_info: Some("555.58.02".into()),
            // 555.58.02 packed the way NVIDIA packs it.
            driver_version: (555 << 22) | (58 << 14) | (2 << 6),
            api_version: (1 << 22) | (3 << 12) | 277,
            pci: Some("0000:01:00.0".into()),
        }
    }

    #[test]
    fn a_device_survives_the_line_it_is_sent_as() {
        let d = nvidia();
        assert_eq!(from_line(&to_line(&d)), Some(d));
        let bare = Device { driver_name: None, driver_info: None, pci: None, ..nvidia() };
        assert_eq!(from_line(&to_line(&bare)), Some(bare));
    }

    #[test]
    fn a_driver_string_cannot_split_a_device_across_lines() {
        let d = Device { name: "odd\tname\nwith breaks".into(), ..nvidia() };
        let line = to_line(&d);
        assert_eq!(line.lines().count(), 1);
        assert_eq!(from_line(&line).unwrap().name, "odd name with breaks");
    }

    #[test]
    fn nvidia_and_mesa_pack_their_driver_versions_differently() {
        assert_eq!(nvidia().driver_version_text(), "555.58.02");
        let no_patch = Device { driver_version: (550 << 22) | (120 << 14), ..nvidia() };
        assert_eq!(no_patch.driver_version_text(), "550.120");
        let mesa = Device { vendor_id: 0x1002, driver_version: (25 << 22) | (1 << 12) | 3, ..nvidia() };
        assert_eq!(mesa.driver_version_text(), "25.1.3");
        let nvk = Device { driver_name: Some("NVK".into()), driver_version: mesa.driver_version, ..nvidia() };
        assert_eq!(nvk.driver_version_text(), "25.1.3");
        assert_eq!(Device { driver_name: None, ..nvidia() }.driver_version_text(), "555.58.02");
        assert_eq!(nvidia().api_version_text(), "1.3.277");
    }

    #[test]
    fn a_vendor_with_no_name_here_is_shown_as_its_id() {
        let d = Device { vendor_id: 0xabcd, ..nvidia() };
        assert_eq!(d.vendor_name(), "vendor 0xabcd");
    }

    #[test]
    fn a_probe_that_reports_failure_is_a_failure_not_an_empty_list() {
        assert_eq!(parse_output("failure\tno-loader\n"), Err(Failure::NoLoader));
        assert_eq!(parse_output("failure\tinstance\t-9\n"), Err(Failure::Instance(-9)));
        assert_eq!(parse_output("failure\tno-devices\n"), Err(Failure::NoDevices));
        assert!(matches!(parse_output(""), Err(Failure::Crashed(_))));
        let ok = parse_output(&format!("{}\n", to_line(&nvidia()))).unwrap();
        assert_eq!(ok.len(), 1);
    }

    /// `probe_with` on a script just written. A parallel test's fork can hold
    /// the script's write descriptor for a moment, so exec fails with ETXTBSY:
    /// retry that error only.
    fn probe_fresh_script(script: &std::path::Path, deadline: Duration) -> Result<Vec<Device>, Failure> {
        let _spawning = crate::spawning();
        for _ in 0..50 {
            match probe_with(script, deadline) {
                Err(Failure::Crashed(why)) if why.contains("Text file busy") => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                other => return other,
            }
        }
        probe_with(script, deadline)
    }

    /// A child that hangs is killed and reported, not waited for.
    #[test]
    fn a_probe_that_hangs_times_out() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("hang.sh");
        std::fs::write(&script, "#!/bin/sh\nexec sleep 30\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let started = Instant::now();
        assert_eq!(probe_fresh_script(&script, Duration::from_millis(300)), Err(Failure::TimedOut));
        assert!(started.elapsed() < Duration::from_secs(5), "the hung child was waited for");
    }

    /// A child that dies is an answer, and the launcher is still here to give it.
    #[test]
    fn a_probe_that_crashes_is_reported_as_a_crash() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("crash.sh");
        std::fs::write(&script, "#!/bin/sh\nkill -SEGV $$\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(matches!(probe_fresh_script(&script, Duration::from_secs(5)), Err(Failure::Crashed(_))));
    }

    #[test]
    fn the_device_types_are_the_ones_the_specification_numbers() {
        assert_eq!(Kind::from_raw(1), Kind::Integrated);
        assert_eq!(Kind::from_raw(2), Kind::Discrete);
        assert_eq!(Kind::from_raw(3), Kind::Virtual);
        assert_eq!(Kind::from_raw(4), Kind::Cpu);
        assert_eq!(Kind::from_raw(0), Kind::Other);
        assert_eq!(std::mem::size_of::<Properties>(), 824);
    }

    #[test]
    fn radv_gpu_etc2_respects_user_and_test_switches() {
        assert!(should_enable_radv_gpu_etc2(None, None, None, None, None, None));
        assert!(should_enable_radv_gpu_etc2(Some(""), Some("0"), Some("0"), Some("0"), None, None));
        assert!(!should_enable_radv_gpu_etc2(Some("false"), None, None, None, None, None));
        assert!(!should_enable_radv_gpu_etc2(None, Some("1"), None, None, None, None));
        assert!(!should_enable_radv_gpu_etc2(None, None, Some("1"), None, None, None));
        assert!(!should_enable_radv_gpu_etc2(None, None, None, Some("1"), None, None));
        // BC is Cordial's own conversion, so asking for it turns the driver's off.
        assert!(!should_enable_radv_gpu_etc2(None, None, None, None, Some("1"), None));
        assert!(should_enable_radv_gpu_etc2(None, None, None, None, Some("0"), None));
        assert!(should_enable_radv_gpu_etc2(None, None, None, None, Some("1"), Some("1")));
    }
}
