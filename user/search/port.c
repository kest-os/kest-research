/* Link the release's grep.c unchanged. Only the -Fl invocation in
 * this experiment has runtime support. Unknown operations must trap. */
#include "grep.c"
#include "io.h"
#include <stdarg.h>

char *argv0;
FILE *stdin, *stdout;
static FILE stream;
static char data[65], line[65], *cursor;
static long result;

int
search(void)
{
    char *args[] = {"grep", "-Fl", arguments[0], NULL, NULL, NULL, NULL};
    int n = 3;
    for (int i = 1; i <= 3 && arguments[i][0]; ++i)
        args[n++] = arguments[i];
    return main(n, args);
}

size_t
strlen(const char *s)
{
    size_t i = 0;
    while (s[i])
        ++i;
    return i;
}

int
strcmp(const char *a, const char *b)
{
    while (*a && *a == *b)
        ++a, ++b;
    return (unsigned char)*a - (unsigned char)*b;
}

char *
strstr(const char *text, const char *pattern)
{
    size_t n = strlen(pattern);
    for (; *text; ++text) {
        size_t i = 0;
        while (i < n && pattern[i] == text[i])
            ++i;
        if (i == n)
            return (char *)text;
    }
    return NULL;
}

/* One stream, one pattern. The pattern outlives all the file reads. */
void *
enmalloc(int status, size_t n)
{
    static struct pattern node;
    static int used;
    if (n != sizeof(node) || used++)
        __builtin_trap();
    return &node;
}

char *
enstrdup(int status, const char *s)
{
    static char pattern[8];
    if (strlen(s) >= sizeof(pattern))
        __builtin_trap();
    for (size_t i = 0; s[i]; ++i)
        pattern[i] = s[i];
    return pattern;
}

FILE *
fmemopen(void *s, size_t n, const char *mode)
{
    if (s != arguments[0] || n > 8 || strcmp(mode, "r"))
        __builtin_trap();
    cursor = s;
    return &stream;
}

FILE *
fopen(const char *path, const char *mode)
{
    if (strcmp(mode, "r"))
        __builtin_trap();
    result = load(path, data);
    cursor = data;
    return result == 64 ? &stream : NULL;
}

ssize_t
getline(char **out, size_t *capacity, FILE *in)
{
    if (in != &stream || !cursor)
        __builtin_trap();
    if (!*cursor)
        return -1;
    size_t n = 0;
    do {
        line[n++] = *cursor++;
    } while (*cursor && line[n - 1] != '\n');
    line[n] = 0;
    *out = line;
    *capacity = sizeof(line);
    return n;
}

int ferror(FILE *in) { return 0; }
void efshut(FILE *in, const char *name) { cursor = NULL; }
int fshut(FILE *in, const char *name) { cursor = NULL; return 0; }

int
puts(const char *s)
{
    write_text(s, 0);
    emit('\n');
    return 0;
}

void
weprintf(const char *format, ...)
{
    if (strcmp(format, "fopen %s:"))
        __builtin_trap();
    va_list args;
    va_start(args, format);
    error(va_arg(args, char *), result);
    va_end(args);
}

void unsupported(void) { __builtin_trap(); }
