//! Worst-case `d` contrast over each material's substrate, at card size.
//!
//! `MATERIALS.md` §12's acceptance is stated as a contrast number, and the number that
//! binds is the one at the brightest point of the substrate, not the mean.
use mt_core::material::{Material, preview};

fn main() {
    let (w, h) = (310usize, 193usize);
    let mut buf = vec![0u8; w * h * 4];
    let theme = mt_core::theme::by_key("metalterm").unwrap();
    let mut rows: Vec<(f64, String, u32)> = Vec::new();
    for m in Material::ALL {
        preview(m, 0xffb4_6eff, w, h, &mut buf);
        let mut worst = f64::MAX;
        let mut at = 0u32;
        for y in 2..h - 2 {
            for x in 2..w - 2 {
                let i = (y * w + x) * 4;
                let c = (u32::from(buf[i]) << 24)
                    | (u32::from(buf[i + 1]) << 16)
                    | (u32::from(buf[i + 2]) << 8);
                let v = mt_core::Theme::contrast(theme.dim, c | 0xff);
                if v < worst {
                    worst = v;
                    at = c >> 8;
                }
            }
        }
        rows.push((worst, format!("{m:?}"), at));
    }
    rows.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    for (worst, name, at) in rows {
        println!("{worst:5.2}:1  {name:<20} brightest #{at:06x}");
    }
}
