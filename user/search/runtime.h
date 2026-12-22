/* Shared by the two single-invocation sbase ports. The selected modes
 * need one open input at a time and a single tagged output buffer. */
#include "io.h"
#include <stdarg.h>

char *argv0;
FILE *stdin, *stdout;
static FILE stream;
static char data[65], *cursor, *end;
static long result;
static int refused;

static int
invoke(char *name, char *flags, char *pattern)
{
    char *args[] = {name, flags, pattern, NULL, NULL, NULL, NULL};
    int n = pattern ? 3 : 2;
    for (int i = 0; i < 3 && arguments.paths[i][0]; ++i)
        args[n++] = arguments.paths[i];
    int status = main(n, args);
    /* An open error can already set a nonzero exit. Distinguish a
     * refused append even when it was the last byte of a diagnostic. */
    return refused ? 3 : status;
}

int
strcmp(const char *a, const char *b)
{
    while (*a && *a == *b)
        ++a, ++b;
    return (unsigned char)*a - (unsigned char)*b;
}

static FILE *
open_input(char *bytes, size_t length)
{
    if (cursor || length > 64)
        __builtin_trap();
    cursor = bytes;
    end = bytes + length;
    return &stream;
}

FILE *
fopen(const char *path, const char *mode)
{
    if (strcmp(mode, "r"))
        __builtin_trap();
    for (int i = 0; i < 3; ++i) {
        if (path != arguments.paths[i])
            continue;
        result = load(path, data);
        if (result != 64)
            return NULL;
        return open_input(data, arguments.lengths[i]);
    }
    __builtin_trap();
}

int
fshut(FILE *in, const char *name)
{
    if (in == &stream)
        cursor = end = NULL;
    return 0;
}

static void
emit(unsigned byte)
{
    if (!refused && append(byte))
        refused = 1;
}

void
weprintf(const char *format, ...)
{
    if (strcmp(format, "fopen %s:"))
        __builtin_trap();
    va_list args;
    va_start(args, format);
    error(argv0, va_arg(args, char *), result);
    va_end(args);
}

void unsupported(void) { __builtin_trap(); }
