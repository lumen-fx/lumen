# The todo example: an app directory that is also a CMake project.
#
#     cmake -S . -B build -DLUMEN_LIB_DIR=<directory holding liblumen>
#     cmake --build build
#     ./build/todo
#
# The program finds this directory's lumen.toml by walking up from build/.

cmake_minimum_required(VERSION 3.20)
project(lumen_example_todo LANGUAGES CXX)

add_subdirectory(../.. lumen_cpp)

add_executable(todo main.cpp)
target_link_libraries(todo PRIVATE lumen::cpp)
