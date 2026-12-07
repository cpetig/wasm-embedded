//! The board's 8 MiB IS42S16400J SDRAM on FMC bank 2 (0xD000_0000). Holds the LCD framebuffers,
//! which keeps internal SRAM free for the stack and the wasmi heap.

/// Initialise the FMC and the SDRAM; evaluates to the `Fmc` driver (keep it alive).
#[macro_export]
macro_rules! sdram_init {
    ($p:ident) => {{
        let mut sdram = embassy_stm32::fmc::Fmc::sdram_a12bits_d16bits_4banks_bank2(
            $p.FMC,
            $p.PF0, $p.PF1, $p.PF2, $p.PF3, $p.PF4, $p.PF5, $p.PF12, $p.PF13, $p.PF14, $p.PF15, $p.PG0, $p.PG1, // A0..A11
            $p.PG4, $p.PG5, // BA0, BA1
            $p.PD14, $p.PD15, $p.PD0, $p.PD1, $p.PE7, $p.PE8, $p.PE9, $p.PE10, // D0..D7
            $p.PE11, $p.PE12, $p.PE13, $p.PE14, $p.PE15, $p.PD8, $p.PD9, $p.PD10, // D8..D15
            $p.PE0, $p.PE1, // NBL0, NBL1
            $p.PB5,  // SDCKE1
            $p.PG8,  // SDCLK
            $p.PG15, // SDNCAS
            $p.PB6,  // SDNE1
            $p.PF11, // SDNRAS
            $p.PC0,  // SDNWE
            stm32_fmc::devices::is42s16400j_7::Is42s16400j {},
        );
        let base = sdram.init(&mut embassy_time::Delay) as *mut u32;
        $crate::sdram::self_test(base);
        sdram
    }};
}

pub const SIZE: usize = 8 * 1024 * 1024;

/// Quick address/data test over the whole device (one word per 4 KiB), panics on failure.
pub fn self_test(base: *mut u32) {
    let words = SIZE / 4;
    let step = 1024;
    // SAFETY: the FMC maps [base, base + SIZE) to the SDRAM; nothing else uses it yet.
    unsafe {
        for i in (0..words).step_by(step) {
            base.add(i).write_volatile((i as u32).wrapping_mul(0x9E37_79B9) ^ 0xA5A5_5A5A);
        }
        for i in (0..words).step_by(step) {
            let expect = (i as u32).wrapping_mul(0x9E37_79B9) ^ 0xA5A5_5A5A;
            let got = base.add(i).read_volatile();
            if got != expect {
                defmt::panic!("SDRAM test failed at {=usize:#x}: {=u32:#x} != {=u32:#x}", base as usize + 4 * i, got, expect);
            }
        }
    }
    defmt::info!("SDRAM ok: {=usize} MiB at {=usize:#x}", SIZE >> 20, base as usize);
}
