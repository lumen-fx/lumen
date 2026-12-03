# The expose example: an app directory that is also a CMake project.
#
#     cmake -S . -B build -DLUMEN_LIB_DIR=<directory holding liblumen>
#     cmake --build build
#     ./build/expose
#
# The program finds this directory's lumen.toml by walking up from build/.

cmake_minimum_required(VERSION 3.20)
project(lumen_example_expose LANGUAGES CXX)

add_subdirectory(../.. lumen_cpp)

add_executable(expose main.cpp)
target_link_libraries(expose PRIVATE lumen::cpp)
