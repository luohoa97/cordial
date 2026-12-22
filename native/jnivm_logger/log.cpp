#include "log.h"

#include "../cordial_log.h"

#include <cstdarg>
#include <cstdio>
#include <cstdlib>
#include <cstring>

// `crate::unimplemented`'s C entry point. The codes match `Kind::from_code`.
extern "C" void cordial_unimplemented_record(unsigned int kind, const char* detail);

namespace {

constexpr unsigned int KIND_JNI = 0;

// The exact string libjnivm formats when it invents a stub for something it was
// asked for and does not have. Both `field.cpp` and `method.cpp` use it, which
// is why matching the message is enough and no per-call-site hook is needed.
//
// libjnivm prints it only with its whole trace on; `patches/0009` takes those
// two lines out from behind it. It is printed once per member, when the stub is
// made, and not per call. `quote_interface_test.cpp` asks a real libjnivm for a
// method it does not have and fails the build if this no longer matches.
constexpr const char* MARKER = "Constructed Unresolved symbol";

// libjnivm is not quiet, and `JNIVM_ENABLE_TRACE` makes it very loud. Passing
// everything through keeps the behaviour the `#else` branch had, so turning the
// logger on is not also a behaviour change nobody asked for.
bool quiet() {
    static const bool on = std::getenv("CORDIAL_JNI_QUIET") != nullptr;
    return on;
}

}  // namespace

namespace Log {

void debug(const char*, const char* format, ...) {
    char line[1024];

    va_list args;
    va_start(args, format);
    const int written = vsnprintf(line, sizeof(line), format, args);
    va_end(args);

    if (written < 0) {
        return;
    }

    // The whole reason this file exists. The register logs it, once.
    if (strstr(line, MARKER) != nullptr) {
        cordial_unimplemented_record(KIND_JNI, line);
        return;
    }

    if (!quiet()) {
        // A call to a name nobody implemented is what a bug report is asked for;
        // the rest, such as an exception the engine goes on to catch, is
        // narration.
        const bool gap = strstr(line, "Unknown") != nullptr;
        cordial_logf(gap ? CORDIAL_LOG_INFO : CORDIAL_LOG_DEBUG, "jni", "%s", line);
    }
}

}  // namespace Log
