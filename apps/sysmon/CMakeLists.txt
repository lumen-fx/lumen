# Lumen sysmon: a system monitor on the Lumen C++ SDK.
#
#     cmake -S . -B build -DLUMEN_LIB_DIR=<directory holding liblumen>
#     cmake --build build
#     ./build/sysmon
#
# LUMEN_LIB_DIR may also come from the environment; without it the SDK
# looks the library up through pkg-config. The program finds this
# directory's lumen.toml by walking up from build/.

cmake_minimum_required(VERSION 3.20)
project(sysmon LANGUAGES CXX)

add_subdirectory(../../public/lumenui/cpp lumen_cpp)

add_executable(sysmon src/main.cpp)
target_link_libraries(sysmon PRIVATE lumen::cpp)
