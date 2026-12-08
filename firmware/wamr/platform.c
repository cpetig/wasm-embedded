/* The OS functions WAMR needs, on bare metal: memory comes from the firmware's allocator
 * (src/wamr.rs), there are no threads, no clock and no files. Plus the few libc functions the
 * runtime references that compiler-builtins does not provide; the number parsing and formatting
 * ones only serve error messages. */
#include "platform_api_vmcore.h"

/* src/wamr.rs */
extern void *wamr_alloc(unsigned size);
extern void *wamr_realloc(void *ptr, unsigned size);
extern void wamr_free(void *ptr);
extern void wamr_unmap(void *ptr);
extern void wamr_log(const char *msg);
extern __attribute__((noreturn)) void wamr_abort(void);

int errno;

int bh_platform_init(void) { return 0; }
void bh_platform_destroy(void) {}

void *os_malloc(unsigned size) { return wamr_alloc(size); }
void *os_realloc(void *ptr, unsigned size) { return wamr_realloc(ptr, size); }
void os_free(void *ptr) { wamr_free(ptr); }

void *os_mmap(void *hint, size_t size, int prot, int flags, os_file_handle file) {
  (void)hint; (void)prot; (void)flags; (void)file;
  void *p = wamr_alloc(size);
  if (p) memset(p, 0, size);
  return p;
}
void os_munmap(void *addr, size_t size) { (void)size; wamr_unmap(addr); }
int os_mprotect(void *addr, size_t size, int prot) { (void)addr; (void)size; (void)prot; return 0; }
void *os_mremap(void *old, size_t old_size, size_t new_size) {
  void *p = os_mmap(0, new_size, 0, 0, -1);
  if (p && old) {
    memcpy(p, old, old_size < new_size ? old_size : new_size);
    wamr_free(old);
  }
  return p;
}

void os_dcache_flush(void) {}
void os_icache_flush(void *start, size_t len) {
  (void)start; (void)len;
  __asm__ volatile("dsb\n isb");
}

/* Lowest address of the (single, main) stack: end of the firmware's statics (cortex-m-rt). */
extern uint8_t __sheap[];
uint8_t *os_thread_get_stack_boundary(void) { return __sheap; }
void os_thread_jit_write_protect_np(bool enabled) { (void)enabled; }

korp_tid os_self_thread(void) { return 1; }
int os_mutex_init(korp_mutex *m) { (void)m; return 0; }
int os_mutex_destroy(korp_mutex *m) { (void)m; return 0; }
int os_mutex_lock(korp_mutex *m) { (void)m; return 0; }
int os_mutex_unlock(korp_mutex *m) { (void)m; return 0; }

uint64_t os_time_get_boot_us(void) { return 0; }
uint64_t os_time_thread_cputime_us(void) { return 0; }

void abort(void) { wamr_abort(); }

/* ---- libc ---- */

int strcmp(const char *a, const char *b) {
  while (*a && *a == *b) a++, b++;
  return (unsigned char)*a - (unsigned char)*b;
}
int strncmp(const char *a, const char *b, size_t n) {
  for (; n; n--, a++, b++)
    if (*a != *b || !*a) return (unsigned char)*a - (unsigned char)*b;
  return 0;
}
char *strchr(const char *s, int c) {
  for (;; s++) {
    if (*s == (char)c) return (char *)s;
    if (!*s) return 0;
  }
}
char *strrchr(const char *s, int c) {
  const char *r = 0;
  for (;; s++) {
    if (*s == (char)c) r = s;
    if (!*s) return (char *)r;
  }
}
char *strstr(const char *h, const char *n) {
  size_t len = strlen(n);
  for (; len && *h; h++)
    if (!strncmp(h, n, len)) return (char *)h;
  return len ? 0 : (char *)h;
}
char *strncpy(char *d, const char *s, size_t n) {
  size_t i = 0;
  for (; i < n && s[i]; i++) d[i] = s[i];
  for (; i < n; i++) d[i] = 0;
  return d;
}

/* %s %c %d %i %u %x %p with the l/ll/z modifiers; widths and flags are skipped. */
int vsnprintf(char *out, size_t n, const char *fmt, va_list ap) {
  size_t len = 0;
#define PUT(ch) do { if (len + 1 < n) out[len] = (ch); len++; } while (0)
  for (; *fmt; fmt++) {
    if (*fmt != '%') { PUT(*fmt); continue; }
    int longs = 0;
    for (fmt++; *fmt && strchr("-+ #0123456789.*lzh", *fmt); fmt++) {
      if (*fmt == 'l') longs++;
      if (*fmt == '*') (void)va_arg(ap, int);
    }
    if (!*fmt) break;
    if (*fmt == 's') {
      const char *s = va_arg(ap, const char *);
      for (s = s ? s : "(null)"; *s; s++) PUT(*s);
    } else if (*fmt == 'c') {
      PUT((char)va_arg(ap, int));
    } else if (strchr("diuxXp", *fmt)) {
      unsigned long long v;
      int base = (*fmt == 'x' || *fmt == 'X' || *fmt == 'p') ? 16 : 10;
      if (*fmt == 'd' || *fmt == 'i') {
        long long s = longs >= 2 ? va_arg(ap, long long) : va_arg(ap, int);
        if (s < 0) { PUT('-'); s = -s; }
        v = (unsigned long long)s;
      } else {
        v = longs >= 2 ? va_arg(ap, unsigned long long) : va_arg(ap, unsigned);
      }
      /* 32-bit division only, to keep 64-bit division out of the image: print big values in hex. */
      if (v >> 32) base = 16;
      char tmp[20];
      int k = 0;
      if (base == 16) {
        do { tmp[k++] = "0123456789abcdef"[v & 15]; v >>= 4; } while (v);
      } else {
        uint32_t w = (uint32_t)v;
        do { tmp[k++] = '0' + w % 10; w /= 10; } while (w);
      }
      while (k) PUT(tmp[--k]);
    } else {
      PUT(*fmt);
    }
  }
  if (n) out[len < n ? len : n - 1] = 0;
  return (int)len;
#undef PUT
}
int snprintf(char *out, size_t n, const char *fmt, ...) {
  va_list ap;
  va_start(ap, fmt);
  int r = vsnprintf(out, n, fmt, ap);
  va_end(ap);
  return r;
}
int os_vprintf(const char *fmt, va_list ap) {
  char buf[128];
  int r = vsnprintf(buf, sizeof buf, fmt, ap);
  wamr_log(buf);
  return r;
}
int os_printf(const char *fmt, ...) {
  va_list ap;
  va_start(ap, fmt);
  int r = os_vprintf(fmt, ap);
  va_end(ap);
  return r;
}
int printf(const char *fmt, ...) {
  va_list ap;
  va_start(ap, fmt);
  int r = os_vprintf(fmt, ap);
  va_end(ap);
  return r;
}

int abs(int x) { return x < 0 ? -x : x; }
int atoi(const char *s) {
  int neg = *s == '-', v = 0;
  for (s += neg; *s >= '0' && *s <= '9'; s++) v = v * 10 + (*s - '0');
  return neg ? -v : v;
}
/* Shell sort: the loader sorts a handful of small tables at load time. */
void qsort(void *base, size_t n, size_t size, int (*cmp)(const void *, const void *)) {
  char *a = base;
  for (size_t gap = n / 2; gap; gap /= 2)
    for (size_t i = gap; i < n; i++)
      for (size_t j = i; j >= gap && cmp(a + (j - gap) * size, a + j * size) > 0; j -= gap)
        for (size_t k = 0; k < size; k++) {
          char t = a[j * size + k];
          a[j * size + k] = a[(j - gap) * size + k];
          a[(j - gap) * size + k] = t;
        }
}
void *bsearch(const void *key, const void *base, size_t n, size_t size, int (*cmp)(const void *, const void *)) {
  const char *a = base;
  while (n) {
    const char *mid = a + (n / 2) * size;
    int c = cmp(key, mid);
    if (c == 0) return (void *)mid;
    if (c > 0) {
      a = mid + size;
      n -= n / 2 + 1;
    } else {
      n /= 2;
    }
  }
  return 0;
}
/* Referenced by the host-import path of the wasm C API, which is not built in; the module has no
 * imports. */
void wasm_trap_delete(void *trap) { (void)trap; abort(); }
