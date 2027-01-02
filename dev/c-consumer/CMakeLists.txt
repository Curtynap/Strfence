# Smallest realistic CMake consumer of the installed strfence C FFI package.
#
#     cmake -S dev/c-consumer -B build -DCMAKE_PREFIX_PATH=<install prefix>
#     cmake --build build --config Release
#
# dev/install_c_bindings.py --verify drives exactly these commands after
# installing, so the package metadata is exercised the way a consumer would.
cmake_minimum_required(VERSION 3.16)

project(strfence_c_smoke LANGUAGES C)

# The smoke test is nothing but asserts; keep them active in optimized configurations.
foreach(config RELEASE RELWITHDEBINFO MINSIZEREL)
  string(REGEX REPLACE "([/-])DNDEBUG" "" CMAKE_C_FLAGS_${config} "${CMAKE_C_FLAGS_${config}}")
  string(STRIP "${CMAKE_C_FLAGS_${config}}" CMAKE_C_FLAGS_${config})
endforeach()

find_package(strfence CONFIG REQUIRED)

get_filename_component(STRFENCE_REPO_ROOT "${CMAKE_CURRENT_LIST_DIR}/../.." ABSOLUTE)

add_executable(c_smoke "${STRFENCE_REPO_ROOT}/bindings/c/tests/c_smoke.c")

set_target_properties(
  c_smoke
  PROPERTIES
    C_STANDARD 11
    C_STANDARD_REQUIRED ON
    C_EXTENSIONS OFF
)
target_link_libraries(c_smoke PRIVATE strfence::strfence)

if(MSVC)
  target_compile_options(c_smoke PRIVATE /W4 /WX)
else()
  target_compile_options(c_smoke PRIVATE -Wall -Wextra -Wpedantic -Werror)
endif()
