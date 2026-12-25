#include <stdint.h>

#ifdef _WIN32
#define API __declspec(dllexport)
#else
#define API
#endif

static int64_t stored = 17;
API int64_t fai_ffi_increment(int64_t x) { return x + 1; }
API int64_t fai_ffi_add(int64_t a, int64_t b) { return a + b; }
API double fai_ffi_scale(double x) { return x * 2.0; }
API int64_t fai_ffi_not(int64_t x) { return !x; }
API void fai_ffi_store(int64_t x) { stored = x; }
API int64_t fai_ffi_load(void) { return stored; }
API void fai_ffi_noop(void) {}

API const char *fai_ffi_echo(const char *p, int64_t len, int64_t *out_len) {
  *out_len = len;
  return p;
}

API const char *fai_ffi_suffix(int64_t skip, const char *p, int64_t len, int64_t *out_len) {
  *out_len = len - skip;
  return p + skip;
}
