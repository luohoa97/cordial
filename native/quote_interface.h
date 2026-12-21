#pragma once

#include <jnivm.h>

namespace cordial {

/// Registers `com.roblox.engine.jni.NativeQuoteInterface`. See quote_interface.cpp.
void register_quote_interface(jnivm::ENV* env);

} // namespace cordial
