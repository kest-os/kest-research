/* One case-sensitive literal per invocation. The pattern cannot
 * contain a newline, so a match never crosses a line boundary. */
#include "io.h"

static void
emit(unsigned byte)
{
    if (append(byte))
        __builtin_trap();
}

static int
contains(const char *text, const char *pattern)
{
    for (; *text; ++text) {
        unsigned i = 0;
        while (pattern[i] && text[i] == pattern[i])
            ++i;
        if (!pattern[i])
            return 1;
    }
    return 0;
}

int
search(void)
{
    int status = 1;
    for (int i = 0; i < 3 && arguments.paths[i][0]; ++i) {
        char data[65];
        const char *path = arguments.paths[i];
        long result = load(path, data);
        if (result != 64) {
            error("grep", path, result);
            status = 2;
        } else if (contains(data, arguments.pattern)) {
            write_text(path, 0);
            emit('\n');
            if (status != 2)
                status = 0;
        }
    }
    return status;
}
