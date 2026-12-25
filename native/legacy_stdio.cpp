// bionic's pre-API-23 `FILE __sF[3]`, translated onto the host's real streams.
//
// `bionic/mod.rs` supplies zeroed storage for `__sF`, and glibc faults on a write
// through `&__sF[k]`, so every `FILE*` function has to remap it
// (docs/analysis/flag-init.md §18). The slots map to `stdin`, `stdout` and
// `stderr`; any other pointer passes through. C++ because `fprintf` is variadic.

#include <cstdarg>
#include <cstddef>
#include <cstdio>
#include <cstdint>

extern "C" {

/// The base and stride of the Rust-side `LEGACY_SF` array. The stride is
/// `sizeof(struct __sFILE)` in pre-M bionic on LP64, kept in one place.
extern const unsigned char* cordial_legacy_sf_base(void);
extern size_t cordial_legacy_sf_stride(void);

/// The host stream for a `FILE*` into `__sF`, else the argument unchanged. It
/// tests the address range, not equality with a slot, to catch both `&__sF[1]`
/// and the `stdout` macro.
static FILE* translate(FILE* f) {
    const unsigned char* base = cordial_legacy_sf_base();
    if (!f || !base) {
        return f;
    }
    const auto addr = reinterpret_cast<uintptr_t>(f);
    const auto lo = reinterpret_cast<uintptr_t>(base);
    const size_t stride = cordial_legacy_sf_stride();
    if (addr < lo || addr >= lo + stride * 3) {
        return f;
    }
    switch ((addr - lo) / stride) {
        case 0: return stdin;
        case 1: return stdout;
        default: return stderr;
    }
}

// Only the FILE-taking entry points `libroblox.so` imports (`readelf
// --dyn-syms`).

int cordial_legacy_fflush(FILE* f) { return fflush(translate(f)); }
int cordial_legacy_fclose(FILE* f) { return fclose(translate(f)); }
int cordial_legacy_fseek(FILE* f, long off, int whence) { return fseek(translate(f), off, whence); }
long cordial_legacy_ftell(FILE* f) { return ftell(translate(f)); }
int cordial_legacy_fputs(const char* s, FILE* f) { return fputs(s, translate(f)); }
int cordial_legacy_setvbuf(FILE* f, char* buf, int mode, size_t size) {
    return setvbuf(translate(f), buf, mode, size);
}
size_t cordial_legacy_fread(void* p, size_t sz, size_t n, FILE* f) {
    return fread(p, sz, n, translate(f));
}
size_t cordial_legacy_fwrite(const void* p, size_t sz, size_t n, FILE* f) {
    return fwrite(p, sz, n, translate(f));
}

/// The variadic pair, forwarded through `va_list`, which is the whole reason
/// this file is C++.
int cordial_legacy_vfprintf(FILE* f, const char* fmt, va_list ap) {
    return vfprintf(translate(f), fmt, ap);
}

int cordial_legacy_fprintf(FILE* f, const char* fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    const int r = vfprintf(translate(f), fmt, ap);
    va_end(ap);
    return r;
}

} // extern "C"
