// `android.content.SharedPreferences`, kept in files of Cordial's own.

#include <jnivm.h>
#include "cordial_log.h"

#include <cerrno>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <fstream>
#include <map>
#include <memory>
#include <mutex>
#include <string>
#include <sys/stat.h>
#include <unistd.h>
#include <vector>

namespace cordial {

using jnivm::ENV;
using jnivm::Object;
using String = jnivm::String;

/// `android.content.SharedPreferences` and its `Editor`.
///
/// One file per preference name under the working directory, which is per
/// profile (ADR-012). The format is Cordial's own, one type-tagged record per
/// line with the value newline-escaped:
///
/// ```text S<TAB>key<TAB>value ```
class SharedPreferences : public Object {
public:
    static std::string escape(const std::string& v) {
        std::string out;
        for (char c : v) {
            if (c == '\n') { out += "\\n"; }
            else if (c == '\\') { out += "\\\\"; }
            else { out += c; }
        }
        return out;
    }
    static std::string unescape(const std::string& v) {
        std::string out;
        for (size_t i = 0; i < v.size(); ++i) {
            if (v[i] == '\\' && i + 1 < v.size()) {
                out += (v[++i] == 'n') ? '\n' : v[i];
            } else {
                out += v[i];
            }
        }
        return out;
    }

    std::string name;
    std::map<std::string, std::string> values;
    std::mutex lock;

    /// Relative to the working directory, **not** `files_dir()`: the client runs
    /// in the profile's directory, so preferences follow the profile.
    ///
    /// The engine passes a full path: the basename keeps the file readable and a
    /// digest of the whole string stops two equal basenames colliding.
    std::string path() const {
        ::mkdir("shared_prefs", 0700);
        std::string base = name;
        auto slash = base.find_last_of('/');
        if (slash != std::string::npos) base = base.substr(slash + 1);
        std::string safe;
        for (char c : base) {
            safe += (std::isalnum(static_cast<unsigned char>(c)) || c == '.' || c == '_' || c == '-')
                        ? c : '_';
        }
        if (safe.empty()) safe = "prefs";
        // FNV-1a over the full name. Not security, just collision avoidance.
        uint64_t h = 1469598103934665603ULL;
        for (unsigned char c : name) { h ^= c; h *= 1099511628211ULL; }
        char digest[9];
        snprintf(digest, sizeof digest, "%08x", static_cast<unsigned>(h & 0xffffffffu));
        return "shared_prefs/" + safe + "-" + digest + ".prefs";
    }

    void load() {
        // `getline`, not a fixed buffer: a value is as long as the engine made
        // it, and a split line loads as a cut value.
        std::ifstream f(path());
        for (std::string s; std::getline(f, s);) {
            auto a = s.find('\t');
            if (a == std::string::npos) continue;
            auto b = s.find('\t', a + 1);
            if (b == std::string::npos) continue;
            values[s.substr(a + 1, b - a - 1)] = unescape(s.substr(b + 1));
        }
    }

    /// Written whole and renamed over the old file, since the engine reads its
    /// own state back from it. Only a temporary file written in full may replace
    /// it: unchecked, a full disk renamed an empty file over every preference.
    bool save() {
        const std::string target = path(), tmp = target + ".tmp";
        FILE* f = fopen(tmp.c_str(), "we");
        bool ok = f != nullptr;
        if (f) {
            for (auto& [k, v] : values) {
                fprintf(f, "S\t%s\t%s\n", k.c_str(), escape(v).c_str());
            }
            // What is still buffered fails only at `fclose`, what was already
            // flushed only in `ferror`.
            ok = !ferror(f);
            ok = fclose(f) == 0 && ok;
            ok = ok && rename(tmp.c_str(), target.c_str()) == 0;
        }
        if (!ok) {
            cordial_logf(CORDIAL_LOG_WARN, "prefs", "could not save %s: %s", target.c_str(),
                         strerror(errno));
            unlink(tmp.c_str());
        }
        return ok;
    }
};

/// Returned by `SharedPreferences.edit()`. Android's editor stages changes and
/// applies them on `apply`/`commit`; this does the same rather than writing
/// through, because the engine batches and a write-through would fsync per key.
class SharedPreferencesEditor : public Object {
public:
    std::shared_ptr<SharedPreferences> owner;
    std::map<std::string, std::string> staged;
    std::vector<std::string> removed;
    bool clear_all = false;

    // Returned by every put/remove/clear so the engine can chain them, exactly
    // as Android's Editor does. libjnivm converts a `shared_ptr` return value
    // itself, so there is no `to_jni` here and must not be.
    std::shared_ptr<SharedPreferencesEditor> self(ENV*) {
        return std::static_pointer_cast<SharedPreferencesEditor>(shared_from_this());
    }
    std::shared_ptr<SharedPreferencesEditor> putString(ENV* env, std::shared_ptr<String> k,
                                                       std::shared_ptr<String> v) {
        if (k) staged[*k] = v ? std::string(*v) : std::string();
        return self(env);
    }
    std::shared_ptr<SharedPreferencesEditor> putInt(ENV* env, std::shared_ptr<String> k, jint v) {
        if (k) staged[*k] = std::to_string(v);
        return self(env);
    }
    std::shared_ptr<SharedPreferencesEditor> putLong(ENV* env, std::shared_ptr<String> k, jlong v) {
        if (k) staged[*k] = std::to_string(static_cast<long long>(v));
        return self(env);
    }
    std::shared_ptr<SharedPreferencesEditor> putFloat(ENV* env, std::shared_ptr<String> k, jfloat v) {
        if (k) staged[*k] = std::to_string(v);
        return self(env);
    }
    std::shared_ptr<SharedPreferencesEditor> putBoolean(ENV* env, std::shared_ptr<String> k,
                                                        jboolean v) {
        if (k) staged[*k] = v ? "true" : "false";
        return self(env);
    }
    std::shared_ptr<SharedPreferencesEditor> remove(ENV* env, std::shared_ptr<String> k) {
        if (k) removed.push_back(*k);
        return self(env);
    }
    std::shared_ptr<SharedPreferencesEditor> clear(ENV* env) {
        clear_all = true;
        return self(env);
    }
    /// The changes reach the in-memory store whether or not the disk takes
    /// them, as on Android, so the next save writes them again.
    bool flush() {
        if (!owner) return false;
        std::lock_guard<std::mutex> g(owner->lock);
        if (clear_all) owner->values.clear();
        for (auto& k : removed) owner->values.erase(k);
        for (auto& [k, v] : staged) owner->values[k] = v;
        staged.clear();
        removed.clear();
        clear_all = false;
        return owner->save();
    }
    /// Android's `apply` reports no failure to its caller, so there is only the
    /// log line `save` writes.
    void apply(ENV*) { flush(); }
    /// `commit` returns whether the write happened. It is written to disk
    /// synchronously here, so the answer is the write's own, and false when
    /// there is no store behind the editor at all.
    jboolean commitEditor(ENV*) { return flush() ? JNI_TRUE : JNI_FALSE; }

    static void Register(ENV* env) {
        env->GetClass<SharedPreferencesEditor>("android/content/SharedPreferences$Editor");
        auto c = env->GetClass("android/content/SharedPreferences$Editor");
        c->HookInstanceFunction(env, "putString", &SharedPreferencesEditor::putString);
        c->HookInstanceFunction(env, "putInt", &SharedPreferencesEditor::putInt);
        c->HookInstanceFunction(env, "putLong", &SharedPreferencesEditor::putLong);
        c->HookInstanceFunction(env, "putFloat", &SharedPreferencesEditor::putFloat);
        c->HookInstanceFunction(env, "putBoolean", &SharedPreferencesEditor::putBoolean);
        c->HookInstanceFunction(env, "remove", &SharedPreferencesEditor::remove);
        c->HookInstanceFunction(env, "clear", &SharedPreferencesEditor::clear);
        c->HookInstanceFunction(env, "apply", &SharedPreferencesEditor::apply);
        c->HookInstanceFunction(env, "commit", &SharedPreferencesEditor::commitEditor);
    }
};

/// The getters, and the `edit()` that hands out the editor above.
class SharedPreferencesImpl {
public:
    static std::shared_ptr<SharedPreferencesEditor> edit(ENV*, SharedPreferences* self) {
        auto e = std::make_shared<SharedPreferencesEditor>();
        e->owner = std::static_pointer_cast<SharedPreferences>(self->shared_from_this());
        return e;
    }
    static std::shared_ptr<String> getString(ENV*, SharedPreferences* self,
                                             std::shared_ptr<String> k,
                                             std::shared_ptr<String> fallback) {
        std::lock_guard<std::mutex> g(self->lock);
        auto it = k ? self->values.find(*k) : self->values.end();
        if (it == self->values.end()) return fallback;
        return std::make_shared<String>(it->second);
    }
    static jint getInt(ENV*, SharedPreferences* self, std::shared_ptr<String> k, jint fallback) {
        std::lock_guard<std::mutex> g(self->lock);
        auto it = k ? self->values.find(*k) : self->values.end();
        if (it == self->values.end()) return fallback;
        try { return std::stoi(it->second); } catch (...) { return fallback; }
    }
    static jlong getLong(ENV*, SharedPreferences* self, std::shared_ptr<String> k, jlong fallback) {
        std::lock_guard<std::mutex> g(self->lock);
        auto it = k ? self->values.find(*k) : self->values.end();
        if (it == self->values.end()) return fallback;
        try { return std::stoll(it->second); } catch (...) { return fallback; }
    }
    static jfloat getFloat(ENV*, SharedPreferences* self, std::shared_ptr<String> k,
                           jfloat fallback) {
        std::lock_guard<std::mutex> g(self->lock);
        auto it = k ? self->values.find(*k) : self->values.end();
        if (it == self->values.end()) return fallback;
        try { return std::stof(it->second); } catch (...) { return fallback; }
    }
    static jboolean getBoolean(ENV*, SharedPreferences* self, std::shared_ptr<String> k,
                               jboolean fallback) {
        std::lock_guard<std::mutex> g(self->lock);
        auto it = k ? self->values.find(*k) : self->values.end();
        if (it == self->values.end()) return fallback;
        return it->second == "true" ? JNI_TRUE : JNI_FALSE;
    }
    static jboolean contains(ENV*, SharedPreferences* self, std::shared_ptr<String> k) {
        std::lock_guard<std::mutex> g(self->lock);
        return (k && self->values.count(*k)) ? JNI_TRUE : JNI_FALSE;
    }

    static void Register(ENV* env) {
        env->GetClass<SharedPreferences>("android/content/SharedPreferences");
        auto c = env->GetClass("android/content/SharedPreferences");
        c->HookInstanceFunction(env, "edit", &SharedPreferencesImpl::edit);
        c->HookInstanceFunction(env, "getString", &SharedPreferencesImpl::getString);
        c->HookInstanceFunction(env, "getInt", &SharedPreferencesImpl::getInt);
        c->HookInstanceFunction(env, "getLong", &SharedPreferencesImpl::getLong);
        c->HookInstanceFunction(env, "getFloat", &SharedPreferencesImpl::getFloat);
        c->HookInstanceFunction(env, "getBoolean", &SharedPreferencesImpl::getBoolean);
        c->HookInstanceFunction(env, "contains", &SharedPreferencesImpl::contains);
    }
};

/// One store per name for the process's lifetime, which is what Android
/// guarantees: two `getSharedPreferences("x", …)` calls return the same
/// instance, so a write through one is visible to the other without a reload.
static std::shared_ptr<SharedPreferences> prefs_named(ENV*, const std::string& name) {
    static std::mutex reg_lock;
    static std::map<std::string, std::shared_ptr<SharedPreferences>> registry;
    std::lock_guard<std::mutex> g(reg_lock);
    auto it = registry.find(name);
    if (it != registry.end()) {
        return it->second;
    }
    auto p = std::make_shared<SharedPreferences>();
    p->name = name;
    p->load();
    registry[name] = p;
    return p;
}

/// Test hooks for cordial-linker-sys: one `commit()` through the shared store,
/// and the length a value has when a fresh process would read it off disk.
extern "C" int cordial_prefs_test_commit(const char* name, const char* key, const char* value) {
    auto e = std::make_shared<SharedPreferencesEditor>();
    e->owner = prefs_named(nullptr, name);
    e->staged[key] = value;
    return e->commitEditor(nullptr);
}
extern "C" size_t cordial_prefs_test_length_on_disk(const char* name, const char* key) {
    SharedPreferences fresh;
    fresh.name = name;
    fresh.load();
    return fresh.values[key].size();
}

/// `Context.getSharedPreferences(String, int)`.
///
/// The mode is ignored: every value describes multi-process sharing, and one
/// instance per profile holds an `flock`, so there is no second process.
static std::shared_ptr<SharedPreferences> context_get_shared_preferences(
    ENV* env, Object*, std::shared_ptr<String> name, jint) {
    return prefs_named(env, name ? std::string(*name) : std::string("default"));
}

void register_shared_preferences(ENV* env) {
    SharedPreferencesEditor::Register(env);
    SharedPreferencesImpl::Register(env);
    // Hooked on all three: the engine resolves against `android/content/Context`
    // but calls on whatever it holds, including the `Activity` or the
    // `Application` from `platform_classes.cpp`, and libjnivm does not look for
    // a hook under another class's name.
    for (const char* klass :
         {"android/content/Context", "android/app/Activity", "android/app/Application"}) {
        env->GetClass<Object>(klass);
        env->GetClass(klass)->HookInstanceFunction(env, "getSharedPreferences",
                                                   &context_get_shared_preferences);
    }
    // Put `jnivm::Object` back where `VM::VM` left it, and do not remove this.
    // libjnivm keeps ONE class per C++ type (keyed by `typeid`) and
    // `GetClass<T>(name)` overwrites it, so every later hook taking an `Object`
    // would be described with the last class above and silently never match.
    // See docs/analysis/flag-init.md §40.
    env->GetClass<Object>("java/lang/Object");
}

} // namespace cordial
