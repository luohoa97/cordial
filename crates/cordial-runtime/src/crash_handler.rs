//! What a crash says about itself before the process dies (ADR-078): thread and
//! library, to stderr, which reaches the crash page and the session file. Then the
//! signal does what it was going to do.
//!
//! Everything from [`on_crash`] down runs in a signal handler, on a thread that
//! may hold any lock and have a broken heap: no `tracing`, no allocation, no
//! locks, and large buffers are static, since the alternate stack Rust gives a
//! thread is 8 KiB and the kernel's frame takes up to half of it.

use std::cell::UnsafeCell;
use std::ffi::{c_int, c_void};
use std::fmt::Write;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::OnceLock;

const SIGNALS: [(c_int, &str); 7] = [
    (libc::SIGSEGV, "SIGSEGV"),
    (libc::SIGBUS, "SIGBUS"),
    (libc::SIGILL, "SIGILL"),
    (libc::SIGFPE, "SIGFPE"),
    (libc::SIGTRAP, "SIGTRAP"),
    (libc::SIGABRT, "SIGABRT"),
    // Out of processor time: see `TimeLimits`.
    (libc::SIGXCPU, "SIGXCPU"),
];

/// `si_code` for a fault the kernel gives no address for, `int3` and a
/// non-canonical pointer among them. The `libc` crate does not name it.
const SI_KERNEL: c_int = 0x80;

/// How far up the stack to look for return addresses, and how many to print.
const STACK_BYTES: usize = 64 * 1024;
const MAX_CALLERS: usize = 24;

/// The actions this replaced, in the order of [`SIGNALS`]. Rust's own handler is
/// the one for `SIGSEGV` and `SIGBUS`, and says "has overflowed its stack".
static PREVIOUS: OnceLock<[libc::sigaction; SIGNALS.len()]> = OnceLock::new();

/// The thread writing the report, or 0. Whoever sets it owns [`SCRATCH`].
static REPORTER: AtomicI32 = AtomicI32::new(0);

/// Take the fatal signals: before the engine loads, whose constructors can crash;
/// before `old_cpu::install`, which must end up in front for `SIGILL`; and before
/// the first arm64 translator, which chains to the `SIGSEGV` handler it finds.
pub fn install() {
    let previous = SIGNALS.map(|(signal, _)| {
        // SAFETY: an all-zero sigaction is valid, and this only queries.
        unsafe {
            let mut old: libc::sigaction = std::mem::zeroed();
            libc::sigaction(signal, std::ptr::null(), &mut old);
            old
        }
    });
    if PREVIOUS.set(previous).is_err() {
        return;
    }
    for (signal, name) in SIGNALS {
        // SAFETY: as above, and `on_crash` has the signature SA_SIGINFO calls for.
        let rc = unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_crash as *const () as usize;
            action.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
            libc::sigfillset(&mut action.sa_mask);
            libc::sigaction(signal, &action, std::ptr::null_mut())
        };
        if rc != 0 {
            tracing::warn!(target: "startup", "a {name} will not be reported: {}", std::io::Error::last_os_error());
        }
    }
    // One that is here already came from outside: the libraries set theirs later.
    let limits = TimeLimits::now();
    if limits.any() {
        tracing::info!(target: "startup", "started with a limit on processor time: {limits}");
    }
}

/// The limits that end in a `SIGXCPU`: on the processor time of the whole process, and
/// on how long a realtime thread may run without sleeping.
struct TimeLimits {
    process: libc::rlimit,
    realtime: libc::rlimit,
}

impl TimeLimits {
    fn now() -> Self {
        let none = libc::rlimit { rlim_cur: libc::RLIM_INFINITY, rlim_max: libc::RLIM_INFINITY };
        let mut limits = TimeLimits { process: none, realtime: none };
        // SAFETY: two plain syscalls, each writing to a live rlimit.
        unsafe {
            libc::getrlimit(libc::RLIMIT_CPU, &mut limits.process);
            libc::getrlimit(libc::RLIMIT_RTTIME, &mut limits.realtime);
        }
        limits
    }

    fn any(&self) -> bool {
        [self.process, self.realtime]
            .iter()
            .any(|l| (l.rlim_cur, l.rlim_max) != (libc::RLIM_INFINITY, libc::RLIM_INFINITY))
    }
}

impl std::fmt::Display for TimeLimits {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Milliseconds, because log reports leave out numbers of six digits.
        let all = [("process", self.process, 1, "s"), ("realtime thread", self.realtime, 1000, "ms")];
        for (n, (whose, limit, per_unit, unit)) in all.into_iter().enumerate() {
            write!(f, "{}{whose}", if n == 0 { "" } else { ", " })?;
            for (kind, value) in [("soft", limit.rlim_cur), ("hard", limit.rlim_max)] {
                match value {
                    libc::RLIM_INFINITY => write!(f, " {kind} none")?,
                    value => write!(f, " {kind} {} {unit}", value / per_unit)?,
                }
            }
        }
        Ok(())
    }
}

/// How the kernel schedules this thread.
fn scheduling() -> &'static str {
    // SAFETY: plain syscall; 0 is the calling thread.
    match unsafe { libc::sched_getscheduler(0) } & !libc::SCHED_RESET_ON_FORK {
        libc::SCHED_FIFO | libc::SCHED_RR => "realtime",
        libc::SCHED_DEADLINE => "deadline",
        _ => "not realtime",
    }
}

extern "C" fn on_crash(signal: c_int, info: *mut libc::siginfo_t, context: *mut c_void) {
    // SAFETY: plain syscall, no pointers.
    let tid = unsafe { libc::syscall(libc::SYS_gettid) } as c_int;
    match REPORTER.compare_exchange(0, tid, Ordering::Acquire, Ordering::Relaxed) {
        // SAFETY: the kernel passes both pointers, valid for the length of the
        // handler, and the exchange made this thread the only one in here.
        Ok(_) => unsafe { report(signal, &*info, &*(context as *const libc::ucontext_t), tid) },
        // The same thread again: the handler it was passed on to crashed too.
        // The report is already out.
        Err(reporter) if reporter == tid => {}
        // Dying now would cut the other thread's report short. It ends the
        // process when it is done, so this rarely sleeps for long.
        Err(_) => {
            let wait = libc::timespec { tv_sec: 2, tv_nsec: 0 };
            // SAFETY: `wait` is a valid timespec.
            unsafe { libc::nanosleep(&wait, std::ptr::null_mut()) };
        }
    }

    // SAFETY: `info` as above; an all-zero sigaction is the default action.
    // Every signal is blocked here, so the one queued arrives as this returns,
    // with the interrupted registers, which is what the core dump then shows.
    unsafe {
        let mut next: libc::sigaction = std::mem::zeroed();
        // Rust's handler aborts on a stack overflow. Catching that needs a second
        // frame on its 8 KiB signal stack, and where frames are too large for two
        // the kernel kills the process with SIGSEGV instead.
        libc::sigaction(libc::SIGABRT, &next, std::ptr::null_mut());
        // Rust's handler returns from a signal it does not recognise and relies
        // on the instruction faulting again. A signal somebody sent has no such
        // instruction, and would be reported here and then survived.
        if (*info).si_code > 0 {
            let mut each = SIGNALS.iter().zip(PREVIOUS.get().into_iter().flatten());
            if let Some((_, previous)) = each.find(|((s, _), _)| *s == signal) {
                next = *previous;
            }
        }
        libc::sigaction(signal, &next, std::ptr::null_mut());
        if libc::syscall(libc::SYS_rt_tgsigqueueinfo, libc::getpid(), tid, signal, info) != 0 {
            libc::raise(signal);
        }
    }
}

/// # Safety
/// Only one thread may be in here, ever: it uses [`SCRATCH`].
unsafe fn report(signal: c_int, info: &libc::siginfo_t, context: &libc::ucontext_t, tid: c_int) {
    // SAFETY: the caller's contract.
    let scratch = unsafe { &mut *SCRATCH.0.get() };
    let out = &mut scratch.text;

    let name = SIGNALS.iter().find(|(s, _)| *s == signal).map_or("signal", |(_, n)| n);
    let _ = write!(out, "*** Cordial crashed: {name} (signal {signal}, code {}), ", info.si_code);
    let _ = match info.si_code {
        SI_KERNEL => write!(out, "no address given"),
        // SAFETY: a positive code is a fault, which fills in the address.
        code if code > 0 => write!(out, "address {:#x}", unsafe { info.si_addr() } as usize),
        // SAFETY: any other code is a sent signal, which fills in the sender.
        _ => write!(out, "sent by process {}", unsafe { info.si_pid() }),
    };
    if signal == libc::SIGXCPU {
        // On this line, which log reports keep.
        let _ = write!(out, "; thread {}; processor time limits {}", scheduling(), TimeLimits::now());
    }
    let mut thread = [0u8; 16];
    // SAFETY: PR_GET_NAME writes at most sixteen bytes, NUL included.
    unsafe { libc::prctl(libc::PR_GET_NAME, thread.as_mut_ptr()) };
    let _ = write!(out, " ***\n    thread {tid} \"");
    out.printable(thread.split(|b| *b == 0).next().unwrap_or_default());
    let _ = write!(out, "\"");
    let (pc, sp) = registers(context, out);
    let _ = writeln!(out);
    // Out before the memory map is read, which is the part that could go wrong.
    out.flush();

    let stack = scratch.modules.read(sp, &mut scratch.chunk, &mut scratch.line);
    let _ = write!(out, "    at ");
    scratch.modules.describe(pc, out);
    let _ = writeln!(out);
    // Through `/proc/self/mem`, which fails where a plain read would fault: a
    // `madvise`d guard page shows in the map as part of a stack.
    // SAFETY: a NUL-terminated path.
    let memory = unsafe { libc::open(c"/proc/self/mem".as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
    let (mut at, end) = (stack.0 & !7, stack.1.min(stack.0.saturating_add(STACK_BYTES)));
    let (mut found, mut last, mut seen) = (0, 0, false);
    while at < end && found < MAX_CALLERS {
        let page_end = (at | 0xfff) + 1;
        let want = page_end.min(end) - at;
        // SAFETY: `want` is at most one page, which `chunk` holds. A bad
        // `memory` fails the read.
        let got = unsafe { libc::pread(memory, scratch.chunk.as_mut_ptr().cast(), want, at as libc::off_t) };
        at = page_end;
        if got <= 0 {
            // The guard page below the stack is to be skipped, and the one
            // above it belongs to somebody else.
            if seen {
                break;
            }
            continue;
        }
        seen = true;
        for word in scratch.chunk[..got as usize].as_chunks::<8>().0 {
            let word = usize::from_ne_bytes(*word);
            // A deep recursion is one address over and over.
            if word == last || found == MAX_CALLERS || scratch.modules.find(word).is_none() {
                continue;
            }
            last = word;
            if found == 0 {
                let _ = writeln!(
                    out,
                    "    code addresses on its stack, nearest first; some may be left over from earlier calls"
                );
            }
            let _ = write!(out, "      ");
            scratch.modules.describe(word, out);
            let _ = writeln!(out);
            found += 1;
        }
    }
    let _ = writeln!(out, "*** end of crash report ***");
    out.flush();
}

/// Print the general registers, and return the program counter and the stack
/// pointer.
#[cfg(target_arch = "x86_64")]
fn registers(context: &libc::ucontext_t, out: &mut Text) -> (usize, usize) {
    const NAMES: [(&str, c_int); 17] = [
        ("rip", libc::REG_RIP),
        ("rsp", libc::REG_RSP),
        ("rbp", libc::REG_RBP),
        ("rax", libc::REG_RAX),
        ("rbx", libc::REG_RBX),
        ("rcx", libc::REG_RCX),
        ("rdx", libc::REG_RDX),
        ("rsi", libc::REG_RSI),
        ("rdi", libc::REG_RDI),
        ("r8", libc::REG_R8),
        ("r9", libc::REG_R9),
        ("r10", libc::REG_R10),
        ("r11", libc::REG_R11),
        ("r12", libc::REG_R12),
        ("r13", libc::REG_R13),
        ("r14", libc::REG_R14),
        ("r15", libc::REG_R15),
    ];
    let gregs = &context.uc_mcontext.gregs;
    for (n, (name, index)) in NAMES.iter().enumerate() {
        let lead = if n % 4 == 0 { "\n    " } else { "  " };
        let _ = write!(out, "{lead}{name:<3} {:#018x}", gregs[*index as usize]);
    }
    (gregs[libc::REG_RIP as usize] as usize, gregs[libc::REG_RSP as usize] as usize)
}

#[cfg(target_arch = "aarch64")]
fn registers(context: &libc::ucontext_t, out: &mut Text) -> (usize, usize) {
    let machine = &context.uc_mcontext;
    let _ = write!(out, "\n    pc  {:#018x}  sp  {:#018x}", machine.pc, machine.sp);
    for (n, value) in machine.regs.iter().enumerate() {
        let lead = if n % 4 == 0 { "\n    " } else { "  " };
        let _ = write!(out, "{lead}x{n:<2} {value:#018x}");
    }
    (machine.pc as usize, machine.sp as usize)
}

struct Shared(UnsafeCell<Scratch>);
// SAFETY: only `report` touches it, and `REPORTER` lets one thread in, once.
unsafe impl Sync for Shared {}
static SCRATCH: Shared = Shared(UnsafeCell::new(Scratch {
    text: Text { bytes: [0; 4096], len: 0 },
    chunk: [0; 4096],
    line: [0; 4352],
    modules: Modules { all: [Module { start: 0, end: 0, base: 0, name: [0; 40], name_len: 0 }; 768], len: 0 },
}));

struct Scratch {
    text: Text,
    chunk: [u8; 4096],
    /// A maps line: about 75 bytes and then a path, which can be PATH_MAX.
    line: [u8; 4352],
    modules: Modules,
}

/// Text that goes out in one `write`, which is what keeps other threads' lines
/// out of the middle of it. What does not fit is dropped.
pub(crate) struct Text<const N: usize = 4096> {
    bytes: [u8; N],
    len: usize,
}

impl<const N: usize> Write for Text<N> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let n = s.len().min(self.bytes.len() - self.len);
        self.bytes[self.len..self.len + n].copy_from_slice(&s.as_bytes()[..n]);
        self.len += n;
        Ok(())
    }
}

impl<const N: usize> Text<N> {
    pub(crate) fn new() -> Self {
        Text { bytes: [0; N], len: 0 }
    }

    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }

    /// A name somebody else picked, as printable ASCII only, so that it stays on its line.
    pub(crate) fn printable(&mut self, name: &[u8]) {
        for byte in name {
            let shown = if byte.is_ascii_graphic() || *byte == b' ' { *byte as char } else { '?' };
            let _ = self.write_char(shown);
        }
    }

    pub(crate) fn flush(&mut self) {
        // SAFETY: `len` bytes of the buffer are initialised.
        unsafe { libc::write(libc::STDERR_FILENO, self.bytes.as_ptr().cast(), self.len) };
        self.len = 0;
    }
}

/// One executable mapping. `base` is where the lowest mapping of the same file
/// starts, its load address, so an offset from it can be looked up in the file.
#[derive(Clone, Copy)]
struct Module {
    start: usize,
    end: usize,
    base: usize,
    name: [u8; 40],
    name_len: usize,
}

/// The process's executable mappings. A client in a game has about 200; any past
/// the end of the table are printed as bare addresses.
struct Modules {
    all: [Module; 768],
    len: usize,
}

impl Modules {
    /// Fill the table from `/proc/self/maps`, and return the part of the stack
    /// from `sp` up, `(0, 0)` if there is none. Not `dladdr`: the
    /// engine is loaded by Cordial's own linker, so glibc has never heard of it.
    fn read(&mut self, sp: usize, chunk: &mut [u8; 4096], line: &mut [u8; 4352]) -> (usize, usize) {
        let mut stack = (0, 0);
        let (mut base, mut file, mut file_len) = (0, [0u8; 40], 0);
        // SAFETY: a NUL-terminated path.
        let fd = unsafe { libc::open(c"/proc/self/maps".as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
        let mut used = 0;
        loop {
            // SAFETY: `chunk` is that long. A bad `fd` fails the read.
            let n = unsafe { libc::read(fd, chunk.as_mut_ptr().cast(), chunk.len()) };
            if n <= 0 {
                break;
            }
            for &byte in &chunk[..n as usize] {
                if byte != b'\n' {
                    if used < line.len() {
                        line[used] = byte;
                        used += 1;
                    }
                    continue;
                }
                let mapping = parse(&line[..used]);
                used = 0;
                let Some(map) = mapping else { continue };
                // After an overflow `sp` is in the guard page, just below.
                if stack.1 == 0 && map.readable && map.end > sp && map.start <= sp.saturating_add(STACK_BYTES) {
                    stack = (map.start.max(sp), map.end);
                }
                let mut name = [0u8; 40];
                let name_len = map.name.len().min(name.len());
                name[..name_len].copy_from_slice(&map.name[..name_len]);
                // Unnamed mappings and `[anon:.bss]` sit between two of one file.
                if map.is_file && (name, name_len) != (file, file_len) {
                    (base, file, file_len) = (map.start, name, name_len);
                }
                if map.executable && self.len < self.all.len() {
                    let base = if map.is_file { base } else { map.start };
                    self.all[self.len] = Module { start: map.start, end: map.end, base, name, name_len };
                    self.len += 1;
                }
            }
        }
        stack
    }

    fn find(&self, address: usize) -> Option<&Module> {
        self.all[..self.len].iter().find(|m| (m.start..m.end).contains(&address))
    }

    /// `libroblox.so+0x1234`, or the address and what is wrong with it.
    fn describe(&self, address: usize, out: &mut Text) {
        let _ = match self.find(address) {
            Some(m) if m.name_len > 0 => {
                let name = std::str::from_utf8(&m.name[..m.name_len]).unwrap_or("?");
                write!(out, "{name}+{:#x}", address - m.base)
            }
            Some(_) => write!(out, "{address:#x}, code generated at run time"),
            None => write!(out, "{address:#x}, which is not code"),
        };
    }
}

struct Mapping<'a> {
    start: usize,
    end: usize,
    readable: bool,
    executable: bool,
    is_file: bool,
    /// The file's name without its directory, which can name the user.
    name: &'a [u8],
}

/// One line of `/proc/self/maps`.
fn parse(line: &[u8]) -> Option<Mapping<'_>> {
    let hex = |digits: &[u8]| digits.iter().try_fold(0usize, |n, b| Some(n << 4 | (*b as char).to_digit(16)? as usize));
    let dash = line.iter().position(|b| *b == b'-')?;
    let space = line.iter().position(|b| *b == b' ')?;
    let mode = line.get(space + 1..space + 5)?;
    let path = line.iter().position(|b| matches!(b, b'/' | b'[')).map_or(&[][..], |at| &line[at..]);
    let is_file = path.first() == Some(&b'/');
    let name = match path.iter().rposition(|b| *b == b'/') {
        Some(slash) if is_file => &path[slash + 1..],
        _ => path,
    };
    Some(Mapping {
        start: hex(line.get(..dash)?)?,
        end: hex(line.get(dash + 1..space)?)?,
        readable: mode[0] == b'r',
        executable: mode[2] == b'x',
        is_file,
        name,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_maps_line_gives_its_range_mode_and_file_name() {
        let engine =
            parse(b"7f582be40000-7f58329f4000 rwxp 00000000 103:04 19679932      /home/me/builds/2.7/libroblox.so")
                .unwrap();
        assert_eq!((engine.start, engine.end), (0x7f582be40000, 0x7f58329f4000));
        assert!(engine.readable && engine.executable && engine.is_file);
        assert_eq!(engine.name, b"libroblox.so");

        let guard = parse(b"7f00-7f10 ---p 00000000 00:00 0 ").unwrap();
        assert!(!guard.readable && !guard.executable && !guard.is_file && guard.name.is_empty());
        let named = parse(b"7f00-7f10 r-xp 00000000 00:00 0   [anon:a/b]").unwrap();
        assert!(!named.is_file && named.name == b"[anon:a/b]");
        assert!(parse(b"").is_none() && parse(b"nonsense").is_none());
    }
}
