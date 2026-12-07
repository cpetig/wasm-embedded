/* STM32F429ZI: 2 MiB flash, 192 KiB contiguous SRAM1-3, 64 KiB CCM (core-coupled) RAM. */
MEMORY
{
  FLASH  : ORIGIN = 0x08000000, LENGTH = 2048K
  RAM    : ORIGIN = 0x20000000, LENGTH = 192K
  CCMRAM : ORIGIN = 0x10000000, LENGTH = 64K
}

/* The wasm module's linear memory (exactly one 64 KiB page) lives in CCM RAM: zero-wait-state,
   private to the CPU, and fully separate from the firmware's own RAM. Initialised at runtime
   by the embedder (data segments), hence NOLOAD.
   Inserted after .got, the last section of cortex-m-rt's link.x: inserting it after .bss would
   move the location counter into CCM before `__ebss = .;`, and Reset would then "zero" from
   SRAM up through the whole address space into CCM (an imprecise BusFault before main). */
SECTIONS
{
  .wasm_linmem (NOLOAD) : ALIGN(8)
  {
    KEEP(*(.wasm_linmem .wasm_linmem.*));
  } > CCMRAM
} INSERT AFTER .got;
