#pragma once

/// `androidx.core.graphics.Insets`, shared between the two files that need it.
///
/// **It is in a header so a hook can *return* it.** libjnivm derives the JNI
/// descriptor from the C++ signature, so a hook declared `shared_ptr<Object>`
/// silently fails to bind to `()Landroidx/core/graphics/Insets;`.
///
/// Zero on every edge is the correct answer: Cordial's window has no system bars,
/// cutout or gesture areas. The fields are registered too, because an unresolved
/// field is not the same as one that reads zero.

#include <jnivm.h>

#include <memory>

namespace cordial {

class Insets : public jnivm::Object {
public:
    jint left = 0;
    jint top = 0;
    jint right = 0;
    jint bottom = 0;

    static std::shared_ptr<Insets> Create(jnivm::ENV* env) {
        auto p = std::make_shared<Insets>();
        // The same registration step every other class here performs on
        // construction. Spelled out rather than calling the `to_jni` helper
        // each .cpp defines privately: this header is included by both of
        // them, and a third copy of a one-line template is worse than the
        // call it wraps.
        jnivm::JNITypes<std::shared_ptr<Insets>>::ToJNIType(env, p);
        return p;
    }

    /// Make the class known without hooking anything on it.
    ///
    /// **Order matters.** `jni_shim.cpp` registers GameActivity before the
    /// init-params classes, and libjnivm must resolve this class while deriving
    /// `getWaterfallInsets`' descriptor. Without it, it throws across Rust's
    /// `extern "C"` boundary and the process dies just after `JNI_OnLoad`, naming
    /// no class. Separate from `Register` because the fields must be hooked
    /// exactly once.
    static void Declare(jnivm::ENV* env) {
        env->GetClass<Insets>("androidx/core/graphics/Insets");
    }

    static void Register(jnivm::ENV* env) {
        Declare(env);
        auto c = env->GetClass("androidx/core/graphics/Insets");
#define CORDIAL_INSETS_FIELD(name) c->HookInstance(env, #name, &Insets::name)
        CORDIAL_INSETS_FIELD(left);
        CORDIAL_INSETS_FIELD(top);
        CORDIAL_INSETS_FIELD(right);
        CORDIAL_INSETS_FIELD(bottom);
#undef CORDIAL_INSETS_FIELD
    }
};

} // namespace cordial
