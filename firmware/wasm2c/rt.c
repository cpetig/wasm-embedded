/* Free-standing replacement for wabt's wasm-rt-impl.c / wasm-rt-mem-impl.c, plus the glue the
 * Rust side calls. Compiled together with the generated module (mon.c is #included so that the
 * four exports can be inlined into the wrappers, as a user of wasm2c would get with LTO).
 *
 * No malloc, no mmap, no signals, no setjmp: the one linear memory is a buffer owned by the
 * firmware, the four funcref tables live in a static pool, and a trap calls into Rust (which
 * panics; nothing unwinds back into the wasm code).
 *
 * Memory model: the module was rewritten from `(memory 27232 27232 (pagesize 1))` to
 * `(memory 1 1)` because wabt 1.0.36 has no custom-page-sizes. wasm2c's generated accesses only
 * ever compare against `mem->size` (bytes), never against `pages`, so giving the memory the
 * real byte size (W2C_MEM_BYTES) makes the bounds checks equal to those of the original
 * 1-byte-page memory.
 */
#include <stdint.h>
#include "wasm-rt.h"

#ifndef W2C_MEM_BYTES
#error "W2C_MEM_BYTES (declared memory size in bytes) must be defined by build.rs"
#endif

/* Implemented in Rust (src/w2c.rs); never returns. */
extern void w2c_trap(uint32_t reason) __attribute__((noreturn));

/* Stack-depth counter used by FUNC_PROLOGUE (WASM_RT_STACK_DEPTH_COUNT, the conforming
 * stack-exhaustion check; without a signal handler this is the only option). */
uint32_t wasm_rt_call_stack_depth;

void wasm_rt_trap(wasm_rt_trap_t t) { w2c_trap((uint32_t)t); }
bool wasm_rt_is_initialized(void) { return true; }

static uint8_t* g_mem;
#define W2C_TABLE_POOL 16
static wasm_rt_funcref_t g_table_pool[W2C_TABLE_POOL];
static uint32_t g_table_used;

void wasm_rt_allocate_memory(wasm_rt_memory_t* m, uint64_t initial, uint64_t max, bool is64) {
  (void)initial; (void)max;
  m->data = g_mem;
  m->pages = 1;
  m->max_pages = 1;
  m->size = W2C_MEM_BYTES;
  m->is64 = is64;
}

void wasm_rt_allocate_funcref_table(wasm_rt_funcref_table_t* t, uint32_t elements, uint32_t max) {
  if (g_table_used + elements > W2C_TABLE_POOL) w2c_trap(WASM_RT_TRAP_OOB);
  t->data = &g_table_pool[g_table_used];
  g_table_used += elements;
  t->size = elements;
  t->max_size = max;
}

#include "mon.c"

static w2c_mon g_inst;

/* Fresh instance: zeroed memory, then the generated start-up (globals, tables, data segments). */
void w2c_rt_instantiate(uint8_t* mem) {
  g_mem = mem;
  g_table_used = 0;
  wasm_rt_call_stack_depth = 0;
  for (uint32_t i = 0; i < W2C_TABLE_POOL; i++) g_table_pool[i] = wasm_rt_funcref_null_value;
  for (uint32_t i = 0; i < W2C_MEM_BYTES; i++) mem[i] = 0;
  wasm2c_mon_instantiate(&g_inst);
}

uint32_t w2c_rt_configure(uint32_t a, uint32_t b, uint32_t c) { return W2C_EXPORT_CONFIGURE(&g_inst, a, b, c); }
uint32_t w2c_rt_temp(uint32_t a, uint32_t b) { return W2C_EXPORT_TEMP(&g_inst, a, b); }
uint32_t w2c_rt_door(uint32_t a, uint32_t b) { return W2C_EXPORT_DOOR(&g_inst, a, b); }
uint32_t w2c_rt_tick(uint32_t a) { return W2C_EXPORT_TICK(&g_inst, a); }
