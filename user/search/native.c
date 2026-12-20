/* One case-sensitive literal per invocation. The pattern cannot
 * contain a newline, so a match never crosses a line boundary. */
#include "io.h"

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
    for (int i = 1; i <= 3 && arguments[i][0]; ++i) {
        char data[65];
        const char *path = arguments[i];
        long result = load(path, data);
        if (result != 64) {
            error(path, result);
            status = 2;
        } else if (contains(data, arguments[0])) {
            write_text(path, 0);
            emit('\n');
            if (status != 2)
                status = 0;
        }
    }
    return status;
}
