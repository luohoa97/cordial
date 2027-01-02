//! What log reports say about a guest that stopped (ADR-101). The full description,
//! with addresses and registers, goes to stderr, which they leave out.

use std::ops::Range;
use std::sync::OnceLock;

use crate::jit::{last_fault_context, Fault, Runtime};

static LIBRARY: OnceLock<Range<u64>> = OnceLock::new();

/// Say where `libroblox.so` is, for [`stopped`] to give addresses as offsets into it.
pub fn set_library(at: Range<u64>) {
    let _ = LIBRARY.set(at);
}

/// Log under `xr` that the guest stopped with `fault` in `what`. `log_report.rs` in
/// cordial-shell looks for the beginning, and takes the title up to `, in `.
pub fn stopped(rt: &Runtime, what: &str, fault: &Fault) {
    let name = |at| place(at, LIBRARY.get(), |stub| rt.stub_name(stub));
    let mut places = Vec::new();
    for c in last_fault_context() {
        places.extend([c.pc, c.lr].into_iter().chain(c.frames).map(name));
    }
    places.dedup();
    let called = if places.len() > 1 { format!("; called from {}", places[1..].join(", ")) } else { String::new() };
    let at = places.first().map_or("an unknown place", String::as_str);
    tracing::error!(target: "xr", "VR guest stopped: {} at {at}, in {what}{called}", kind(fault));
}

/// `at` without the address itself, which says nothing in another process.
fn place(at: u64, library: Option<&Range<u64>>, stub: impl Fn(u64) -> Option<String>) -> String {
    match library.filter(|l| l.contains(&at)) {
        Some(library) => format!("libroblox.so+{:#x}", at - library.start),
        None => stub(at & !15).map_or("?".into(), |name| format!("stub {name}")),
    }
}

/// The kind of fault, and the function it was in. Not its `why` or `what`, which can
/// hold anything.
fn kind(fault: &Fault) -> String {
    match fault {
        Fault::Exception { kind, .. } => format!("{kind:?}"),
        Fault::InterpreterFallback { .. } => "unknown instruction".into(),
        Fault::Syscall { .. } => "system call".into(),
        Fault::UnknownSvc { .. } => "unknown stub".into(),
        Fault::Unsupported { thunk, .. } => format!("unsupported {thunk}"),
        Fault::HostException { function, .. } => format!("C++ exception from {function}"),
        Fault::Exit { function, status } => format!("{function} with status {status}"),
        Fault::ThreadExit { .. } => "thread exit".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_place_is_an_offset_or_a_stub_and_never_an_address() {
        let library = 0x7f00_0000_0000..0x7f00_0100_0000;
        let stub = |at| (at == 0x5000).then(|| "memcpy".to_string());
        assert_eq!(place(0x7f00_0000_1234, Some(&library), stub), "libroblox.so+0x1234");
        assert_eq!(place(0x5004, Some(&library), stub), "stub memcpy");
        assert_eq!(place(0x7f00_0100_0000, Some(&library), stub), "?");
        assert_eq!(place(0x7f00_0000_1234, None, stub), "?");
    }

    #[test]
    fn what_a_fault_says_in_words_is_left_out() {
        let why = || "/home/sam/secret".to_string();
        let faults = [
            Fault::Unsupported { thunk: "ioctl".into(), why: why() },
            Fault::HostException { function: "xrEndFrame".into(), what: why() },
        ];
        assert_eq!(faults.map(|f| kind(&f)), ["unsupported ioctl", "C++ exception from xrEndFrame"]);
    }
}
