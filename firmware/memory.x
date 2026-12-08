/* STM32F429ZI: 2 MiB flash, 192 KiB contiguous SRAM1-3, 64 KiB CCM (core-coupled) RAM. */
MEMORY
{
  FLASH  : ORIGIN = 0x08000000, LENGTH = 2048K
  RAM    : ORIGIN = 0x20000000, LENGTH = 192K
  CCMRAM : ORIGIN = 0x10000000, LENGTH = 64K
  /* IS42S16400J on FMC SDRAM bank 2; usable only after main() initialises the FMC. */
  SDRAM  : ORIGIN = 0xD0000000, LENGTH = 8M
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

  /* Linear memory of the wasm2c engine (feature `wasm2c`), next to synth's in CCM. */
  .w2c_linmem (NOLOAD) : ALIGN(8)
  {
    KEEP(*(.w2c_linmem .w2c_linmem.*));
  } > CCMRAM

  /* Memories 1..n of the multi-memory module (feature `multi`) in internal SRAM, largest
     alignment (= MPU region size) first to keep the padding small. */
  .multi_linmem (NOLOAD) : ALIGN(8)
  {
    KEEP(*(SORT_BY_ALIGNMENT(.multi_mem .multi_mem.*)));
  } > RAM

  /* LCD framebuffers. Never touched before the FMC is initialised, hence NOLOAD (no zeroing). */
  .sdram (NOLOAD) : ALIGN(64)
  {
    KEEP(*(.sdram .sdram.*));
  } > SDRAM
} INSERT AFTER .got;
