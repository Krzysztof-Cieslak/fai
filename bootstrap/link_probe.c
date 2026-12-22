/* Exercise the exported native archive without relying on a compiler installation. */
#include <stdint.h>

extern int64_t fai_box_int(int64_t value);
extern int64_t fai_marshal_int(int64_t value);
extern int64_t fai_int_add(int64_t left, int64_t right);
extern void fai_drop(int64_t value);

int main(void) {
    int64_t sum = fai_int_add(fai_box_int(INT64_MAX), fai_box_int(1));
    int ok = fai_marshal_int(sum) == INT64_MIN;
    fai_drop(sum);
    return ok ? 0 : 1;
}
