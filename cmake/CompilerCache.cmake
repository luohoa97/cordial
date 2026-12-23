# Compiler caches for the native subtree: ccache if it is installed, else
# sccache, else nothing.
#
# Both tools take the same `cache compiler args...` shape, and CMake carries
# CMAKE_<LANG>_COMPILER_LAUNCHER into every target below the directory that
# sets it -- the bionic linker and dynarmic included -- so this is one file
# rather than a flag repeated on each add_subdirectory.
#
# Neither tool is a build requirement. When neither is on PATH the launchers
# are set to the empty string and the compile lines are exactly what they were
# before this file existed. That matters for the Flatpak, the Nix build and
# every distro package, none of which install a cache; and it is why the
# launcher is set unconditionally instead of only when found: a CMakeCache.txt
# left by a configure that had a cache must not keep naming a tool that has
# since been removed.
#
# ccache first where both exist. On a local disk it is the faster of the two
# for C and C++, and sccache is the one people point RUSTC_WRAPPER at, so the
# two caches divide by language rather than race for the same translation
# units.
#
# A launcher you name yourself in CMAKE_C_COMPILER_LAUNCHER or
# CMAKE_CXX_COMPILER_LAUNCHER, CMake's own environment variables for this,
# wins over discovery; an earlier version overwrote them and only honoured a
# Cordial-specific variable. They are read from the environment on every
# configure because that is the only way to reach CMake through cargo, and
# CMake itself reads them only on the first configure of a build directory.
# CORDIAL_COMPILER_CACHE=off turns discovery off without changing the
# compiler, which is the control arm of the measurement in docs/adr/ADR-067.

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
