cmake_minimum_required(VERSION 3.16)
project(tinydroid_isolation LANGUAGES CXX)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_CXX_EXTENSIONS OFF)

add_library(td_isolation STATIC
    src/memory_arena.cpp
    src/syscall_bridge.cpp
    src/signal_bridge.cpp
    src/app_sandbox.cpp
    src/c_api.cpp
)

target_include_directories(td_isolation PUBLIC
    ${CMAKE_CURRENT_SOURCE_DIR}/include
)

if (MSVC)
    target_compile_options(td_isolation PRIVATE /W4 /WX /GS)
else()
    target_compile_options(td_isolation PRIVATE
        -Wall -Wextra -Wpedantic -Werror
        -Wconversion -Wsign-conversion
        -fstack-protector-strong
        -fPIE
        -D_FORTIFY_SOURCE=2
    )
    if (UNIX AND NOT APPLE)
        target_compile_definitions(td_isolation PRIVATE _GNU_SOURCE)
    endif()
endif()

enable_testing()

add_executable(test_isolation tests/test_isolation.cpp)
target_link_libraries(test_isolation PRIVATE td_isolation)
add_test(NAME td_isolation_suite COMMAND test_isolation)
