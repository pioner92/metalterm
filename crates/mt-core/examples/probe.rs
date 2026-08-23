//! Substrate control points, diffed against the design's published samples.
//!
//! The design's check 5: the samples within ±2/255 at `gm = sh = 1.0`. `preview` is base +
//! lighting + AO only, which is exactly what §8.2 specifies, so this is a like-for-like
//! comparison rather than an approximation of one.

use mt_core::Material;

/// §8.2's sample points, in points, for a 1240 × 772 window.
const POINTS: [(&str, usize, usize); 10] = [
    ("window top-left     (24, 24)", 24, 24),
    ("titlebar centre    (620, 29)", 620, 29),
    ("tab strip row      (620, 46)", 620, 46),
    ("feed centre       (620, 400)", 620, 400),
    ("feed left gutter   (40, 400)", 40, 400),
    ("dock hairline row (620, 694)", 620, 694),
    ("dock interior     (620, 716)", 620, 716),
    ("status bar centre (620, 755)", 620, 755),
    ("bottom-right     (1216, 748)", 1216, 748),
    ("glow anchor       (174, 741)", 174, 741),
];

/// The four materials `MATERIALS.md` §8.2 publishes a sample table for, and the order
/// their rows are in below.
///
/// Everything else — light mode's four, and the four §14/`MATERIALS_SHELVED.md` specify
/// without approving — is printed after the diff rather than checked against nothing.
/// **This list, not `!is_light()`, is what the diff loop walks.** It used to filter on
/// darkness and index `EXPECTED` by the enumeration counter, which was the same thing
/// while every dark material had a published row and panics past the fourth now that
/// four more darks exist.
const PUBLISHED: [Material; 4] = [
    Material::AnodisedObsidian,
    Material::DarkCeramic,
    Material::CarbonSurface,
    Material::SmokedGlass,
];

/// The table, in [`PUBLISHED`] order: Obsidian, Ceramic, Carbon, Glass.
const EXPECTED: [[u32; 10]; 4] = [
    // 10 Anodised Obsidian
    [
        0x131215, 0x121114, 0x111014, 0x0c0b0e, 0x0f0f12, 0x09090b, 0x09080a, 0x080709, 0x050507,
        0x130f0e,
    ],
    // 05 Dark Ceramic
    [
        0x12131a, 0x181921, 0x181920, 0x111217, 0x131419, 0x111114, 0x111114, 0x111113, 0x0d0c0e,
        0x18181b,
    ],
    // 02 Carbon Surface
    [
        0x121316, 0x131418, 0x131418, 0x0e0f13, 0x101114, 0x0b0b0f, 0x0b0b0e, 0x0a0a0d, 0x0b0b0e,
        0x09090b,
    ],
    // 07 Smoked Glass
    [
        0x14171c, 0x111319, 0x111318, 0x0c0e12, 0x0f1015, 0x090b0e, 0x090a0d, 0x090a0d, 0x0d0d0f,
        0x07080b,
    ],
];

fn main() {
    let (w, h) = (1240usize, 772usize);
    let mut buf = vec![0u8; w * h * 4];
    let mut worst = 0i32;

    for (slot, material) in PUBLISHED.iter().enumerate() {
        mt_core::material::preview(*material, 0xffb4_6eff, w, h, &mut buf);
        println!("\n{}", material.name());
        for (index, (label, x, y)) in POINTS.iter().enumerate() {
            let i = (y * w + x) * 4;
            let (r, g, b) = (buf[i], buf[i + 1], buf[i + 2]);
            let want = EXPECTED[slot][index];
            let (wr, wg, wb) = (
                ((want >> 16) & 0xff) as u8,
                ((want >> 8) & 0xff) as u8,
                (want & 0xff) as u8,
            );
            let d = [
                i32::from(r) - i32::from(wr),
                i32::from(g) - i32::from(wg),
                i32::from(b) - i32::from(wb),
            ];
            let max = d.iter().map(|v| v.abs()).max().unwrap();
            worst = worst.max(max);
            println!(
                "  {label}  got #{r:02x}{g:02x}{b:02x}  want #{want:06x}  d {:+} {:+} {:+}{}",
                d[0],
                d[1],
                d[2],
                if max > 2 { "   <-- OUT" } else { "" }
            );
        }
    }
    println!("\nworst channel error: {worst}/255 (§11 check 5 allows 2)");

    // The light four, printed rather than diffed: these are the numbers to paste into a
    // `MATERIALS_LIGHT.md` sample table if one is ever published, and the numbers to diff
    // a build screenshot against in the meantime. §10 asks for the comparison to be made
    // with `brightness(.56) contrast(4.4…5)` applied first — on a near-white surface a
    // brightness lift clips to white and shows nothing.
    for material in Material::ALL.iter().filter(|m| !PUBLISHED.contains(m)) {
        mt_core::material::preview(*material, 0xffb4_6eff, w, h, &mut buf);
        println!("\n{} (no published table)", material.name());
        for (label, x, y) in &POINTS {
            let i = (y * w + x) * 4;
            println!(
                "  {label}  #{:02x}{:02x}{:02x}",
                buf[i],
                buf[i + 1],
                buf[i + 2]
            );
        }
    }
}
