// `cordial_log.h`'s two functions for the hand-built audio probes, which do not
// link the runtime. Stderr, because `tools/audio-switch-e2e.py` reads the
// probe's stdout. Include from exactly one file of a program.
#pragma once

#include "cordial_log.h"

extern "C" void cordial_log(int, const char* target, const char* message) {
    std::fprintf(stderr, "%s: %s\n", target, message);
}
extern "C" bool cordial_log_enabled(int level, const char*) { return level < CORDIAL_LOG_TRACE; }
