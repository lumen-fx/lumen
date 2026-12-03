# Lumen C++ SDK: the header-only INTERFACE target `lumen::cpp`.
#
# From a project that sits beside the SDK:
#     add_subdirectory(path/to/public/lumenui/cpp lumen_cpp)
#     target_link_libraries(myapp PRIVATE lumen::cpp)
#
# From an installed SDK:
#     find_package(lumen-cpp CONFIG REQUIRED)
#     target_link_libraries(myapp PRIVATE lumen::cpp)
#
# lumen::cpp carries the include paths for <lumen.hpp>, the generated
# <lumen_<module>.hpp> headers and the C ABI headers, plus the Lumen
# library itself. The library comes from LUMEN_LIB_DIR (a CMake cache
# variable or an environment variable naming the directory that holds
# liblumen.so, liblumen.dylib, or lumen.dll with lumen.lib); without it,
# from pkg-config's `lumen`. An executable linked against a library from
# LUMEN_LIB_DIR gets that directory as its build RPATH, so it runs from the
# build tree as is.

cmake_minimum_required(VERSION 3.20)
project(lumen_cpp LANGUAGES CXX VERSION 0.4.0)

set(LUMEN_C_HEADER_DIR "${CMAKE_CURRENT_SOURCE_DIR}/../../../include"
    CACHE PATH "Directory holding the Lumen C ABI headers lumen.h and lumen_simple.h")

if(NOT LUMEN_LIB_DIR AND DEFINED ENV{LUMEN_LIB_DIR})
    set(LUMEN_LIB_DIR "$ENV{LUMEN_LIB_DIR}")
endif()
set(LUMEN_LIB_DIR "${LUMEN_LIB_DIR}"
    CACHE PATH "Directory holding the Lumen shared library; empty means pkg-config")

add_library(lumen_cpp INTERFACE)
add_library(lumen::cpp ALIAS lumen_cpp)
# Exported as lumen::cpp too, so both ways of consuming the SDK name it alike.
set_target_properties(lumen_cpp PROPERTIES EXPORT_NAME cpp)
target_compile_features(lumen_cpp INTERFACE cxx_std_17)
target_include_directories(lumen_cpp INTERFACE
    $<BUILD_INTERFACE:${CMAKE_CURRENT_SOURCE_DIR}/include>
    $<BUILD_INTERFACE:${LUMEN_C_HEADER_DIR}>
    $<INSTALL_INTERFACE:include>)

find_package(PkgConfig QUIET)

if(LUMEN_LIB_DIR)
    if(NOT TARGET lumen::lumen)
        add_library(lumen::lumen SHARED IMPORTED GLOBAL)
        if(WIN32)
            set(_lumen_dll "${LUMEN_LIB_DIR}/lumen.dll")
            set(_lumen_implib "${LUMEN_LIB_DIR}/lumen.lib")
            if(NOT EXISTS "${_lumen_dll}" OR NOT EXISTS "${_lumen_implib}")
                message(FATAL_ERROR "lumen::cpp: LUMEN_LIB_DIR=${LUMEN_LIB_DIR} holds no lumen.dll and lumen.lib")
            endif()
            set_target_properties(lumen::lumen PROPERTIES
                IMPORTED_LOCATION "${_lumen_dll}"
                IMPORTED_IMPLIB "${_lumen_implib}")
        else()
            if(APPLE)
                set(_lumen_lib "${LUMEN_LIB_DIR}/liblumen.dylib")
            else()
                set(_lumen_lib "${LUMEN_LIB_DIR}/liblumen.so")
            endif()
            if(NOT EXISTS "${_lumen_lib}")
                message(FATAL_ERROR "lumen::cpp: LUMEN_LIB_DIR=${LUMEN_LIB_DIR} holds no ${_lumen_lib}")
            endif()
            # A cargo-built library carries no SONAME; without this the linker
            # records its absolute path instead of liblumen.so.
            set_target_properties(lumen::lumen PROPERTIES
                IMPORTED_LOCATION "${_lumen_lib}"
                IMPORTED_NO_SONAME TRUE)
        endif()
    endif()
    # The installed package finds the library through pkg-config instead;
    # see lumen-cpp-config.cmake below.
    target_link_libraries(lumen_cpp INTERFACE
        $<BUILD_INTERFACE:lumen::lumen>
        $<INSTALL_INTERFACE:PkgConfig::LUMEN_FFI>)
    message(STATUS "lumen::cpp: linking the Lumen library from ${LUMEN_LIB_DIR}")
else()
    if(PkgConfig_FOUND)
        pkg_check_modules(LUMEN_FFI QUIET IMPORTED_TARGET GLOBAL lumen)
    endif()
    if(NOT LUMEN_FFI_FOUND)
        message(FATAL_ERROR
            "lumen::cpp: cannot find the Lumen library. Set LUMEN_LIB_DIR to the directory "
            "holding it (for a cargo build, <target-dir>/debug), or install lumen.pc for pkg-config.")
    endif()
    target_link_libraries(lumen_cpp INTERFACE PkgConfig::LUMEN_FFI)
    message(STATUS "lumen::cpp: linking the Lumen library through pkg-config (lumen ${LUMEN_FFI_VERSION})")
endif()

# ---- install ---------------------------------------------------------

include(GNUInstallDirs)
include(CMakePackageConfigHelpers)

file(GLOB _lumen_sdk_headers "${CMAKE_CURRENT_SOURCE_DIR}/include/lumen*.hpp")
install(FILES
        ${_lumen_sdk_headers}
        "${LUMEN_C_HEADER_DIR}/lumen.h"
        "${LUMEN_C_HEADER_DIR}/lumen_simple.h"
        DESTINATION ${CMAKE_INSTALL_INCLUDEDIR})

install(TARGETS lumen_cpp EXPORT lumen-cpp-targets)
install(EXPORT lumen-cpp-targets
        FILE lumen-cpp-targets.cmake
        NAMESPACE lumen::
        DESTINATION ${CMAKE_INSTALL_LIBDIR}/cmake/lumen-cpp)

file(WRITE "${CMAKE_CURRENT_BINARY_DIR}/lumen-cpp-config.cmake.in"
[=[
@PACKAGE_INIT@
include(CMakeFindDependencyMacro)
find_dependency(PkgConfig)
if(NOT TARGET PkgConfig::LUMEN_FFI)
    pkg_check_modules(LUMEN_FFI REQUIRED IMPORTED_TARGET lumen)
endif()
include("${CMAKE_CURRENT_LIST_DIR}/lumen-cpp-targets.cmake")
]=])

configure_package_config_file(
    "${CMAKE_CURRENT_BINARY_DIR}/lumen-cpp-config.cmake.in"
    "${CMAKE_CURRENT_BINARY_DIR}/lumen-cpp-config.cmake"
    INSTALL_DESTINATION ${CMAKE_INSTALL_LIBDIR}/cmake/lumen-cpp)

write_basic_package_version_file(
    "${CMAKE_CURRENT_BINARY_DIR}/lumen-cpp-config-version.cmake"
    VERSION ${PROJECT_VERSION}
    COMPATIBILITY SameMinorVersion)

install(FILES
        "${CMAKE_CURRENT_BINARY_DIR}/lumen-cpp-config.cmake"
        "${CMAKE_CURRENT_BINARY_DIR}/lumen-cpp-config-version.cmake"
        DESTINATION ${CMAKE_INSTALL_LIBDIR}/cmake/lumen-cpp)
