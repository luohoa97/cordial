#pragma once

/// `androidx.core.graphics.Insets`, in a header so a hook can *return* it: a
/// `shared_ptr<Object>` hook silently fails to bind to
/// `()Landroidx/core/graphics/Insets;`.
///
/// Zero on every edge is correct, Cordial's window having no system bars or
/// cutout. The fields are registered too: an unresolved field is not one that
/// reads zero.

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
        // Spelled out: each .cpp has a private `to_jni`, and a third copy is
        // worse than the call.
        jnivm::JNITypes<std::shared_ptr<Insets>>::ToJNIType(env, p);
        return p;
    }

    /// Make the class known without hooking anything on it.
    ///
    /// **Order matters.** `jni_shim.cpp` registers GameActivity first, and
    /// deriving `getWaterfallInsets`' descriptor without this class throws across
    /// Rust's `extern "C"`, killing the process after `JNI_OnLoad` with no class
    /// named. Separate from `Register`, which must run exactly once.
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
