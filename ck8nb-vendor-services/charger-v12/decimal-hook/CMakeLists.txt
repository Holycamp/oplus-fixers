cmake_minimum_required(VERSION 3.22)
project(oplus_decimal_hook LANGUAGES C CXX ASM)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_C_STANDARD 11)

include(FetchContent)

# 1. ByteHook (PLT/GOT hook for selinux_android_setcontext in libandroid_runtime.so)
set(BYTEHOOK_BUILD_SHARED OFF CACHE BOOL "" FORCE)
FetchContent_Declare(
    bytehook
    GIT_REPOSITORY https://github.com/bytedance/bhook.git
    GIT_TAG        v1.0.10
    GIT_SHALLOW    TRUE
)

# 2. Dobby (AArch64 inline hook backend for LSPlant)
set(DOBBY_DEBUG OFF CACHE BOOL "" FORCE)
set(DOBBY_GENERATE_SHARED OFF CACHE BOOL "" FORCE)
set(Plugin.SymbolResolver OFF CACHE BOOL "" FORCE)
set(Plugin.ImportTableReplace OFF CACHE BOOL "" FORCE)
set(Plugin.Android.BionicLinkerUtil OFF CACHE BOOL "" FORCE)
FetchContent_Declare(
    dobby
    GIT_REPOSITORY https://github.com/jmpews/Dobby.git
    GIT_TAG        master
    GIT_SHALLOW    TRUE
)

# 3. LSPlant (ART method hooking framework, Android 10-17 / API 29-37)
set(LSPLANT_BUILD_SHARED OFF CACHE BOOL "" FORCE)
FetchContent_Declare(
    lsplant
    GIT_REPOSITORY https://github.com/LSPosed/LSPlant.git
    GIT_TAG        master
    GIT_SHALLOW    TRUE
)

FetchContent_MakeAvailable(bytehook dobby lsplant)

add_library(oplus_decimal_hook SHARED
    src/elf_art_resolver.cpp
    src/decimal_hook_core.cpp
    src/rom_entry.cpp
)

target_include_directories(oplus_decimal_hook PRIVATE
    ${CMAKE_CURRENT_SOURCE_DIR}/src
    ${bytehook_SOURCE_DIR}/bytehook/src/main/cpp/include
    ${dobby_SOURCE_DIR}/include
    ${lsplant_SOURCE_DIR}/lsplant/src/main/jni/include
)

target_compile_options(oplus_decimal_hook PRIVATE
    -O2
    -fvisibility=hidden
    -Wall
    -Wextra
    -Wno-unused-parameter
)

target_link_options(oplus_decimal_hook PRIVATE
    -Wl,--exclude-libs,ALL
    -Wl,--gc-sections
    -Wl,-z,max-page-size=16384
)

target_link_libraries(oplus_decimal_hook PRIVATE
    lsplant_static
    dobby_static
    bytehook_static
    log
    dl
)
