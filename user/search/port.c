/* Link upstream grep.c unchanged. Only the -Fl invocation in
 * this experiment has runtime support. Unknown operations must trap. */
#include "grep.c"
#include "runtime.h"

int
search(void)
{
    return invoke("grep", "-Fl", arguments.pattern);
}

size_t
strlen(const char *s)
{
    size_t i = 0;
    while (s[i])
        ++i;
    return i;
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
#ifdef SBASE_INLINE_PATTERN
    /* addpattern reserves nine extra bytes for its longest expansion.
     * A static GNU C initializer gives the flexible array that storage. */
    enum { EXTRA = 9, CAPACITY = sizeof(arguments.pattern) - 1 + EXTRA };
    static struct pattern node = { .pattern = { [CAPACITY - 1] = 0 } };
    size_t length = strlen(arguments.pattern);
    if (length >= sizeof(arguments.pattern))
        __builtin_trap();
    size_t expected = sizeof(node) + length + EXTRA;
#else
    static struct pattern node;
    size_t expected = sizeof(node);
#endif
    static int used;
    if (n != expected || used++)
        __builtin_trap();
    return &node;
}

#ifdef SBASE_INLINE_PATTERN
void *
memcpy(void *dest, const void *src, size_t n)
{
    if (n > sizeof(arguments.pattern))
        __builtin_trap();
    for (size_t i = 0; i < n; ++i)
        ((unsigned char *)dest)[i] = ((const unsigned char *)src)[i];
    return dest;
}
#else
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
#endif

FILE *
fmemopen(void *s, size_t n, const char *mode)
{
    if (s != arguments.pattern || !n || n > 8 || strcmp(mode, "r"))
        __builtin_trap();
    return open_input(s, n - 1);
}

ssize_t
getline(char **out, size_t *capacity, FILE *in)
{
    if (in != &stream || !cursor)
        __builtin_trap();
    static char line[65];
    if (cursor == end)
        return -1;
    size_t n = 0;
    do {
        line[n++] = *cursor++;
    } while (cursor != end && line[n - 1] != '\n');
    line[n] = 0;
    *out = line;
    *capacity = sizeof(line);
    return n;
}

int ferror(FILE *in) { return 0; }
void efshut(FILE *in, const char *name) { fshut(in, name); }

int
puts(const char *s)
{
    write_text(s, 0);
    emit('\n');
    return 0;
}
