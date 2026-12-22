#include <stdint.h>

static int64_t marks;

int64_t boot_offset(int64_t a, int64_t b) { return a + b; }
double boot_scale(double x) { return x * 2.0; }
int64_t boot_flip(int64_t x) { return !x; }

// The result borrows the argument. The host must copy it before release.
const char *boot_suffix(const char *text, int64_t n, int64_t *length) {
    *length = n > 0 ? n - 1 : 0;
    return text + (n > 0);
}

void boot_mark(void) { marks += 1; }
int64_t boot_count(void) { return marks; }
