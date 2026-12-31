#include <stdint.h>
#include <stdio.h>
#include <string.h>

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

API const uint8_t *fai_ffi_bytes_id(const uint8_t *p, int64_t len, int64_t *out_len) {
  *out_len = len;
  return p;
}

API const uint8_t *fai_ffi_bytes_skip(int64_t skip, const uint8_t *p, int64_t len, int64_t *out_len) {
  *out_len = len - skip;
  return p + skip;
}

API const uint8_t *fai_ffi_mixed(const char *text, int64_t text_len, const uint8_t *raw, int64_t raw_len, int64_t *out_len) {
  if (text_len != 5 || memcmp(text, "mixed", 5) != 0) {
    *out_len = 0;
    return 0;
  }
  *out_len = raw_len;
  return raw;
}

API const uint8_t *fai_ffi_null_bytes(int64_t *out_len) {
  *out_len = 4;
  return 0;
}

API const uint8_t *fai_ffi_zero_length(const uint8_t *p, int64_t len, int64_t *out_len) {
  (void) len;
  *out_len = 0;
  return p;
}

API const uint8_t *fai_ffi_negative_length(const uint8_t *p, int64_t len, int64_t *out_len) {
  (void) len;
  *out_len = -1;
  return p;
}

API const uint8_t *fai_ffi_unwritten_length(const uint8_t *p, int64_t len, int64_t *out_len) {
  (void) len;
  (void) out_len;
  return p;
}

static uint8_t frame_buf[24580];
static char tag_buf[32];

API int64_t fai_ffi_bytes_checksum(const uint8_t *p, int64_t len) {
  int64_t sum = 0;
  for (int64_t i = 0; i < len; i++) {
    sum += (int64_t)p[i];
  }
  return sum;
}

API const uint8_t *fai_ffi_bytes_frame(const uint8_t *p, int64_t len, int64_t *out_len) {
  int64_t n = len > 24576 ? 24576 : len;
  frame_buf[0] = (uint8_t)(n & 0xff);
  frame_buf[1] = (uint8_t)((n >> 8) & 0xff);
  frame_buf[2] = 0x00;
  frame_buf[3] = 0xfe;
  for (int64_t i = 0; i < n; i++) {
    frame_buf[4 + i] = (uint8_t)(p[i] ^ 0x5a);
  }
  *out_len = 4 + n;
  return frame_buf;
}

API const char *fai_ffi_bytes_tag(const uint8_t *p, int64_t len, int64_t *out_len) {
  unsigned first = len > 0 ? (unsigned)p[0] : 0u;
  int n = snprintf(tag_buf, sizeof(tag_buf), "%lld:%02x", (long long)len, first);
  *out_len = n > 0 ? (int64_t)n : 0;
  return tag_buf;
}

API const char *fai_ffi_bytes_suffix_text(const uint8_t *p, int64_t len, int64_t skip, int64_t *out_len) {
  if (skip < 0 || skip > len) {
    *out_len = 0;
    return 0;
  }
  *out_len = len - skip;
  return (const char *)(p + skip);
}
