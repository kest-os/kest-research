// Compile the upstream library as one translation unit. The launch has
// one thread, no host process environment and no floating-point support.
#include "tcc.h"
#undef CONFIG_TCC_SEMLOCK
// Use the C function declaration even on hosts with a generic macro.
#undef strchr
#undef errno
static int errno;
#undef setjmp
#define setjmp(buf) __builtin_setjmp((void **)(buf))
#define longjmp(buf, code) __builtin_longjmp((void **)(buf), 1)
#define ldexp(...) (__builtin_trap(), 0)
#define strtod(...) (__builtin_trap(), 0)
#define strtof(...) (__builtin_trap(), 0)
#define strtold(...) (__builtin_trap(), 0)
// Only string input and sequential object output are available.
#undef TCC_IS_NATIVE
#define strtol(...) (__builtin_trap(), 0L)
#define strtoul(...) (__builtin_trap(), 0UL)
#define strtoull(...) (__builtin_trap(), 0ULL)
#define atoi(...) (__builtin_trap(), 0)
#define qsort(...) __builtin_trap()
#define time(...) (__builtin_trap(), 0)
#define localtime(...) (__builtin_trap(), (struct tm *)0)
#define getcwd(...) (__builtin_trap(), (char *)0)
#define getenv(...) ((char *)0)
#define close(...) (__builtin_trap(), -1)
#define read(...) (__builtin_trap(), -1)
#define lseek(...) (__builtin_trap(), -1)
#define exit(...) __builtin_trap()
#define printf(...) (__builtin_trap(), -1)
#define fprintf(...) (__builtin_trap(), -1)
#define fputs(...) (__builtin_trap(), -1)
#define fflush(...) (__builtin_trap(), -1)
#define snprintf(...) (__builtin_trap(), -1)

// Upstream reads the numeric components of TCC_VERSION at startup.
int version(const char *, const char *, int *, int *, int *);
#define sscanf version
int format(char *, size_t, const char *, ...);
#define sprintf(buf, ...) format(buf, __builtin_object_size(buf, 1), __VA_ARGS__)
#include "libtcc.c"
