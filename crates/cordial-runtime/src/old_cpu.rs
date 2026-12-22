//! `POPCNT` and `PCMPGTQ` for processors that do not have them.
//!
//! Android's x86-64 ABI guarantees SSE4.2 and POPCNT, so the engine uses both
//! without asking. A Core 2 has SSE4.1 and neither, and died with `SIGILL`
//! while `libroblox.so` was still running its constructors (issue 174). Those
//! two are the whole gap: every other newer instruction in 2.749.0.1427 sits in
//! code written for AVX, BMI or AES, which checks `cpuid` first.
//!
//! The instruction is read and its effect applied to the thread's saved
//! registers. Nothing is written into the engine's code (ADR-001), so each one
//! costs a signal every time it runs, about 2 us on a Ryzen 5 7600.

use std::ffi::{c_int, c_void};
use std::sync::atomic::{AtomicBool, Ordering};

static EMULATING: AtomicBool = AtomicBool::new(false);

/// Whether `SIGILL` belongs to this module, which `bionic::signal` asks before
/// letting the engine replace its handler or block it. A blocked `SIGILL` that
/// the processor raises kills the process without reaching any handler.
pub fn emulating() -> bool {
    EMULATING.load(Ordering::Relaxed)
}

/// Take `SIGILL` if this processor needs it. Before the engine is loaded, not
/// after: its constructors already use `POPCNT`. `Err` says why the engine
/// cannot run here at all.
#[cfg(target_arch = "x86_64")]
pub fn install() -> Result<(), String> {
    if !is_x86_feature_detected!("sse4.1") || !is_x86_feature_detected!("ssse3") {
        return Err("this processor is too old for Roblox, which needs at least SSE4.1".into());
    }
    if is_x86_feature_detected!("sse4.2") && is_x86_feature_detected!("popcnt") {
        return Ok(());
    }
    // SAFETY: an all-zero sigaction is valid, and `on_sigill` has the signature
    // SA_SIGINFO calls for.
    let mut previous: libc::sigaction = unsafe { std::mem::zeroed() };
    let rc = unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = on_sigill as *const () as usize;
        action.sa_flags = libc::SA_SIGINFO;
        libc::sigaction(libc::SIGILL, &action, &mut previous)
    };
    if rc != 0 {
        return Err(format!("could not handle SIGILL: {}", std::io::Error::last_os_error()));
    }
    // The crash report's, for an illegal instruction that is not one of these.
    crate::bionic::signal::hold_sigill(&previous);
    EMULATING.store(true, Ordering::Relaxed);
    tracing::info!(target: "startup", "no SSE4.2 or POPCNT here, so Cordial emulates them for the engine; expect it to be slower");
    Ok(())
}

#[cfg(not(target_arch = "x86_64"))]
pub fn install() -> Result<(), String> {
    Ok(())
}

#[cfg(target_arch = "x86_64")]
extern "C" fn on_sigill(_: c_int, info: *mut libc::siginfo_t, context: *mut c_void) {
    // SAFETY: the kernel passes both, valid for the length of the handler, and
    // `fpregs` points at the FXSAVE area every x86-64 signal frame carries.
    let (raised_by_cpu, regs) =
        unsafe { ((*info).si_code > 0, &mut (*(context as *mut libc::ucontext_t)).uc_mcontext) };
    // SAFETY: `rip` is the instruction that just faulted, so it is mapped.
    if raised_by_cpu && unsafe { emulate(regs) } {
        return;
    }
    // Not ours: a compiler trap, or an instruction nobody emulates. Put back
    // what the engine asked for, its crash handler or the default, and return.
    // The instruction runs again and the kernel delivers this one properly.
    crate::bionic::signal::hand_back_sigill();
    if !raised_by_cpu {
        // SAFETY: plain libc call. Sent by `raise` or `kill`, so nothing would
        // run again to bring it back; it stays pending until this returns.
        unsafe { libc::raise(libc::SIGILL) };
    }
}

/// Where the sixteen general registers live in a signal frame, in the order
/// instructions number them.
#[cfg(target_arch = "x86_64")]
const GREGS: [c_int; 16] = [
    libc::REG_RAX,
    libc::REG_RCX,
    libc::REG_RDX,
    libc::REG_RBX,
    libc::REG_RSP,
    libc::REG_RBP,
    libc::REG_RSI,
    libc::REG_RDI,
    libc::REG_R8,
    libc::REG_R9,
    libc::REG_R10,
    libc::REG_R11,
    libc::REG_R12,
    libc::REG_R13,
    libc::REG_R14,
    libc::REG_R15,
];

/// Apply the instruction at `rip` to `regs` and step over it, or leave `regs`
/// alone and say no.
///
/// # Safety
/// `rip` must point at a whole instruction, its memory operand must be
/// readable, and `fpregs` must be valid.
#[cfg(target_arch = "x86_64")]
unsafe fn emulate(regs: &mut libc::mcontext_t) -> bool {
    let start = regs.gregs[libc::REG_RIP as usize] as *const u8;
    let mut at = start;
    let mut next = || {
        // SAFETY: the caller's contract; one byte of the instruction at a time.
        let byte = unsafe { *at };
        at = at.wrapping_add(1);
        byte
    };

    // Prefixes in any order, then REX. A segment or address-size prefix falls
    // through to the opcode check and is refused; the engine uses neither here.
    let (mut p66, mut pf3) = (false, false);
    let mut byte = next();
    loop {
        match byte {
            0x66 => p66 = true,
            0xF3 => pf3 = true,
            _ => break,
        }
        byte = next();
    }
    let mut rex = 0;
    if byte & 0xF0 == 0x40 {
        rex = byte;
        byte = next();
    }
    if byte != 0x0F {
        return false;
    }
    let popcnt = match next() {
        0xB8 if pf3 => true,
        0x38 if p66 && !pf3 && next() == 0x37 => false,
        _ => return false,
    };

    let modrm = next();
    let (mode, reg) = (modrm >> 6, (modrm >> 3 & 7 | (rex & 4) << 1) as usize);
    let rm = (modrm & 7 | (rex & 1) << 3) as usize;
    let gpr = |n: usize| regs.gregs[GREGS[n] as usize] as u64;

    // The memory operand's address, or `None` for a register operand.
    let address = if mode == 3 {
        None
    } else {
        let mut address = 0u64;
        let mut rip_relative = false;
        let mut wide = mode == 2;
        if modrm & 7 == 4 {
            let sib = next();
            let index = (sib >> 3 & 7 | (rex & 2) << 2) as usize;
            if index != 4 {
                address = gpr(index) << (sib >> 6);
            }
            if sib & 7 == 5 && mode == 0 {
                wide = true;
            } else {
                address = address.wrapping_add(gpr((sib & 7 | (rex & 1) << 3) as usize));
            }
        } else if modrm & 7 == 5 && mode == 0 {
            (rip_relative, wide) = (true, true);
        } else {
            address = gpr(rm);
        }
        let displacement = if wide {
            i32::from_le_bytes([next(), next(), next(), next()]) as i64
        } else if mode == 1 {
            next() as i8 as i64
        } else {
            0
        };
        // No immediate follows either instruction, so this is its end.
        if rip_relative {
            address = at as u64;
        }
        Some(address.wrapping_add(displacement as u64))
    };

    if popcnt {
        // REX.W wins over 0x66.
        let bits = if rex & 8 != 0 {
            64
        } else if p66 {
            16
        } else {
            32
        };
        // Only as many bytes as the instruction reads: the next ones may be
        // another page.
        let source = match address {
            // SAFETY: the instruction would have read the same bytes.
            Some(a) => unsafe {
                match bits {
                    64 => (a as *const u64).read_unaligned(),
                    32 => (a as *const u32).read_unaligned() as u64,
                    _ => (a as *const u16).read_unaligned() as u64,
                }
            },
            None => gpr(rm) & (u64::MAX >> (64 - bits)),
        };
        let mut result = source.count_ones() as u64;
        if bits == 16 {
            result |= gpr(reg) & !0xFFFF;
        }
        regs.gregs[GREGS[reg] as usize] = result as i64;
        // CF, PF, AF, ZF, SF and OF are cleared, then ZF says the source was 0.
        let flags = &mut regs.gregs[libc::REG_EFL as usize];
        *flags = *flags & !0x8D5 | if source == 0 { 0x40 } else { 0 };
    } else {
        // SAFETY: the caller's contract.
        let xmm = unsafe { &mut (*regs.fpregs)._xmm };
        let source = match address {
            // SAFETY: the instruction would have read the same sixteen bytes.
            Some(a) => unsafe { (a as *const [u32; 4]).read_unaligned() },
            None => xmm[rm].element,
        };
        let target = &mut xmm[reg].element;
        for lane in [0, 2] {
            let word = |v: &[u32; 4]| (v[lane] as u64 | (v[lane + 1] as u64) << 32) as i64;
            let mask = if word(target) > word(&source) { u32::MAX } else { 0 };
            (target[lane], target[lane + 1]) = (mask, mask);
        }
    }
    regs.gregs[libc::REG_RIP as usize] = at as i64;
    true
}

/// Each instruction run by this processor and by `emulate`, compared.
#[cfg(all(test, target_arch = "x86_64"))]
mod tests {
    use super::*;
    use std::arch::asm;

    const VALUES: [u64; 8] =
        [0, 1, 0x8000_0000_0000_0000, u64::MAX, 0xFFFF_0000, 0x1234_5678_9ABC_DEF0, 0x1_0000_0000, i64::MAX as u64];

    /// Run `emulate` on `code` with the given registers; panics unless it
    /// consumed exactly `code`.
    fn run(code: &[u8], set: &[(c_int, u64)], xmm: &[(usize, [u64; 2])]) -> (libc::mcontext_t, libc::_libc_fpstate) {
        // SAFETY: both are plain data for which zero is valid.
        let (mut regs, mut fp): (libc::mcontext_t, libc::_libc_fpstate) = unsafe { std::mem::zeroed() };
        for (n, v) in xmm {
            // SAFETY: both are sixteen plain bytes.
            fp._xmm[*n].element = unsafe { std::mem::transmute::<[u64; 2], [u32; 4]>(*v) };
        }
        regs.fpregs = &mut fp;
        for (r, v) in set {
            regs.gregs[*r as usize] = *v as i64;
        }
        regs.gregs[libc::REG_EFL as usize] = 0x8D5 | 0x202;
        regs.gregs[libc::REG_RIP as usize] = code.as_ptr() as i64;
        // SAFETY: `code` is a whole instruction over operands the tests own.
        assert!(unsafe { emulate(&mut regs) }, "refused {code:02x?}");
        assert_eq!(regs.gregs[libc::REG_RIP as usize] as usize, code.as_ptr() as usize + code.len(), "{code:02x?}");
        (regs, fp)
    }

    #[test]
    fn popcnt_matches_the_processor() {
        if !is_x86_feature_detected!("popcnt") {
            return;
        }
        for v in VALUES {
            macro_rules! check {
                ($insn:literal, $code:expr) => {{
                    let (mut out, flags): (u64, u64) = (u64::MAX, 0);
                    let mut flags = flags;
                    // SAFETY: touches only its operands and the flags.
                    unsafe { asm!($insn, "pushfq", "pop {f}", inout("rax") out, in("rcx") v, f = inout(reg) flags) };
                    let (regs, _) = run(&$code, &[(libc::REG_RAX, u64::MAX), (libc::REG_RCX, v)], &[]);
                    assert_eq!(regs.gregs[libc::REG_RAX as usize] as u64, out, "{} of {v:#x}", $insn);
                    assert_eq!(regs.gregs[libc::REG_EFL as usize] as u64 & 0x8D5, flags & 0x8D5, "{} flags", $insn);
                }};
            }
            check!("popcnt rax, rcx", [0xF3, 0x48, 0x0F, 0xB8, 0xC1]);
            check!("popcnt eax, ecx", [0xF3, 0x0F, 0xB8, 0xC1]);
            check!("popcnt ax, cx", [0x66, 0xF3, 0x0F, 0xB8, 0xC1]);
        }
    }

    #[test]
    fn pcmpgtq_matches_the_processor() {
        if !is_x86_feature_detected!("sse4.2") {
            return;
        }
        for a in VALUES {
            for b in VALUES {
                let (left, right) = ([a, b], [b, a]);
                let mut out = [0u64; 2];
                // SAFETY: reads and writes only the three arrays.
                unsafe {
                    asm!("movdqu xmm1, [{l}]", "movdqu xmm9, [{r}]", "pcmpgtq xmm1, xmm9", "movdqu [{o}], xmm1",
                         l = in(reg) &left, r = in(reg) &right, o = in(reg) &mut out, out("xmm1") _, out("xmm9") _)
                };
                let (_, fp) = run(&[0x66, 0x41, 0x0F, 0x38, 0x37, 0xC9], &[], &[(1, left), (9, right)]);
                // SAFETY: sixteen plain bytes.
                let got = unsafe { std::mem::transmute::<[u32; 4], [u64; 2]>(fp._xmm[1].element) };
                assert_eq!(got, out, "{a:#x} {b:#x}");
            }
        }
    }

    #[test]
    fn memory_operands_are_read_from_where_the_instruction_says() {
        let data = [0u64, 0x7, 0xFF, 0, 0x1F];
        let base = data.as_ptr() as u64;
        let bits = |code: &[u8], set: &[(c_int, u64)]| run(code, set, &[]).0.gregs[libc::REG_RAX as usize];
        // [rcx], [rcx+8], [r13+16], [rcx+rdx*8], [r12+r9*8+8], [rcx+disp32],
        // and no base at all: [rdx*8+disp32].
        assert_eq!(bits(&[0xF3, 0x48, 0x0F, 0xB8, 0x01], &[(libc::REG_RCX, base + 8)]), 3);
        assert_eq!(bits(&[0xF3, 0x48, 0x0F, 0xB8, 0x41, 0x08], &[(libc::REG_RCX, base)]), 3);
        assert_eq!(bits(&[0xF3, 0x49, 0x0F, 0xB8, 0x45, 0xF0], &[(libc::REG_R13, base + 32)]), 8);
        assert_eq!(bits(&[0xF3, 0x48, 0x0F, 0xB8, 0x04, 0xD1], &[(libc::REG_RCX, base), (libc::REG_RDX, 2)]), 8);
        assert_eq!(bits(&[0xF3, 0x4B, 0x0F, 0xB8, 0x44, 0xCC, 0x08], &[(libc::REG_R12, base), (libc::REG_R9, 3)]), 5);
        assert_eq!(bits(&[0xF3, 0x48, 0x0F, 0xB8, 0x81, 0xF8, 0xFF, 0xFF, 0xFF], &[(libc::REG_RCX, base + 40)]), 5);
        assert_eq!(bits(&[0xF3, 0x48, 0x0F, 0xB8, 0x04, 0xD5, 8, 0, 0, 0], &[(libc::REG_RDX, base / 8)]), 3);

        // RIP-relative: the bytes straight after the instruction.
        let mut code = [0xF3, 0x48, 0x0F, 0xB8, 0x05, 0, 0, 0, 0, 0xFF, 0xFF, 0, 0, 0, 0, 0, 0x80];
        assert_eq!(bits_at(&code), 17);
        code[16] = 0;
        assert_eq!(bits_at(&code), 16);
        fn bits_at(code: &[u8]) -> i64 {
            // SAFETY: as in `run`; the operand is the tail of `code`.
            unsafe {
                let mut regs: libc::mcontext_t = std::mem::zeroed();
                regs.gregs[libc::REG_RIP as usize] = code.as_ptr() as i64;
                assert!(emulate(&mut regs));
                assert_eq!(regs.gregs[libc::REG_RIP as usize] as usize, code.as_ptr() as usize + 9);
                regs.gregs[libc::REG_RAX as usize]
            }
        }
    }

    #[test]
    fn anything_else_is_refused_and_left_alone() {
        // ud2; tzcnt eax, ecx; pcmpeqq xmm0, xmm1; popcnt eax, fs:[rcx].
        for code in [
            &[0x0F, 0x0B][..],
            &[0xF3, 0x0F, 0xBC, 0xC1],
            &[0x66, 0x0F, 0x38, 0x29, 0xC1],
            &[0x64, 0xF3, 0x0F, 0xB8, 0x01],
        ] {
            // SAFETY: zero is valid, and each is a whole instruction.
            let mut regs: libc::mcontext_t = unsafe { std::mem::zeroed() };
            regs.gregs[libc::REG_RIP as usize] = code.as_ptr() as i64;
            assert!(!unsafe { emulate(&mut regs) }, "{code:02x?}");
            assert_eq!(regs.gregs[libc::REG_RIP as usize] as usize, code.as_ptr() as usize);
        }
    }
}
