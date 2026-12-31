# Patches against the vendored submodules

`third_party/mcpelauncher-linker` (with its nested `bionic`), `third_party/dynarmic`
and `third_party/libjnivm` are submodules of repositories this project cannot push
to. A change committed inside one would leave the submodule pointer naming a
commit nobody else can fetch, so changes live here as patches until somebody
decides to fork.

| Patches | Against | Applied |
|---|---|---|
| 0001 to 0003 | loader | by hand, for measurements; nothing in a release needs them |
| 0005, 0006 | loader | every build, by `crates/cordial-native/build.rs` |
| 0007, 0008 | dynarmic | x86-64 builds with VR, by `crates/cordial-guest/build.rs` |
| 0009 to 0012 | libjnivm | every build, by `crates/cordial-native/build.rs` |

The build never writes to a submodule. `patches/apply.rs` makes an overlay under
`OUT_DIR`, in which patched files are copies and everything else is a symlink, so
`git status` stays clean and the window title gains no `-dirty`. A patch already in
the submodule is built as it is; one that neither applies nor is present stops the
build by name, because a patch that silently failed to take produces a binary
indistinguishable from one without it.

Apply 0001 to 0003 by hand, from a recursive clone:

```bash
git -C third_party/mcpelauncher-linker/bionic apply ../../../patches/0001-map-engine-text-read-only.patch
```

## 0001: map the engine's text read-only

`ElfReader::LoadSegments` maps every `PT_LOAD` with `prot | PROT_WRITE`, whatever
the segment's `p_flags`, and on x86-64 nothing takes the write bit off again: the
body of `_phdr_table_set_load_prot` is inside `#if 0`, and both callers of
`phdr_table_protect_segments` are inside `#if !defined(__LP64__)`. So the engine's
106 MB of text stays `rwxp` for the life of the process.

[ADR-001](../docs/adr/ADR-001-in-process-hooking.md) makes in-process hooking
absent so that a fork cannot extract the primitive. Writable text gives a fork a
foothold that does not even need `mprotect`. Sealing it does not make patching
impossible; it stops Cordial shipping the capability ready to use.

Checked before changing it: `libroblox.so` has no `TEXTREL` and no `.rela.dyn`,
its only relocations are `.rela.plt` entries in the writable data segment, and
`libbadcpu`'s SIGILL emulator never writes into the faulting code. Measured with
`tools/engine-text-diff.py` on one build: `rwxp` before and `r-xp` after, no
differing bytes either time, and the client still reached `app ready`.

## 0002: trace guest `dlopen` and `dlsym`

Inert unless `CORDIAL_LOG=linker::dlsym=trace`. It answers by observation what the
engine looks up at run time. Over three runs to `app ready` the engine made five
`dlopen` and seven `dlsym` calls, none of them mimalloc-shaped;
`crates/cordial-runtime/src/mimalloc_lib.rs` says why that matters.

## 0003: split-phase `dlopen`

Adds `mcpelauncher_defer_next_ctors` and `mcpelauncher_run_deferred_ctors`, which
separate `do_dlopen`'s mapping and relocation from `call_constructors()`. Nothing
in the default load path calls them. `CORDIAL_TIME_CTORS=1` uses them to time
linking and constructors apart, and refuses to run without the patch rather than
report a constructor time of zero.

What deferring established, in full in
[flag-init.md §27](../docs/analysis/flag-init.md): constructors can be run after
Cordial's directory setters without harm, but it changes nothing about
`RbxStorage::init`; deferring past `nativeInitClientSettings` segfaults, because
that native depends on state the constructors set up.

There is no 0004. It overrode the library's path to look like an Android install;
the engine turned out never to ask the linker where it is
([flag-init.md §32](../docs/analysis/flag-init.md)), and git history has the file.

## 0005: parse `DT_RELR` and `DT_ANDROID_RELR` again

The port wraps the three RELR cases in `soinfo::prelink_image` in `#if 0` but
keeps `relocate_relr`, so a RELR-packed library loads with every relative
relocation left as a bare file offset, after only an `unused DT entry` warning.
The Quest build's `libovrplatformloader.so` needs them: without the patch it died
with `SIGSEGV` at the unrelocated address of its one `.init_array` entry.

## 0006: link objects built for another instruction set

Lets the x86-64 client link the Quest build's arm64 `libroblox.so` for the
translator (`docs/vr/dynarmic-design.md` §2). Made against a tree with 0005 in, and
inert until `mcpelauncher_set_guest_machine` is called, which only
`cordial-run --guest-arm64` does.

One linker instance serves both kinds of object, because the loader's state (the
solist, namespaces, handle table and lock) is process-global, and a second copy
would not know about the first one's objects. What differs belongs to the object,
so it is a field on `soinfo`:

- `ElfReader` accepts `EM_AARCH64` besides the host's machine.
- A guest object's ABS64, GLOB_DAT, JUMP_SLOT, RELATIVE and NONE relocations are
  translated to the host's numbers. Anything else is refused by name: IRELATIVE
  would have the host call a guest resolver.
- Each object binds only to libraries of its own kind, or `dlopen` in the
  engine's imports would resolve against the host `libdl.so` it lists as needed.
- The host never calls a guest object's constructors; `mcpelauncher_guest_ctors`
  hands them to the translator.
- Guest segments are mapped without `PROT_EXEC`, so a stray host jump faults
  instead of running arm64 bytes.

The logged relocation counts matched `llvm-readelf -r` type for type on Quest
build 2.740.927, and the x86-64 load was unchanged.

## 0007: dynarmic, keep flag-setting logical ops out of constant folding

A translator bug. `ANDS` with an all-ones mask carries a `GetNZCVFromOp`
pseudo-op, constant propagation folded `x & ~0` to `x` under it, and the Quest
build's constructors aborted on `value.GetInst()->MayGetNZCVFromOp()`. `FoldAdd`
and `FoldSub` already skip an op with a pseudo-op; this gives `FoldAND`,
`FoldEOR`, `FoldOR` and `FoldNOT` the same guard.

## 0008: dynarmic, return-stack and fast-dispatch hits at each site

Performance only. dynarmic sends every guest `RET` through one shared handler and
every `BR`/`BLR` through another, so the host predicts one indirect jump for all
of them. The patch emits each hit path at the site and deepens the return ring
from 8 to 32. It cut host branch misses, with a frame-rate effect inside the noise
(`docs/vr/dynarmic-design.md` §9.8 and §9.9).

## 0009: libjnivm, say which Java member was not found

libjnivm answers a Java member it does not have with a stub returning zero, and
says `Constructed Unresolved symbol` only when built with `JNI_TRACE`, which also
prints every call that worked. The patch prints that line whenever there is a
logger, once per member. `native/quote_interface_test.cpp` runs during the build
and fails it if the message stops arriving.

## 0010: libjnivm, keep each thread's JNIEnv and its function table

A crash fix. libjnivm keys each `ENV`, with its own function table, by
`pthread_t`, which glibc recycles, and freed it on detach. The engine saves
`env->functions`, points it at a thread-local table and calls through the saved
pointer, so a new thread with a dead thread's `pthread_t` found an `ENV` pointing
into dead storage. The patch keeps every `ENV` and restores its table on a
thread's first attach. `native/jnivm_env_test.cpp` runs during the build.
`INFERRED`: that this caused the aarch64 `RtcWorkerThread` crash in
`RegisterNatives` after a teleport with voice chat, which has not been reproduced.

## 0011: libjnivm, take the class lock to add a method

A data race: a lookup that missed appended its stub to the class without the lock
and filled it in afterwards. The stub is now filled first and appended under the
lock, and the call path's search takes it too. Still unlocked are `Class::Hook*`,
which Cordial calls only before `JNI_OnLoad`, and the `--dump-classes` walk.
`native/jnivm_method_test.cpp` runs during the build. `INFERRED`: no crash has been
traced to this. Suits upstream as it is.

## 0012: libjnivm, lock `vm->classes` in `InternalFindClass` and include `<string>`

With `JNI_DEBUG` off, every lookup in `InternalFindClass` reads and writes
`vm->classes`. JNI `FindClass` holds `vm->mtx`, but `ENV::GetClass` (used by
Cordial's own C++ calls) does not, so concurrent lookups racing insertions can
miss an existing class and overwrite it with an empty stub. The patch guards
`vm->classes` with a dedicated mutex (separate from `vm->mtx`, which `FindClass`
already holds) and adds the missing `#include <string>` to `include/jnivm/class.h`
(previously only satisfied transitively when `JNI_DEBUG` was on).
`native/jnivm_class_test.cpp` runs during the build. Suits upstream as it is.
