#pragma once

#include <jnivm.h>

namespace cordial {

/// A JNI local frame popped on every path out, a C++ exception included.
/// `to_jni` parks each object it converts in the current frame, so a call made
/// again and again grows it without bound unless one of these is around it.
class LocalFrame {
public:
    LocalFrame(JNIEnv* jni, jint capacity) : jni_(jni) { jni_->PushLocalFrame(capacity); }
    ~LocalFrame() { jni_->PopLocalFrame(nullptr); }
    LocalFrame(const LocalFrame&) = delete;
    LocalFrame& operator=(const LocalFrame&) = delete;

private:
    JNIEnv* jni_;
};

} // namespace cordial
