/* Link the same caller against either implementation of the owned list function. */
#include <inttypes.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef int64_t Word;
#ifdef FAI_LIST_DIRECT
extern Word FAI_LIST_DIRECT(Word list);
static Word inc(Word env, Word list) {
    (void)env;
    return FAI_LIST_DIRECT(list);
}
#else
extern Word inc(Word env, Word list);
#endif
extern Word fai_box_int(int64_t);
extern int64_t fai_marshal_int(Word);
extern Word fai_dup(Word);
extern void fai_drop(Word);
extern Word fai_make_data(int64_t, int64_t, const Word *);
extern Word fai_data_field(Word, int64_t);
extern Word fai_data_tag(Word);
extern int64_t fai_benchmark_begin(int64_t);
extern int64_t fai_benchmark_end(int64_t);

static int64_t input(int index, int wide) {
    return wide ? (index == 1 ? INT64_MAX : INT64_MIN) : index;
}

static uint64_t consume(Word list, int count, int wide, int operation) {
    uint64_t total = 0;
    for (int index = count; index > 0; --index) {
        if (fai_marshal_int(fai_data_tag(list)) != 1) exit(3);
        Word head = fai_data_field(list, 0);
        Word rest = fai_data_field(list, 1);
        uint64_t original = (uint64_t)input(index, wide);
        uint64_t expected = operation == 1 ? original + 1 :
                            operation == 2 ? original * original : original;
        uint64_t actual = (uint64_t)fai_marshal_int(head);
        if (actual != expected) exit(4);
        total += actual;
        fai_drop(head);
        fai_drop(list);
        list = rest;
    }
    if (list != 1) exit(5);
    return total;
}

int main(int argc, char **argv) {
    if (argc != 4) return 2;
    int wide = strcmp(argv[1], "wide") == 0;
    int count = wide ? 2 : atoi(argv[1]);
    int shared = strcmp(argv[2], "shared") == 0;
    int op = strcmp(argv[3], "square") == 0 ? 2 : 1;
    if (count < 0 || count > 1000000) return 2;
    fai_benchmark_begin(0);
    Word list = 1; /* Nil */
    for (int i = 1; i <= count; ++i) {
        Word fields[] = {fai_box_int(input(i, wide)), list};
        list = fai_make_data(1, 2, fields);
    }
    Word changed = inc(0, shared ? fai_dup(list) : list);
    uint64_t sum = consume(changed, count, wide, op);
    if (shared) sum += consume(list, count, wide, 0);
    fai_benchmark_end(0);
    printf("%" PRIu64 "\n", sum);
    return 0;
}
