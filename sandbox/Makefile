CXX      ?= g++
CXXFLAGS ?= -std=c++20 -O2 -D_GNU_SOURCE -Wall -Wextra -Wpedantic -Werror -fstack-protector-strong -D_FORTIFY_SOURCE=2 -fPIE -Iinclude
LDFLAGS  ?= -pthread

SRCS := src/memory_arena.cpp src/syscall_bridge.cpp src/signal_bridge.cpp src/app_sandbox.cpp src/c_api.cpp
OBJS := $(SRCS:.cpp=.o)

.PHONY: all test clean

all: libtd_isolation.a

libtd_isolation.a: $(OBJS)
	ar rcs $@ $(OBJS)

%.o: %.cpp
	$(CXX) $(CXXFLAGS) -c $< -o $@

test: libtd_isolation.a
	$(CXX) $(CXXFLAGS) tests/test_isolation.cpp libtd_isolation.a $(LDFLAGS) -o test_isolation
	./test_isolation

clean:
	rm -f $(OBJS) libtd_isolation.a test_isolation
