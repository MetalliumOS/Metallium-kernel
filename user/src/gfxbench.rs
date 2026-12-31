//! `make gfx-bench` (`opt/metallium/only=18`; on a phone build, its `FAJITA_ONLY=18` flag): how long the 2D canvas takes for what a compositor asks of it.
//! Measurement only (Metallium-graphics `docs/DESIGN.md`, step 4): nothing here changes how anything behaves. Every line is one primitive on a screen-sized
//! canvas, the time of one call in microseconds and what that is in megapixels a second, so the slow ones show up against the rest and against a frame budget
//! (16.7 ms at 60 Hz).
use crate::bench::{counter, frequency};
use crate::*;
use alloc::vec;
use alloc::vec::Vec;
use metallium_gfx::{Canvas, Rect};

/// The screen the bench draws on: a phone's, the biggest the OS has (QEMU's is 1024 x 768: the numbers scale with the pixels).
const W: i32 = 1080;
const H: i32 = 2340;

fn us10(ticks: u64, freq: u64) -> u64 {
    ticks * 10_000_000 / freq.max(1) // tenths of a microsecond
}

/// Run `f` `n` times and print the mean of one call, and the speed for `pixels` pixels a call.
fn line(name: &str, freq: u64, n: u64, pixels: i64, mut f: impl FnMut(u64)) {
    f(0); // (a first call warms the caches and the page tables)
    let t0 = counter();
    for i in 1..=n {
        f(i);
    }
    let per = us10(counter() - t0, freq) / n; // tenths of a microsecond a call
    let mpix = if per == 0 { 0 } else { pixels as u64 * 10 * 10 / per }; // tenths of a megapixel a second
    println!("[client] GFX {name:<34} {:>7}.{} us/call {:>6}.{} Mpix/s", per / 10, per % 10, mpix / 10, mpix % 10);
}

pub fn run() {
    let freq = frequency();
    println!("[client] GFX canvas {W} x {H}, timer {freq} Hz");
    let mut screen: Vec<u32> = vec![0x0020_2830; (W * H) as usize];
    let (sw, sh) = (W / 2, H / 2);
    let src: Vec<u32> = (0..(sw * sh) as u32).map(|i| i.wrapping_mul(2654435761) & 0x00FF_FFFF).collect();
    let full = Rect::new(0, 0, W, H);
    let half = Rect::new(0, 0, W / 2, H / 2);
    let card = Rect::new(60, 200, W - 120, 700);
    let mut c = Canvas::new(&mut screen, W, H, W);

    line("fill, whole screen", freq, 20, (W * H) as i64, |i| c.fill(full, 0x0010_2030 + i as u32));
    line("fill_blend 50%, whole screen", freq, 10, (W * H) as i64, |_| c.fill_blend(full, 0x00FF_8800, 128));
    line("gradient_v, whole screen", freq, 10, (W * H) as i64, |_| c.gradient_v(full, 0x0020_3050, 0x0010_1820));
    line("fill_round r=40, card", freq, 10, (card.w * card.h) as i64, |_| c.fill_round(card, 40, 0x00E8_E8F0, 255));
    line("fill_round r=40 50%, card", freq, 10, (card.w * card.h) as i64, |_| c.fill_round(card, 40, 0x00E8_E8F0, 128));
    line("shadow r=24, card", freq, 5, ((card.w + 96) * (card.h + 96)) as i64, |_| c.shadow(card, 24, 8, 90, 8));
    line("blit opaque, half screen", freq, 20, (sw * sh) as i64, |_| c.blit(&src, sw, sh, sw, 0, 0));
    line("blit_round r=30, half screen", freq, 10, (sw * sh) as i64, |_| c.blit_round(&src, sw, sh, sw, 0, 0, 30, 30));
    line("blit_scaled 1:1 (alpha 255)", freq, 10, (sw * sh) as i64, |_| c.blit_scaled(&src, sw, sh, sw, half, 0, 255));
    line("blit_scaled 1:1 round r=30", freq, 10, (sw * sh) as i64, |_| c.blit_scaled(&src, sw, sh, sw, half, 30, 255));
    line("blit_scaled down to 3/4, alpha 200", freq, 10, (sw * 3 / 4 * sh * 3 / 4) as i64, |_| {
        c.blit_scaled(&src, sw, sh, sw, Rect::new(10, 10, sw * 3 / 4, sh * 3 / 4), 0, 200)
    });
    let msg = "The quick brown fox jumps over the lazy dog 0123456789 -- Metallium";
    line("text scale 2, 66 chars", freq, 200, 66 * 10 * 18, |_| {
        c.text(20, 20, 2, 0x00FF_FFFF, 255, msg);
    });
    line("text scale 4, 66 chars", freq, 100, 66 * 20 * 36, |_| {
        c.text(20, 20, 4, 0x00FF_FFFF, 255, msg);
    });
    let poly = [(100, 100), (900, 150), (800, 900), (150, 700)];
    line("fill_poly, 800 x 800 quad", freq, 5, 800 * 800, |_| c.fill_poly(&poly, 0x0040_C080, 255));
    line("line 6 px, corner to corner", freq, 20, 2500 * 6, |_| c.line((0, 0), (W - 1, H - 1), 6, 0x00FF_FFFF, 255));
    line("fill_disc r=200", freq, 10, 125_000, |_| c.fill_disc((540, 1100), 200, 0x00C0_4040, 255));
    // a frame of a typical screen: background, three cards with shadows, a block of text, a window blit
    line("a typical frame (all of the above)", freq, 3, (W * H) as i64, |_| {
        c.gradient_v(full, 0x0020_3050, 0x0010_1820);
        for k in 0..3 {
            let r = Rect::new(60, 120 + k * 360, W - 120, 320);
            c.shadow(r, 24, 8, 90, 8);
            c.fill_round(r, 32, 0x00F0_F0F8, 255);
            c.text(100, 160 + k * 360, 3, 0x0020_2830, 255, msg);
        }
        c.blit_round(&src, sw, sh, sw, 270, 1250, 24, 24);
    });
    println!("[client] GFX done");
}
