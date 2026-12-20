/* The runner appends one pattern and up to three input names.
 * Each is a zero-terminated string in an eight-byte slot. */
extern char arguments[][8];
extern long fetch(unsigned long key, char *destination);
extern void emit(unsigned byte);

static long
load(const char *path, char data[65])
{
    unsigned long key = 0;
    for (unsigned i = 0; i < 8 && path[i]; ++i)
        key |= (unsigned long)(unsigned char)path[i] << (i * 8);
    data[64] = 0;
    long result = fetch(key, data);
    if (result != 64 && result != -1 && result != -5)
        __builtin_trap();
    return result;
}

/* Use bit seven to tag diagnostics in the single ASCII output stream. */
static void
write_text(const char *s, unsigned tag)
{
    while (*s)
        emit(tag | (unsigned char)*s++);
}

static void
error(const char *path, long result)
{
    write_text("grep: fopen ", 128);
    write_text(path, 128);
    write_text(result == -5 ? ": No such file or directory\n" : ": Permission denied\n", 128);
}
