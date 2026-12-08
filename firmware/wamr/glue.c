/* The embedder side, written against WAMR's public C API (wasm_export.h): one runtime, one module
 * per execution mode, called through wasm_runtime_call_wasm. */
#include "platform_api_vmcore.h"
#include "wasm_export.h"

extern void *wamr_alloc(unsigned size);
extern void *wamr_realloc(void *ptr, unsigned size);
extern void wamr_free(void *ptr);
extern void wamr_log(const char *msg);

/* wasm operand stack of the instance and its execution environment. */
#define STACK_SIZE (8 * 1024)

/* One module and instance at a time; unloading destroys the runtime, so nothing stays allocated. */
static struct {
  wasm_module_t module;
  wasm_module_inst_t inst;
  wasm_exec_env_t env;
  wasm_function_inst_t fn[4]; /* configure, temp, door, tick */
} w;

static int wamr_rt_init(void) {
  RuntimeInitArgs args;
  memset(&args, 0, sizeof args);
  args.mem_alloc_type = Alloc_With_Allocator;
  args.mem_alloc_option.allocator.malloc_func = (void *)wamr_alloc;
  args.mem_alloc_option.allocator.realloc_func = (void *)wamr_realloc;
  args.mem_alloc_option.allocator.free_func = (void *)wamr_free;
  return wasm_runtime_full_init(&args);
}

static int fail(const char *what, const char *err) {
  wamr_log(what);
  wamr_log(err ? err : "?");
  return 0;
}

static int instantiate(const char *const names[4]) {
  char err[96] = "";
  w.inst = wasm_runtime_instantiate(w.module, STACK_SIZE, 0, err, sizeof err);
  if (!w.inst) return fail("instantiate", err);
  w.env = wasm_runtime_create_exec_env(w.inst, STACK_SIZE);
  if (!w.env) return fail("create_exec_env", 0);
  for (int i = 0; i < 4; i++) {
    w.fn[i] = wasm_runtime_lookup_function(w.inst, names[i]);
    if (!w.fn[i]) return fail("lookup_function", names[i]);
  }
  return 1;
}

/* `bytes` is a wasm binary (interpreter) or an AoT file; unless `freeable` it must stay valid
 * until wamr_rt_unload (AoT's XIP code runs in place). */
int wamr_rt_load(uint8_t *bytes, uint32_t len, int freeable, const char *const names[4]) {
  char err[96] = "";
  LoadArgs args;
  if (!wamr_rt_init()) return fail("runtime init", 0);
  memset(&args, 0, sizeof args);
  args.name = "";
  args.wasm_binary_freeable = freeable != 0;
  w.module = wasm_runtime_load_ex(bytes, len, &args, err, sizeof err);
  if (!w.module) return fail("load", err);
  return instantiate(names);
}

static void deinstantiate(void) {
  wasm_runtime_destroy_exec_env(w.env);
  wasm_runtime_deinstantiate(w.inst);
}

int wamr_rt_reset(const char *const names[4]) {
  deinstantiate();
  return instantiate(names);
}

void wamr_rt_unload(void) {
  deinstantiate();
  wasm_runtime_unload(w.module);
  wasm_runtime_destroy();
}

/* Linear-memory size in bytes, as the runtime sees it. */
uint32_t wamr_rt_memory_bytes(void) {
  wasm_memory_inst_t m = wasm_runtime_get_default_memory(w.inst);
  return (uint32_t)(wasm_memory_get_cur_page_count(m) * wasm_memory_get_bytes_per_page(m));
}

uint32_t wamr_rt_call(int fn, uint32_t argc, uint32_t *argv) {
  if (!wasm_runtime_call_wasm(w.env, w.fn[fn], argc, argv)) {
    fail("trap", wasm_runtime_get_exception(w.inst));
    wasm_runtime_clear_exception(w.inst);
    return UINT32_MAX;
  }
  return argv[0];
}
