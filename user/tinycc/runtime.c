// Runtime for a single tcc_compile_string invocation. The kernel reclaims
// the entire arena, including allocations abandoned on a compiler error.
#include "libtcc.h"
#include <fcntl.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

extern long snapshot(void *, unsigned long);
extern long send(unsigned long, unsigned long, const void *);
extern long append(unsigned long, unsigned long);

static _Alignas(16) unsigned char arena[2 * 1024 * 1024];
static size_t used;

void *malloc(size_t n)
{
    if (n > sizeof arena - 16)
        __builtin_trap();
    size_t span = (n + 31) & ~(size_t)15;
    if (span > sizeof arena - used)
        __builtin_trap();
    unsigned char *ptr = arena + used + 16;
    used += span;
    ((size_t *)ptr)[-1] = n;
    return ptr;
}

void free(void *) {}

void *realloc(void *ptr, size_t n)
{
    void *next = malloc(n);
    if (ptr) {
        size_t old = ((size_t *)ptr)[-1];
        memcpy(next, ptr, old < n ? old : n);
    }
    return next;
}

void *memset(void *ptr, int c, size_t n)
{
    void *p = ptr;
    __asm__ volatile ("rep stosb" : "+D"(p), "+c"(n) : "a"(c) : "memory");
    return ptr;
}

void *memcpy(void *dest, const void *src, size_t n)
{
    void *p = dest;
    __asm__ volatile ("rep movsb" : "+D"(p), "+S"(src), "+c"(n) :: "memory");
    return dest;
}

void *memmove(void *dst, const void *src, size_t n)
{
    if ((uintptr_t)dst <= (uintptr_t)src)
        return memcpy(dst, src, n);
    while (n) {
        --n;
        ((char *)dst)[n] = ((const char *)src)[n];
    }
    return dst;
}

int memcmp(const void *a, const void *b, size_t n)
{
    const unsigned char *x = a, *y = b;
    for (size_t i = 0; i < n; ++i)
        if (x[i] != y[i])
            return x[i] - y[i];
    return 0;
}

size_t strlen(const char *s)
{
    size_t n = 0;
    while (s[n])
        ++n;
    return n;
}

char *strcpy(char *dst, const char *s)
{
    return memcpy(dst, s, strlen(s) + 1);
}

int strncmp(const char *a, const char *b, size_t n)
{
    while (n && *a && *a == *b)
        ++a, ++b, --n;
    return n ? (unsigned char)*a - (unsigned char)*b : 0;
}

int strcmp(const char *a, const char *b)
{
    return strncmp(a, b, SIZE_MAX);
}

char *strchr(const char *s, int c)
{
    while (*s && *s != (char)c)
        ++s;
    return *s == (char)c ? (char *)s : NULL;
}

char *strrchr(const char *s, int c)
{
    const char *last = NULL;
    do {
        if (*s == (char)c)
            last = s;
    } while (*s++);
    return (char *)last;
}

char *strstr(const char *s, const char *needle)
{
    size_t n = strlen(needle);
    while (*s && strncmp(s, needle, n))
        ++s;
    return !n || *s ? (char *)s : NULL;
}

int version(const char *s, const char *fmt, int *a, int *b, int *c)
{
    if (strcmp(fmt, "%d.%d.%d"))
        __builtin_trap();
    int *parts[] = {a, b, c};
    for (int i = 0; i < 3; ++i) {
        int n = 0;
        if (*s < '0' || *s > '9')
            __builtin_trap();
        while (*s >= '0' && *s <= '9')
            n = n * 10 + *s++ - '0';
        if (*s++ != (i < 2 ? '.' : 0))
            __builtin_trap();
        *parts[i] = n;
    }
    return 3;
}

// Only the integer and string conversions used by startup and diagnostics.
int vsnprintf(char *out, size_t cap, const char *fmt, va_list ap)
{
    size_t n = 0;
    while (*fmt) {
        size_t limit = SIZE_MAX;
        char number[12], *p = number + sizeof number;
        if (*fmt != '%') {
            *--p = 0;
            *--p = *fmt++;
        } else {
            ++fmt;
            if (!strncmp(fmt, ".*s", 3)) {
                fmt += 2;
                limit = va_arg(ap, int);
            }
            if (*fmt == 's') {
                p = va_arg(ap, char *);
            } else if (*fmt == 'd') {
                int d = va_arg(ap, int);
                if (d < 0)
                    __builtin_trap();
                *--p = 0;
                do {
                    *--p = '0' + d % 10;
                } while ((d /= 10));
            } else {
                __builtin_trap();
            }
            ++fmt;
        }
        while (limit-- && *p) {
            if (n + 1 < cap)
                out[n] = *p;
            ++n;
            ++p;
        }
    }
    if (cap)
        out[n < cap ? n : cap - 1] = 0;
    return n;
}

int format(char *out, size_t capacity, const char *fmt, ...)
{
    if (capacity == SIZE_MAX)
        __builtin_trap();
    va_list ap;
    va_start(ap, fmt);
    int n = vsnprintf(out, capacity, fmt, ap);
    va_end(ap);
    if ((size_t)n >= capacity)
        __builtin_trap();
    return n;
}

// One opaque destination. Count requested bytes independently of the
// upstream return value, including all padding and the final short chunk.
FILE *stdout;
static struct {
    unsigned long tag;
    size_t intended, sent;
    int opened, closed, failed;
    unsigned char chunk[64];
} result;

int unlink(const char *name)
{
    if (strcmp(name, "tick.o") || result.opened)
        __builtin_trap();
    return -1; // The fresh destination has no prior contents.
}

int open(const char *name, int flags, ...)
{
    if (strcmp(name, "tick.o") || flags != (O_WRONLY | O_CREAT | O_TRUNC) || result.opened)
        __builtin_trap();
    result.opened = 1;
    return 1;
}

FILE *fdopen(int fd, const char *mode)
{
    if (fd != 1 || strcmp(mode, "wb") || !result.opened)
        __builtin_trap();
    return (FILE *)&result;
}

static void flush(void)
{
    size_t n = result.intended - result.sent;
    if (!n || result.failed)
        return;
    if (send(12, result.tag | n << 16 | result.sent, result.chunk))
        result.failed = 1;
    else
        result.sent += n;
}

size_t fwrite(const void *src, size_t size, size_t count, FILE *stream)
{
    if (stream != (FILE *)&result || result.closed || !result.opened ||
        (size && count > (4096 - result.intended) / size))
        __builtin_trap();
    for (size_t i = 0; i < size * count; ++i) {
        if (!result.failed)
            result.chunk[result.intended - result.sent] = ((const unsigned char *)src)[i];
        if (++result.intended - result.sent == sizeof result.chunk)
            flush();
    }
    return result.failed ? 0 : count;
}

int fputc(int c, FILE *stream)
{
    unsigned char byte = c;
    return fwrite(&byte, 1, 1, stream) ? byte : EOF;
}

int fclose(FILE *stream)
{
    if (stream != (FILE *)&result || result.closed)
        __builtin_trap();
    flush();
    result.closed = 1;
    return result.failed ? EOF : 0;
}

static void diagnostic(void *, const char *message)
{
    while (*message)
        append(1, (unsigned char)*message++);
    append(1, '\n');
}

int compile(unsigned long tag)
{
    char source[65];
    long n = snapshot(source, 0);
    if (n < 1 || n > 64)
        return 2;
    source[n] = 0;
    result.tag = tag;
    TCCState *cc = tcc_new();
    if (!cc)
        return 2;
    tcc_set_error_func(cc, NULL, diagnostic);
    tcc_set_options(cc, "-nostdinc -nostdlib");
    int error = tcc_set_output_type(cc, TCC_OUTPUT_OBJ) ||
                tcc_compile_string(cc, source) || tcc_output_file(cc, "tick.o");
    tcc_delete(cc);
    if (error || !result.closed || result.failed || result.sent != result.intended)
        return 1;
    return send(13, tag | result.intended, result.chunk) != 0;
}

_Noreturn void __assert_fail(const char *, const char *, unsigned, const char *)
{
    __builtin_trap();
}
