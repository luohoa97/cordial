// The logger libjnivm already knows how to use: its CMakeLists defines
// `HAVE_LOGGER` and links a target called `logger` if one exists. `patches/0009`
// adds one line in each of two files.
//
// It sends libjnivm's `Constructed Unresolved symbol` line, the only notice that
// the engine asked for something nobody has written, to `crate::unimplemented` as
// well as stdout, for the end-of-run report.

#pragma once

namespace Log {
// Same shape as `printf`, because that is what the macro expands to and every
// call site in libjnivm was written against it.
void debug(const char* tag, const char* format, ...)
    __attribute__((format(printf, 2, 3)));
}  // namespace Log
