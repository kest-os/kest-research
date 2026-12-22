/* Keep wc.c, the decoder and the whitespace tables from the same release.
 * Only named inputs and the two output formats used by -lw are supported. */
#include "wc.c"
#include "runtime.h"

int
search(void)
{
    return invoke("wc", "-lw", NULL);
}

int
efgetrune(Rune *r, FILE *in, const char *name)
{
    if (in != &stream || !cursor)
        __builtin_trap();
    if (cursor == end)
        return 0;
    int n = charntorune(r, cursor, end - cursor);
    if (n <= 0 || n > end - cursor)
        __builtin_trap();
    cursor += n;
    return n;
}

/* The two whitespace tables contain just four ranges and six singles. */
void *
bsearch(const void *key, const void *base, size_t count, size_t size,
        int (*compare)(const void *, const void *))
{
    const char *p = base;
    for (size_t i = 0; i < count; ++i, p += size)
        if (!compare(key, p))
            return (void *)p;
    return NULL;
}

int
putchar(int byte)
{
    emit((unsigned char)byte);
    return refused ? EOF : (unsigned char)byte;
}

int
printf(const char *format, ...)
{
    va_list args;
    va_start(args, format);
    int n = 0;
    if (!strcmp(format, "%zu")) {
        char digits[20];
        size_t value = va_arg(args, size_t);
        do {
            digits[n++] = '0' + value % 10;
            value /= 10;
        } while (value);
        for (int i = n; i; --i)
            emit(digits[i - 1]);
    } else if (!strcmp(format, " %s")) {
        const char *name = va_arg(args, const char *);
        emit(' ');
        n = 1;
        while (*name) {
            emit((unsigned char)*name++);
            ++n;
        }
    } else {
        __builtin_trap();
    }
    va_end(args);
    return refused ? -1 : n;
}
