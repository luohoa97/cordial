//! The arm64 guest's `libvulkan.so` (docs/vr/dynarmic-design.md §3.2).
//!
//! Like the phone build it `dlopen`s Vulkan and takes everything through
//! `vkGetInstanceProcAddr`, the one export; every pointer handed back is a stub
//! from the command's generated signature (`tools/vr/gen-guest-vk.py`), over
//! Cordial's own `vkGetInstanceProcAddr`, so surface translation, present mode
//! and capture stay where they are.
//!
//! Plain-data structs cross unchanged (`tests::layout_gate`). Function pointers
//! cannot, the guest's being arm64 code: `VkAllocationCallbacks` is translated
//! (never dropped, as the specification requires it to be honoured), debug and
//! memory-report callbacks in a `pNext` chain are replaced in a host copy (the
//! guest's structs are never written), and `VkDirectDriverLoadingListLUNARG` is
//! refused by name.

use std::collections::HashMap;
use std::ffi::{c_char, c_void, CStr};
use std::sync::{Arc, Mutex, OnceLock};

use cordial_guest::{Fault, Handler, Ret, Runtime, Ty};

#[path = "guest_vk_table.rs"]
#[allow(dead_code)]
mod table;

/// Commands by name: argument types and return.
fn signatures() -> &'static HashMap<&'static str, (&'static [Ty], Ret)> {
    static S: OnceLock<HashMap<&'static str, (&'static [Ty], Ret)>> = OnceLock::new();
    S.get_or_init(|| table::VK.iter().map(|&(n, a, r)| (n, (a, r))).collect())
}

fn callback_sig(pfn: &str) -> Option<(&'static [Ty], Ret)> {
    table::CALLBACKS.iter().find(|(n, _, _)| *n == pfn).map(|&(_, a, r)| (a, r))
}

fn unsupported(thunk: &str, why: String) -> Fault {
    Fault::Unsupported { thunk: thunk.to_owned(), why }
}

/// The guest's `vkGetInstanceProcAddr`, over Cordial's native one.
pub fn get_instance_proc_addr(native: usize) -> Handler {
    let _ = NATIVE_GIPA.set(native);
    proc_addr("vkGetInstanceProcAddr", native)
}

static NATIVE_GIPA: OnceLock<usize> = OnceLock::new();

/// The host function behind a guest `vkGetInstanceProcAddr` stub: Cordial's
/// native getter. This is how `XR_KHR_vulkan_enable2`'s
/// `pfnGetInstanceProcAddr` reaches the runtime (`guest_xr`). Anything else is
/// arm64 code, and `None`.
pub(crate) fn host_gipa_for(rt: &Runtime, guest: u64) -> Option<usize> {
    match rt.stub_name(guest).as_deref() {
        Some("vkGetInstanceProcAddr") => NATIVE_GIPA.get().copied(),
        _ => None,
    }
}

/// `vkGet{Instance,Device}ProcAddr`: the host's answer as a stub. A name the table
/// cannot describe is null too, or the guest would jump to x86 code.
fn proc_addr(which: &'static str, host: usize) -> Handler {
    Box::new(move |c| {
        let name_ptr = c.x(1) as *const c_char;
        if name_ptr.is_null() {
            c.set_x(0, 0);
            return Ok(());
        }
        // SAFETY: the host function is Cordial's or the loader's
        // `PFN_vkVoidFunction (*)(handle, const char*)`, called with the
        // guest's own handle and C string; identity mapping.
        let out =
            unsafe { cordial_guest::invoke(which, host as *const c_void, &[Ty::Ptr, Ty::Ptr], &[c.x(0), c.x(1)]) }?;
        // SAFETY: the guest's NUL-terminated command name.
        let name = unsafe { CStr::from_ptr(name_ptr) }.to_string_lossy();
        let stub = wrap(c.runtime(), &name, out.rax as usize)?;
        c.set_x(0, stub);
        Ok(())
    })
}

/// The guest stub for host function `host` implementing command `name`.
fn wrap(rt: &Arc<Runtime>, name: &str, host: usize) -> Result<u64, Fault> {
    static MADE: Mutex<Option<HashMap<(String, usize), u64>>> = Mutex::new(None);
    static REFUSED: Mutex<Option<std::collections::HashSet<String>>> = Mutex::new(None);
    if host == 0 {
        return Ok(0);
    }
    let key = (name.to_owned(), host);
    if let Some(&s) = MADE.lock().unwrap().get_or_insert_with(HashMap::new).get(&key) {
        return Ok(s);
    }
    let Some((&static_name, &(args, ret))) = signatures().get_key_value(name) else {
        if REFUSED.lock().unwrap().get_or_insert_with(Default::default).insert(name.to_owned()) {
            let why = table::REFUSED.iter().find(|(n, _)| *n == name).map_or("not in the generated table", |(_, w)| w);
            eprintln!("[guest] vulkan: {name}: the host has it, but {why}; answered null");
        }
        return Ok(0);
    };
    let handler = match static_name {
        "vkGetInstanceProcAddr" | "vkGetDeviceProcAddr" => proc_addr(static_name, host),
        _ => command(static_name, host, args, ret),
    };
    let stub = rt.register(static_name, handler);
    MADE.lock().unwrap().get_or_insert_with(HashMap::new).insert(key, stub);
    Ok(stub)
}

/// One command's stub handler: the generic call, with a `pAllocator` or a
/// callback-carrying create info translated first where the command has one,
/// and the handle kinds [`live`] follows tracked around it.
fn command(name: &'static str, host: usize, args: &'static [Ty], ret: Ret) -> Handler {
    let inner = call(name, host, args, ret);
    match live::kind_of(name) {
        Some(k) => live::tracked(name, k, inner),
        None => inner,
    }
}

fn call(name: &'static str, host: usize, args: &'static [Ty], ret: Ret) -> Handler {
    let alloc = table::ALLOCATOR_ARG.iter().find(|(n, _)| *n == name).map(|&(_, i)| i);
    let chain = table::CHAIN_ARGS.iter().find(|(n, _, _, _)| *n == name).map(|&(_, i, _, arr)| (i, arr));
    let xr_image = xr_image_arg(name);
    let noted = xr_image.is_some() || matches!(name, "vkCreateImage" | "vkCreateSwapchainKHR");
    // Beside the call and never instead of it: three of the commands noted here
    // take a `pAllocator`, which used to reach the host untranslated.
    let note = move |c: &cordial_guest::Call| {
        if let Some(at) = xr_image {
            note_xr_image_use(name, c, at);
        }
        if noted {
            note_format(name, c);
        }
    };
    if alloc.is_none() && chain.is_none() {
        return Box::new(move |c| {
            note(c);
            c.host(host as *const c_void, args, ret)
        });
    }
    Box::new(move |c| {
        note(c);
        let mut vals = cordial_guest::collect(c, args);
        let mut keep: Vec<Box<[u64]>> = Vec::new();
        if let Some(i) = alloc {
            vals[i] = allocator(c.runtime(), vals[i])?;
        }
        if let Some((i, arr)) = chain {
            if arr {
                return Err(unsupported(name, "an array of create infos that may carry callbacks".into()));
            }
            // SAFETY: the guest's `const T*` argument, identity-mapped.
            vals[i] = unsafe { translate_chain(c.runtime(), name, vals[i], &mut keep) }?;
        }
        // SAFETY: the host function for `name`, whose SysV signature `args`
        // describes, with the guest's values and host copies that live in
        // `keep` for the length of the call.
        let out = unsafe { cordial_guest::invoke(name, host as *const c_void, args, &vals) }?;
        cordial_guest::write_ret(c, ret, &out);
        drop(keep);
        Ok(())
    })
}

/// Says, once per command and format, which formats the engine creates images in,
/// to show whether it asks for an sRGB encode (design §9.7).
fn note_format(name: &'static str, c: &cordial_guest::Call) {
    static SAID: Mutex<Option<std::collections::HashSet<(&'static str, i32)>>> = Mutex::new(None);
    // Offset of the format in the create info: VkImageCreateInfo 24,
    // VkImageViewCreateInfo and VkSwapchainCreateInfoKHR 36.
    let at = match name {
        "vkCreateImage" => 24,
        "vkCreateImageView" | "vkCreateSwapchainKHR" => 36,
        _ => return,
    };
    let info = c.x(1);
    if info == 0 {
        return;
    }
    // SAFETY: the guest's create info, whose layout the gate checked.
    let f = unsafe { *((info + at) as *const i32) };
    if SAID.lock().unwrap().get_or_insert_with(Default::default).insert((name, f)) {
        eprintln!("[guest] vulkan: {name} format {f} (first of that format)");
    }
}

/// Where a command names an image the engine may write or view, for
/// `note_xr_image_use`: the argument index, or `usize::MAX` for
/// `vkCreateImageView`, whose image is inside its create info.
fn xr_image_arg(name: &str) -> Option<usize> {
    Some(match name {
        "vkCreateImageView" => usize::MAX,
        "vkCmdBlitImage" | "vkCmdResolveImage" | "vkCmdCopyImage" => 3,
        "vkCmdClearColorImage" => 1,
        "vkCmdCopyBufferToImage" => 2,
        _ => return None,
    })
}

/// Says when the engine views or writes an OpenXR swapchain image and in what
/// format: views and copies leave bytes as written, but a blit, resolve or clear
/// into an sRGB image would encode them (`guest_xr::create_swapchain`).
fn note_xr_image_use(name: &'static str, c: &cordial_guest::Call, at: usize) {
    type Said = std::collections::HashSet<(&'static str, i64, i64)>;
    static SAID: Mutex<Option<Said>> = Mutex::new(None);
    let (image, viewed) = if at == usize::MAX {
        let info = c.x(1);
        if info == 0 {
            return;
        }
        // SAFETY: the guest's VkImageViewCreateInfo: image at 24, format at 36.
        unsafe { (*((info + 24) as *const u64), *((info + 36) as *const i32) as i64) }
    } else {
        (c.x(at as u32), -1)
    };
    let Some(made) = crate::guest_xr::swapchain_image_format(image) else {
        return;
    };
    if SAID.lock().unwrap().get_or_insert_with(Default::default).insert((name, made, viewed)) {
        if viewed >= 0 {
            eprintln!(
                "[guest] vulkan: {name} on an OpenXR swapchain image (made as VkFormat {made}): view format {viewed}"
            );
        } else {
            eprintln!("[guest] vulkan: {name} writes an OpenXR swapchain image (made as VkFormat {made})");
        }
    }
}

/// A host-callable entry running guest function `pc` as callback type `pfn`,
/// made once per (function, type).
fn callback_entry(rt: &Arc<Runtime>, pfn: &str, pc: u64) -> Result<u64, Fault> {
    static ENTRIES: Mutex<Option<HashMap<(u64, String), u64>>> = Mutex::new(None);
    if pc == 0 {
        return Ok(0);
    }
    let mut m = ENTRIES.lock().unwrap();
    let m = m.get_or_insert_with(HashMap::new);
    if let Some(&e) = m.get(&(pc, pfn.to_owned())) {
        return Ok(e);
    }
    let (args, ret) = callback_sig(pfn).ok_or_else(|| unsupported(pfn, "no generated signature".into()))?;
    let e =
        cordial_guest::host_entry(rt, pfn, pc, args.to_vec(), ret, None).map_err(|why| unsupported(pfn, why))? as u64;
    m.insert((pc, pfn.to_owned()), e);
    Ok(e)
}

/// A host copy of the guest's `VkAllocationCallbacks`, made once per content and
/// kept, since an object must be destroyed with a compatible allocator.
pub(crate) fn allocator(rt: &Arc<Runtime>, guest: u64) -> Result<u64, Fault> {
    type Copies = HashMap<[u64; 6], Box<[u64; 6]>>;
    static COPIES: Mutex<Option<Copies>> = Mutex::new(None);
    if guest == 0 {
        return Ok(0);
    }
    // SAFETY: the guest's VkAllocationCallbacks: six pointer-sized fields,
    // the same 48 bytes on both sides (the gate checks it).
    let g = unsafe { (guest as *const [u64; 6]).read_unaligned() };
    let mut m = COPIES.lock().unwrap();
    let m = m.get_or_insert_with(HashMap::new);
    if let Some(h) = m.get(&g) {
        return Ok(&**h as *const [u64; 6] as u64);
    }
    let mut h = Box::new(g);
    for &(s, _, off, _, pfn) in table::PFN_MEMBERS.iter().filter(|r| r.0 == "VkAllocationCallbacks") {
        debug_assert_eq!(s, "VkAllocationCallbacks");
        h[off / 8] = callback_entry(rt, pfn, g[off / 8])?;
    }
    let p = &*h as *const [u64; 6] as u64;
    m.insert(g, h);
    Ok(p)
}

fn stype_size(stype: u32) -> Option<(&'static str, usize)> {
    table::STYPE_SIZES
        .binary_search_by_key(&stype, |r| r.0)
        .ok()
        .map(|i| (table::STYPE_SIZES[i].1, table::STYPE_SIZES[i].2))
}

/// A host copy of a create info's `pNext` chain up to the last link holding a
/// callback, or the guest's own pointer.
///
/// # Safety
///
/// `top` is null or a guest `const T*` whose chain is well formed.
pub(crate) unsafe fn translate_chain(
    rt: &Arc<Runtime>,
    cmd: &str,
    top: u64,
    keep: &mut Vec<Box<[u64]>>,
) -> Result<u64, Fault> {
    if top == 0 {
        return Ok(0);
    }
    // SAFETY: a link of the guest's chain, which starts with a
    // 4-byte sType and has pNext at offset 8 in every struct the gate saw.
    let stype = |p: u64| unsafe { (p as *const u32).read() };
    // SAFETY: as above.
    let next = |p: u64| unsafe { ((p + 8) as *const u64).read() };
    let mut nodes = Vec::new();
    let mut p = top;
    while p != 0 {
        if nodes.len() > 1024 {
            return Err(unsupported(cmd, "a pNext chain longer than 1024 links, or a cycle".into()));
        }
        nodes.push(p);
        p = next(p);
    }
    let pfn_of = |st: u32| table::PFN_MEMBERS.iter().filter(move |r| r.1 == Some(st));
    for &n in &nodes {
        if let Some((s, _)) = table::PFN_VIA_MEMBER.iter().find(|r| r.1 == Some(stype(n))) {
            return Err(unsupported(
                cmd,
                format!(
                    "{s} in the pNext chain hands the loader a function to call, \
                                                  and there is no guest driver to load"
                ),
            ));
        }
    }
    let Some(last) = nodes.iter().rposition(|&n| pfn_of(stype(n)).next().is_some()) else {
        return Ok(top);
    };
    let mut copies: Vec<Box<[u64]>> = Vec::with_capacity(last + 1);
    for &n in &nodes[..=last] {
        let (_, size) = stype_size(stype(n)).ok_or_else(|| {
            unsupported(cmd, format!("sType {} in a chain that carries a callback has no known size", stype(n)))
        })?;
        let mut b = vec![0u64; size.div_ceil(8)].into_boxed_slice();
        // SAFETY: `size` bytes of the guest's struct, whose layout is the
        // host's (the gate), into a buffer at least as large.
        unsafe { std::ptr::copy_nonoverlapping(n as *const u8, b.as_mut_ptr().cast::<u8>(), size) };
        for &(_, _, off, _, pfn) in pfn_of(stype(n)) {
            b[off / 8] = callback_entry(rt, pfn, b[off / 8])?;
        }
        copies.push(b);
    }
    for i in 0..last {
        copies[i][1] = copies[i + 1].as_ptr() as u64;
    }
    let head = copies[0].as_ptr() as u64;
    keep.extend(copies);
    Ok(head)
}

/// Why the layout gates cannot run here (no `clang`, or no cross target, as in
/// the Flatpak SDK), so they skip. Asked with an empty file, so a probe that does
/// not compile still fails.
#[cfg(test)]
pub(crate) fn layout_gate_cannot_compile() -> Option<String> {
    for target in ["aarch64-linux-android26", "x86_64-linux-gnu", "i686-linux-gnu"] {
        let out = match std::process::Command::new("clang")
            .args([
                &format!("--target={target}"),
                "-ffreestanding",
                "-nostdlibinc",
                "-x",
                "c",
                "-c",
                "/dev/null",
                "-o",
                "/dev/null",
            ])
            .output()
        {
            Ok(out) => out,
            Err(e) => return Some(format!("cannot run clang: {e}")),
        };
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Some(format!("clang cannot compile for {target}: {}", err.lines().next().unwrap_or("").trim()));
        }
    }
    None
}

#[cfg(test)]
mod tests;

/// The image views and swapchains the engine holds, so a second destroy of one is
/// not handed to the driver. Rejoining a game makes the engine destroy every
/// OpenXR image view twice, and NVIDIA's driver faults on the second
/// (docs/vr/play-button.md). A destroy returns nothing, so dropping it changes
/// nothing the engine can see; a handle never seen created is still forwarded.
/// `CORDIAL_NO_VK_LIVE=1` is the control.
mod live {
    use super::*;

    #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
    pub(super) enum Kind {
        ImageView,
        Swapchain,
    }

    pub(super) fn kind_of(name: &str) -> Option<(Kind, bool)> {
        if std::env::var_os("CORDIAL_NO_VK_LIVE").is_some_and(|v| !v.is_empty() && v != "0") {
            return None;
        }
        Some(match name {
            "vkCreateImageView" => (Kind::ImageView, true),
            "vkDestroyImageView" => (Kind::ImageView, false),
            "vkCreateSwapchainKHR" => (Kind::Swapchain, true),
            "vkDestroySwapchainKHR" => (Kind::Swapchain, false),
            _ => return None,
        })
    }

    #[derive(Default)]
    struct Book {
        live: std::collections::HashSet<(Kind, u64)>,
        /// Handles destroyed and not since made again, so a repeat can be
        /// told from a handle this layer never saw.
        dead: std::collections::HashSet<(Kind, u64)>,
        dropped: u64,
    }

    static BOOK: Mutex<Option<Book>> = Mutex::new(None);

    pub(super) fn tracked(name: &'static str, (kind, create): (Kind, bool), inner: Handler) -> Handler {
        if create {
            // vkCreate*(device, pCreateInfo, pAllocator, pHandle)
            return Box::new(move |c| {
                let out = c.x(3);
                inner(c)?;
                if c.x(0) as i32 == 0 && out != 0 {
                    // SAFETY: the guest's output handle, which the driver
                    // has just written on success; identity mapping.
                    let h = unsafe { (out as *const u64).read() };
                    let mut g = BOOK.lock().unwrap();
                    let b = g.get_or_insert_with(Book::default);
                    b.dead.remove(&(kind, h));
                    b.live.insert((kind, h));
                }
                Ok(())
            });
        }
        // vkDestroy*(device, handle, pAllocator)
        Box::new(move |c| {
            let h = c.x(1);
            if h != 0 {
                let mut g = BOOK.lock().unwrap();
                let b = g.get_or_insert_with(Book::default);
                if !b.live.remove(&(kind, h)) && b.dead.contains(&(kind, h)) {
                    b.dropped += 1;
                    let n = b.dropped;
                    drop(g);
                    if n <= 64 || n.is_power_of_two() {
                        eprintln!(
                            "[guest] vulkan: {name} of {h:#x}, already destroyed; not passed to the driver \
                                   ({n} so far)"
                        );
                    }
                    return Ok(());
                }
                // Bounded: a driver reuses freed addresses, and a create
                // takes its handle back out, so this stays small in practice.
                if b.dead.len() >= 1 << 16 {
                    b.dead.clear();
                }
                b.dead.insert((kind, h));
            }
            inner(c)
        })
    }
}
