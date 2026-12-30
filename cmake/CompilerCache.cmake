# Compiler caches for the native subtree: ccache if installed, else sccache, else nothing.
#
# CMAKE_<LANG>_COMPILER_LAUNCHER carries into every target below this directory, the bionic linker
# and dynarmic included.
#
# Neither tool is a build requirement, and the launcher is set even when neither is found, so a
# CMakeCache.txt cannot keep naming a tool that has been removed. ccache comes first: it is faster
# for C and C++ on a local disk, and sccache is what RUSTC_WRAPPER usually points at.
#
# A launcher you name in CMAKE_C_COMPILER_LAUNCHER or CMAKE_CXX_COMPILER_LAUNCHER wins over
# discovery. Both are read from the environment on every configure, because that is the only way to
# reach CMake through cargo and CMake reads them only on a build directory's first one.
# CORDIAL_COMPILER_CACHE=off turns discovery off (docs/adr/ADR-067).

if(DEFINED ENV{CMAKE_C_COMPILER_LAUNCHER} AND DEFINED ENV{CMAKE_CXX_COMPILER_LAUNCHER})
  set(CMAKE_C_COMPILER_LAUNCHER "$ENV{CMAKE_C_COMPILER_LAUNCHER}")
  set(CMAKE_CXX_COMPILER_LAUNCHER "$ENV{CMAKE_CXX_COMPILER_LAUNCHER}")
  message(STATUS "cordial: native compiler cache: yours (CMAKE_<LANG>_COMPILER_LAUNCHER)")
  return()
endif()

set(_cordial_native_cache "")

if(NOT DEFINED ENV{CORDIAL_COMPILER_CACHE} OR NOT "$ENV{CORDIAL_COMPILER_CACHE}" STREQUAL "off")
  # Copied out of the cache before it is cleared: find_program() caches its
  # answer, and a cached absolute path is exactly the stale launcher the
  # comment above says this must not keep.
  find_program(_cordial_ccache ccache)
  find_program(_cordial_sccache sccache)
  if(_cordial_ccache)
    # ccache fails the compile when it cannot write its cache directory (a
    # read-only home, a sandbox), so compile one line through it before
    # trusting it with the tree.
    set(_cordial_probe "${CMAKE_CURRENT_BINARY_DIR}/ccache-probe.c")
    file(WRITE "${_cordial_probe}" "int cordial_ccache_probe;\n")
    execute_process(
      COMMAND "${_cordial_ccache}" "${CMAKE_C_COMPILER}" -c "${_cordial_probe}" -o "${_cordial_probe}.o"
      RESULT_VARIABLE _cordial_probe_result OUTPUT_QUIET ERROR_QUIET)
    if(NOT _cordial_probe_result EQUAL 0)
      message(STATUS "cordial: ccache is installed but cannot compile, ignoring it")
      set(_cordial_ccache "")
    endif()
  endif()
  if(_cordial_ccache)
    set(_cordial_native_cache "${_cordial_ccache}")
  elseif(_cordial_sccache)
    # sccache fails the compile when its server cannot be reached (a stale
    # one from an older version, its port taken, an unwritable cache dir)
    # unless told to fall back, and installed-but-broken has to build the same
    # as not installed.
    set(_cordial_native_cache
        "${CMAKE_COMMAND};-E;env;SCCACHE_IGNORE_SERVER_IO_ERROR=1;${_cordial_sccache}")
  endif()
  unset(_cordial_ccache CACHE)
  unset(_cordial_sccache CACHE)
endif()

set(CMAKE_C_COMPILER_LAUNCHER "${_cordial_native_cache}")
set(CMAKE_CXX_COMPILER_LAUNCHER "${_cordial_native_cache}")
# Only one named: it wins for its own language, and discovery answers for the
# other.
foreach(_cordial_lang C CXX)
  if(DEFINED ENV{CMAKE_${_cordial_lang}_COMPILER_LAUNCHER})
    set(CMAKE_${_cordial_lang}_COMPILER_LAUNCHER "$ENV{CMAKE_${_cordial_lang}_COMPILER_LAUNCHER}")
    message(STATUS "cordial: native compiler cache for ${_cordial_lang}: yours")
  endif()
endforeach()

if(_cordial_native_cache)
  message(STATUS "cordial: native compiler cache: ${_cordial_native_cache}")
else()
  message(STATUS "cordial: native compiler cache: none")
endif()
