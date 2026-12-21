// Linked on the Linux host. Only the published object defines tick.
#include <limits.h>
#include <stdio.h>

int tick(int);
int gcc_tick(int);

int main(void)
{
    // INT_MAX itself would make the source's signed addition overflow.
    static const struct {
        int input, expected;
    } cases[] = {
        {0, 1},
        {-1, 0},
        {1, 2},
        {-42, -41},
        {41, 42},
        {65535, 65536},
        {INT_MIN, INT_MIN + 1},
        {INT_MAX - 1, INT_MAX},
    };
    for (size_t i = 0; i < sizeof cases / sizeof cases[0]; ++i) {
        int n = cases[i].input;
        int actual = tick(n);
        int reference = gcc_tick(n);
        if (actual != cases[i].expected || reference != cases[i].expected) {
            fprintf(stderr, "tick(%d) expected %d, Kest TinyCC returned %d, host GCC returned %d\n",
                    n, cases[i].expected, actual, reference);
            return 1;
        }
        printf("  tick(%d) = %d\n", n, actual);
    }
    return 0;
}
