// Replay the published bytes against the same reader on the host.
// No object is linked or executed.
#include <stdio.h>
#include <string.h>

int inspect(void);
static unsigned char object[677];
static size_t length;

long snapshot(void *dst, unsigned long offset)
{
    size_t n = offset < length ? length - offset : 0;
    if (n > 64)
        n = 64;
    memset(dst, 0, 64);
    if (n)
        memcpy(dst, object + offset, n);
    return n;
}

int main(void)
{
    if (fread(object, 1, sizeof object, stdin) != 676 || !feof(stdin))
        return 1;
    for (length = 0; length <= sizeof object; ++length) {
        if ((inspect() == 0) != (length == 676))
            return 2;
    }
    length = 676;
    // Type, target, section extent, text flags, string bounds, section
    // name, symbol binding, definition, function size and name.
    const size_t offsets[] = {16, 18, 40, 300, 644, 182, 140, 142, 152, 176};
    for (size_t i = 0; i < sizeof offsets / sizeof offsets[0]; ++i) {
        object[offsets[i]] ^= 1;
        if (!inspect()) {
            fprintf(stderr, "reader accepted changed byte %zu\n", offsets[i]);
            return 3;
        }
        object[offsets[i]] ^= 1;
    }
    return 0;
}
