cmake_minimum_required(VERSION 3.22)
project(oplus_decimal_hook LANGUAGES C CXX)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_C_STANDARD 11)

if(NOT DOBBY_LIB OR NOT DOBBY_INCLUDE_DIR)
    message(FATAL_ERROR "DOBBY_LIB and DOBBY_INCLUDE_DIR must be provided by build.sh")
endif()
if(NOT LSPLANT_LIB OR NOT LSPLANT_INCLUDE_DIR)
    message(FATAL_ERROR "LSPLANT_LIB and LSPLANT_INCLUDE_DIR must be provided by build.sh")
endif()

add_library(oplus_decimal_hook SHARED
    src/elf_art_resolver.cpp
    src/decimal_hook_core.cpp
    src/rom_entry.cpp
)

target_include_directories(oplus_decimal_hook PRIVATE
    ${CMAKE_CURRENT_SOURCE_DIR}/src
    ${DOBBY_INCLUDE_DIR}
    ${LSPLANT_INCLUDE_DIR}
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
    ${LSPLANT_LIB}
    ${DOBBY_LIB}
    log
    dl
)
