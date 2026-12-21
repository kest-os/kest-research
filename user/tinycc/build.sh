#!/bin/sh
# Run in the private directory containing the verified upstream sources.
set -eu
port=$1
cat > config.h <<'CONFIG'
#define TCC_VERSION "0.9.27"
#define CONFIG_TCCDIR ""
#define CONFIG_TCC_STATIC
#define CONFIG_TCCBOOT
#define TCC_TARGET_X86_64
CONFIG

compile() {
    input=$1
    output=$2
    shift 2
    gcc -std=gnu11 -Os -ffreestanding -fno-pie -fno-stack-protector \
        -fno-asynchronous-unwind-tables -fno-strict-aliasing -fwrapv \
        -mno-sse -mno-mmx -ffunction-sections -fdata-sections -I. \
        "$@" -c "$port/$input" -o "$output"
}

compile compiler.c compiler.o
compile runtime.c runtime.o -Wall -Wextra -Werror
link_producer() {
    name=$1
    shift
    compile entry.S entry.o "$@"
    ld --gc-sections -T "$port/producer.ld" entry.o runtime.o compiler.o -o "$name"
    objcopy -O binary "$name" "$name.kex"
}
link_producer producer
link_producer stalled -DSTALL_FIRST

compile inspect.c inspect.o -Wall -Wextra -Werror
gcc -DINSPECT -c "$port/entry.S" -o reader.o
ld --oformat=binary -T "$port/../kex.ld" reader.o inspect.o -o inspector.kex

gcc -Os -fno-strict-aliasing -Wall -Wextra -Werror \
    "$port/inspect.c" "$port/test-inspector.c" -o test-inspector
