use std::path::PathBuf;

include!("../../patches/apply.rs");

fn main() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().expect("workspace root");
    let native = root.join("native");

    if !root.join("third_party/mcpelauncher-linker/bionic/linker/linker.cpp").exists() {
        panic!(
            "third_party/mcpelauncher-linker is not checked out.\n\
             Run: git submodule update --init --recursive"
        );
    }

    // The loader patches that change behaviour rather than add a trace: 0005
    // relocates a RELR-packed library, and 0006 (made against 0005, so applied
    // after it) links the Quest build's arm64 objects for the translator. See
    // patches/README.md, and patches/apply.rs for the overlay under OUT_DIR.
    let linker = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("mcpelauncher-linker");
    patched_overlay(
        &root.join("third_party/mcpelauncher-linker"),
        "bionic",
        &linker,
        &root.join("patches"),
        &["0005-parse-relr-dynamic-tags", "0006-link-guest-arch-objects"],
    );

    // 0009 lets libjnivm say which Java member it did not have without its
    // trace, which is too slow for a build anybody plays. 0010 keeps each
    // thread's JNIEnv table usable as long as the engine holds a pointer to it.
    // 0011 takes the class's lock to add a method it did not have. 0012 locks
    // vm->classes during InternalFindClass so ENV::GetClass cannot race
    // FindClass when JNI_DEBUG is off.
    let jnivm = linker.with_file_name("libjnivm");
    patched_overlay(
        &root.join("third_party/libjnivm"),
        "",
        &jnivm,
        &root.join("patches"),
        &[
            "0009-libjnivm-say-what-was-not-found",
            "0010-libjnivm-keep-envs",
            "0011-libjnivm-lock-method-appends",
            "0012-libjnivm-lock-class-lookup",
        ],
    );

    // Fedora 44's aarch64 kernel headers use `__u128` and bionic's `linux/types.h`
    // shadows the host's without defining it, which fails linker.cpp. It is
    // supplied only where the host header names it.
    let host_wants_u128 = cfg!(target_arch = "aarch64")
        && ["/usr/include/asm/sigcontext.h", "/usr/include/aarch64-linux-gnu/asm/sigcontext.h"]
            .iter()
            .any(|f| std::fs::read_to_string(f).is_ok_and(|t| t.contains("__u128")));

    // AOSP bionic does not build with GCC; see docs/base-evaluation.md §2.1.
    let mut config = cmake::Config::new(&native);
    if host_wants_u128 {
        config.cflag("-D__u128=__uint128_t").cxxflag("-D__u128=__uint128_t");
    }
    let dst = config
        .define("CMAKE_C_COMPILER", "clang")
        .define("CMAKE_CXX_COMPILER", "clang++")
        .define("CMAKE_BUILD_TYPE", "Release")
        .define("CORDIAL_LINKER_DIR", &linker)
        .define("CORDIAL_JNIVM_DIR", &jnivm)
        // `CORDIAL_JNI_DEBUG=1 cargo build` enables libjnivm's namespace tree
        // for `--dump-classes`; off by default so `InternalFindClass` uses an
        // O(1) map lookup (guarded by patches/0012) instead of splitting paths
        // and linearly scanning namespaces.
        .define(
            "CORDIAL_JNI_DEBUG",
            if std::env::var_os("CORDIAL_JNI_DEBUG").is_some_and(|v| v != "0") { "ON" } else { "OFF" },
        )
        // `CORDIAL_JNI_TRACE=1 cargo build` makes libjnivm log every JNI call it
        // answers, for taking an inventory. It is far too slow to play with. Missing
        // Java members are reported in every build by patches/0009.
        .define(
            "CORDIAL_JNI_TRACE",
            if std::env::var_os("CORDIAL_JNI_TRACE").is_some_and(|v| v != "0") { "ON" } else { "OFF" },
        )
        .build();

    println!("cargo:rustc-link-search=native={}/lib", dst.display());
    println!("cargo:rustc-link-lib=static=cordial_linker_shim");
    println!("cargo:rustc-link-lib=static=cordial_jni_shim");
    println!("cargo:rustc-link-lib=static=cordial_liblog");
    println!("cargo:rustc-link-lib=static=jnivm");
    // After jnivm: it is jnivm that references `Log::debug`, and a static
    // archive only satisfies symbols from archives listed after it.
    println!("cargo:rustc-link-lib=static=logger");
    println!("cargo:rustc-link-lib=static=linker");
    println!("cargo:rustc-link-lib=dylib=stdc++");
    println!("cargo:rustc-link-lib=dylib=z");
    println!("cargo:rustc-link-lib=dylib=dl");
    println!("cargo:rustc-link-lib=dylib=pthread");

    println!("cargo:rerun-if-env-changed=CORDIAL_JNI_DEBUG");
    println!("cargo:rerun-if-env-changed=CORDIAL_JNI_TRACE");

    // Watch the whole native tree, not a hand-maintained list. A file missing
    // from a list is not a build error: Cargo does not re-run this script and links
    // the stale object, which looks like code that compiled and had no effect.
    for entry in std::fs::read_dir(&native).expect("native/ is readable") {
        let path = entry.expect("readable dir entry").path();
        println!("cargo:rerun-if-changed={}", path.display());
    }

    // The ported loader and libjnivm too, or an edit there links the previous
    // static archive. Cargo watches a directory recursively.
    for dir in [
        "third_party/mcpelauncher-linker/bionic/linker",
        "third_party/mcpelauncher-linker/bionic/libdl",
        "third_party/libjnivm/src",
        "third_party/libjnivm/include",
    ] {
        let path = root.join(dir);
        if path.exists() {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }

    // native/CMakeLists.txt includes cmake/CompilerCache.cmake, which reads these
    // variables. Unwatched, changing them never reconfigures CMake.
    println!("cargo:rerun-if-changed={}", root.join("cmake").display());
    println!("cargo:rerun-if-env-changed=CORDIAL_COMPILER_CACHE");
    println!("cargo:rerun-if-env-changed=CMAKE_C_COMPILER_LAUNCHER");
    println!("cargo:rerun-if-env-changed=CMAKE_CXX_COMPILER_LAUNCHER");
}
