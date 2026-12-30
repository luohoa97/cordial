#pragma once

#include <jnivm.h>

#include <memory>

namespace cordial {

/// Convert a C++ object into a `jobject` the way libjnivm expects.
///
/// A raw `reinterpret_cast<jobject>(p.get())` looks right, since a `jobject` is
/// libjnivm's own `Object*`, but it skips setting `obj->clazz` (every lookup then
/// resolves against `FindClass("Invalid")`) and parking the `shared_ptr` in the
/// local frame, which keeps the object alive for the call. The failure is
/// silent: the engine reads nothing and takes its failure path.
template <class T>
inline auto to_jni(jnivm::ENV* env, const std::shared_ptr<T>& p) {
    return jnivm::JNITypes<std::shared_ptr<T>>::ToJNIType(env, p);
}

} // namespace cordial
