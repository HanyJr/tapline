// cargo run --release --example bench  (not shipped)
#[path = "../src/pixel.rs"]
mod pixel;
use std::time::Instant;
fn main() {
    // one 1920x1080 screen shrunk 2x, filled with a busy UI-like pattern
    let (sw, sh) = (960usize, 540usize);
    let mut s = vec![[0u8; 3]; sw * sh];
    let mut seed = 7u32;
    for y in 0..sh { for x in 0..sw {
        seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
        let band = ((x / 40 + y / 20) % 5) as u8;
        s[y * sw + x] = if seed % 13 == 0 { [(seed >> 8) as u8, (seed >> 16) as u8, (seed >> 24) as u8] } else { [230 - band * 20, 232 - band * 18, 236 - band * 15] };
    }}
    let mut btn = vec![[200u8, 60, 50]; 60 * 18];
    for y in 7..11 { for x in 12..48 { btn[y * 60 + x] = [20, 20, 30]; } }
    let t = pixel::Tpl::new(btn.clone(), 60, 18);
    let t0 = Instant::now(); let mut found = None;
    for _ in 0..20 { found = pixel::find(&s, sw, sh, &t, 0.12); }
    println!("not present: {:?} per scan, result {:?}", t0.elapsed() / 20, found);
    for y in 0..18 { for x in 0..60 { s[(400 + y) * sw + 700 + x] = btn[y * 60 + x]; } }
    let t0 = Instant::now();
    for _ in 0..20 { found = pixel::find(&s, sw, sh, &t, 0.12); }
    println!("present: {:?} per scan, result {:?}", t0.elapsed() / 20, found);
    let big = vec![[120u8, 130, 140]; 1920 * 1080];
    let t0 = Instant::now();
    for _ in 0..10 { let _ = pixel::resize(&big, 1920, 1080, 960, 540); }
    println!("shrink 1920x1080 -> 960x540: {:?}", t0.elapsed() / 10);
}
