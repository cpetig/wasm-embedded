//! 2.4" QVGA panel of the STM32F429I-DISC1: ILI9341 in RGB-interface mode, scanned out by the LTDC.
//!
//! Two 8-bit palette (L8 + CLUT) framebuffers in external SDRAM (2 x 75 KiB): the dashboard is
//! redrawn completely into the back buffer and swapped in at vertical blank, so there is no tearing
//! and no flicker. Panel bring-up follows embassy/examples/stm32f4/src/bin/lcd.rs.

use core::convert::Infallible;
use core::ptr::addr_of_mut;

use embassy_stm32::gpio::Output;
use embassy_stm32::ltdc::{self, Ltdc, LtdcConfiguration, LtdcLayer, LtdcLayerConfig, RgbColor};
use embassy_stm32::mode::Blocking;
use embassy_stm32::peripherals::LTDC;
use embassy_stm32::spi::{Spi, mode::Master};
use embassy_time::Timer;
use embedded_graphics::pixelcolor::raw::RawU8;
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::Rectangle;

pub const W: usize = 240;
pub const H: usize = 320;

/// A palette index. The CLUT below defines what each index looks like.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Pal(pub u8);

impl PixelColor for Pal {
    type Raw = RawU8;
}

impl Pal {
    pub const BG: Pal = Pal(0);
    pub const FG: Pal = Pal(1);
    pub const DIM: Pal = Pal(2);
    pub const PANEL: Pal = Pal(3);
    pub const GREEN: Pal = Pal(4);
    pub const RED: Pal = Pal(5);
    pub const AMBER: Pal = Pal(6);
    /// WebAssembly brand purple.
    pub const WASM: Pal = Pal(7);
    /// Rust orange.
    pub const RUST: Pal = Pal(8);
    pub const CYAN: Pal = Pal(9);
    pub const GRID: Pal = Pal(10);
}

const fn rgb(red: u8, green: u8, blue: u8) -> RgbColor {
    RgbColor { red, green, blue }
}

const PALETTE: [RgbColor; 11] = [
    rgb(0x10, 0x12, 0x18), // BG
    rgb(0xf0, 0xf0, 0xf0), // FG
    rgb(0x80, 0x86, 0x90), // DIM
    rgb(0x1e, 0x22, 0x2c), // PANEL
    rgb(0x3c, 0xc8, 0x6e), // GREEN
    rgb(0xf0, 0x46, 0x46), // RED
    rgb(0xf5, 0xb4, 0x2a), // AMBER
    rgb(0x65, 0x4f, 0xf0), // WASM
    rgb(0xde, 0x6a, 0x2e), // RUST
    rgb(0x40, 0xc0, 0xe8), // CYAN
    rgb(0x30, 0x36, 0x42), // GRID
];

#[repr(C, align(64))]
struct Fb([u8; W * H]);

/// In SDRAM (memory.x): `Display::new` must only run after the FMC is initialised.
#[unsafe(link_section = ".sdram")]
static mut FBS: [Fb; 2] = [Fb([0; W * H]), Fb([0; W * H])];

pub type PanelSpi = Spi<'static, Blocking, Master>;

pub struct Display {
    ltdc: Ltdc<'static, LTDC, ltdc::Rgb666>,
    front: usize,
}

impl Display {
    /// Bring up the panel over SPI, then hand scan-out to the LTDC. Call once.
    pub async fn new(mut ltdc: Ltdc<'static, LTDC, ltdc::Rgb666>, mut spi: PanelSpi, mut cs: Output<'static>, mut dc: Output<'static>) -> Self {
        ili9341_init(&mut spi, &mut cs, &mut dc).await;

        ltdc.init(&LtdcConfiguration {
            active_width: W as u16,
            active_height: H as u16,
            h_back_porch: 20,
            h_front_porch: 10,
            v_back_porch: 2,
            v_front_porch: 4,
            h_sync: 10,
            v_sync: 2,
            h_sync_polarity: ltdc::PolarityActive::ActiveLow,
            v_sync_polarity: ltdc::PolarityActive::ActiveLow,
            data_enable_polarity: ltdc::PolarityActive::ActiveLow,
            pixel_clock_polarity: ltdc::PolarityEdge::FallingEdge,
        });

        let mut clut = [RgbColor::default(); 256];
        clut[..PALETTE.len()].copy_from_slice(&PALETTE);
        ltdc.init_layer(
            &LtdcLayerConfig {
                layer: LtdcLayer::Layer1,
                pixel_format: ltdc::PixelFormat::L8,
                window_x0: 0,
                window_x1: W as u16,
                window_y0: 0,
                window_y1: H as u16,
            },
            Some(&clut),
        );

        let mut this = Display { ltdc, front: 1 };
        this.back().clear(Pal::BG).unwrap();
        this.present().await;
        this
    }

    /// The buffer that is *not* being scanned out.
    pub fn back(&mut self) -> Canvas<'_> {
        // SAFETY: the LTDC only reads FBS[front]; `&mut self` makes this the only writer.
        let fb = unsafe { &mut (*addr_of_mut!(FBS))[1 - self.front].0 };
        Canvas(fb)
    }

    /// Swap buffers at the next vertical blank.
    pub async fn present(&mut self) {
        let back = 1 - self.front;
        // SAFETY: only the address is taken.
        let ptr = unsafe { (*addr_of_mut!(FBS))[back].0.as_ptr() };
        if let Err(e) = self.ltdc.set_buffer(LtdcLayer::Layer1, ptr as *const ()).await {
            defmt::warn!("LTDC: {}", e);
        }
        self.front = back;
    }
}

/// embedded-graphics target over one L8 framebuffer.
pub struct Canvas<'a>(&'a mut [u8; W * H]);

impl OriginDimensions for Canvas<'_> {
    fn size(&self) -> Size {
        Size::new(W as u32, H as u32)
    }
}

impl DrawTarget for Canvas<'_> {
    type Color = Pal;
    type Error = Infallible;

    fn draw_iter<I: IntoIterator<Item = Pixel<Pal>>>(&mut self, pixels: I) -> Result<(), Infallible> {
        for Pixel(p, c) in pixels {
            if (0..W as i32).contains(&p.x) && (0..H as i32).contains(&p.y) {
                self.0[p.y as usize * W + p.x as usize] = c.0;
            }
        }
        Ok(())
    }

    fn fill_solid(&mut self, area: &Rectangle, color: Pal) -> Result<(), Infallible> {
        let a = area.intersection(&self.bounding_box());
        if let Some(br) = a.bottom_right() {
            for y in a.top_left.y..=br.y {
                let row = y as usize * W;
                self.0[row + a.top_left.x as usize..=row + br.x as usize].fill(color.0);
            }
        }
        Ok(())
    }

    fn clear(&mut self, color: Pal) -> Result<(), Infallible> {
        self.0.fill(color.0);
        Ok(())
    }
}

// ILI9341 init for RGB-interface mode; command sequence from the Embassy example
// (derived from https://github.com/STMicroelectronics/stm32-ili9341).
async fn ili9341_init(spi: &mut PanelSpi, cs: &mut Output<'_>, dc: &mut Output<'_>) {
    let mut cmd = |c: u8, data: &[u8]| {
        cs.set_low();
        dc.set_low();
        spi.blocking_write(&[c]).unwrap();
        if !data.is_empty() {
            dc.set_high();
            spi.blocking_write(data).unwrap();
        }
        cs.set_high();
    };
    cmd(0xCA, &[0xC3, 0x08, 0x50]);
    cmd(0xCF, &[0x00, 0xC1, 0x30]); // POWERB
    cmd(0xED, &[0x64, 0x03, 0x12, 0x81]); // POWER_SEQ
    cmd(0xE8, &[0x85, 0x00, 0x78]); // DTCA
    cmd(0xCB, &[0x39, 0x2C, 0x00, 0x34, 0x02]); // POWERA
    cmd(0xF7, &[0x20]); // PRC
    cmd(0xEA, &[0x00, 0x00]); // DTCB
    cmd(0xB1, &[0x00, 0x1B]); // FRMCTR1
    cmd(0xB6, &[0x0A, 0xA2]); // DFC
    cmd(0xC0, &[0x10]); // POWER1
    cmd(0xC1, &[0x10]); // POWER2
    cmd(0xC5, &[0x45, 0x15]); // VCOM1
    cmd(0xC7, &[0x90]); // VCOM2
    cmd(0x36, &[0xC8]); // MAC
    cmd(0xF2, &[0x00]); // 3GAMMA_EN
    cmd(0xB0, &[0xC2]); // RGB_INTERFACE
    cmd(0xB6, &[0x0A, 0xA7, 0x27, 0x04]); // DFC
    cmd(0x2A, &[0x00, 0x00, 0x00, 0xEF]); // COLUMN_ADDR 0..239
    cmd(0x2B, &[0x00, 0x00, 0x01, 0x3F]); // PAGE_ADDR 0..319
    cmd(0xF6, &[0x01, 0x00, 0x06]); // INTERFACE
    cmd(0x2C, &[]); // GRAM
    Timer::after_millis(200).await;
    let mut cmd = |c: u8, data: &[u8]| {
        cs.set_low();
        dc.set_low();
        spi.blocking_write(&[c]).unwrap();
        if !data.is_empty() {
            dc.set_high();
            spi.blocking_write(data).unwrap();
        }
        cs.set_high();
    };
    cmd(0x26, &[0x01]); // GAMMA
    cmd(0xE0, &[0x0F, 0x29, 0x24, 0x0C, 0x0E, 0x09, 0x4E, 0x78, 0x3C, 0x09, 0x13, 0x05, 0x17, 0x11, 0x00]);
    cmd(0xE1, &[0x00, 0x16, 0x1B, 0x04, 0x11, 0x07, 0x31, 0x33, 0x42, 0x05, 0x0C, 0x0A, 0x28, 0x2F, 0x0F]);
    cmd(0x11, &[]); // SLEEP_OUT
    Timer::after_millis(200).await;
    let mut cmd = |c: u8| {
        cs.set_low();
        dc.set_low();
        spi.blocking_write(&[c]).unwrap();
        cs.set_high();
    };
    cmd(0x29); // DISPLAY_ON
    cmd(0x2C); // GRAM
}

/// Construct the panel SPI, control pins and LTDC from the board's peripherals.
#[macro_export]
macro_rules! lcd_peripherals {
    ($p:ident, $irqs:ident) => {{
        use embassy_stm32::gpio::{Level, Output, Speed};
        let cs = Output::new($p.PC2, Level::High, Speed::VeryHigh);
        let dc = Output::new($p.PD13, Level::High, Speed::VeryHigh);
        let mut spi_cfg = embassy_stm32::spi::Config::default();
        spi_cfg.frequency = embassy_stm32::time::Hertz(10_000_000);
        spi_cfg.mode = embassy_stm32::spi::MODE_0;
        let spi = embassy_stm32::spi::Spi::new_blocking_txonly($p.SPI5, $p.PF7, $p.PF9, spi_cfg);
        let ltdc = embassy_stm32::ltdc::Ltdc::<_, embassy_stm32::ltdc::Rgb666>::new_with_pins(
            $p.LTDC, $p.PG7, $p.PC6, $p.PA4, $p.PF10,
            $p.PD6, $p.PG11, $p.PG12, $p.PA3, $p.PB8, $p.PB9, // B2..B7
            $p.PA6, $p.PG10, $p.PB10, $p.PB11, $p.PC7, $p.PD3, // G2..G7
            $p.PC10, $p.PB0, $p.PA11, $p.PA12, $p.PB1, $p.PG6, // R2..R7
            $irqs,
        );
        (ltdc, spi, cs, dc)
    }};
}
