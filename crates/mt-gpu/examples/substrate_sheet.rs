//! Renders every material's substrate headlessly and writes one raw BGRA8 file each.
//!
//! `MATERIALS.md` §13 is "diffing against the reference", and the reference is a browser
//! render of the same layer stack. This is the other half of that: pass 0 on its own, at
//! the size the reference is authored at, with no glyphs and no chrome over it, so a
//! difference is the material and not the composite.
//!
//! ```text
//! cargo run -p mt-gpu --example substrate_sheet -- /tmp/sheet
//! ```
//!
//! Output is `<dir>/<key>.bgra` plus a one-line `<dir>/manifest.txt` carrying the
//! dimensions — raw rather than PNG because a PNG encoder is a dependency this crate
//! does not otherwise need, and every tool that opens one of these is a script.

use mt_core::material::Material;
use mt_core::theme;
use mt_gpu::context::Pipelines;
use mt_gpu::gpu::Gpu;
use mt_gpu::offscreen::Offscreen;
use mt_gpu::substrate::{ChromeBands, MaterialTiles, Substrate};
use objc2_metal::{MTLClearColor, MTLPixelFormat};

/// The size `Metalterm Materials.dc.html` renders its previews at (§13).
const W: usize = 1240;
const H: usize = 772;

fn main() {
    let dir = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "/tmp/sheet".into());
    std::fs::create_dir_all(&dir).expect("output directory");

    let gpu = match Gpu::new() {
        Ok(g) => g,
        Err(e) => {
            eprintln!("no Metal device: {e:?}");
            return;
        }
    };
    let format = MTLPixelFormat::BGRA8Unorm_sRGB;
    let target = Offscreen::new(&gpu, W, H, format).expect("offscreen target");
    let pipelines = Pipelines::new(&gpu, format).expect("pipelines");
    let tiles = MaterialTiles::new(&gpu).expect("tiles");
    let substrate = Substrate::default();

    for material in Material::ALL {
        // The palette a material ships as — its own, so the accent the substrate reads
        // is the one the card shows.
        let theme = theme::by_key(material.key()).expect("every material is a palette");
        // **1.0, not the 2.0 a Retina window runs at.** The target is `W x H` *pixels* and
        // every material function works in points, so a backing scale of 2 would draw the
        // window's top-left quadrant magnified — which looks like a plausible render right
        // up until a material with absolute geometry, and 16's plate is off-frame in it.
        let uniforms = substrate.uniforms(
            material,
            [W as f32, H as f32],
            1.0,
            &theme,
            ChromeBands::none(),
            (1.0, 1.0),
        );
        target.render(
            &gpu,
            MTLClearColor {
                red: 0.0,
                green: 0.0,
                blue: 0.0,
                alpha: 1.0,
            },
            |enc| {
                Substrate::encode(enc, &pipelines.substrate, &tiles, &uniforms);
            },
        );
        let pixels = target.read_bgra8();
        let path = format!("{dir}/{}.bgra", material.key());
        std::fs::write(&path, &pixels).expect("writing the frame");

        // A one-line summary per material, so a run that produced nothing is obvious
        // without opening a file: a 0-frame render still yields a picture of the clear
        // colour, and "all black" is the shape of both success and failure here.
        let (mut lo, mut hi, mut sum) = (255u8, 0u8, 0u64);
        for px in pixels.chunks_exact(4) {
            let luma = ((u16::from(px[2]) * 54 + u16::from(px[1]) * 183 + u16::from(px[0]) * 19)
                >> 8) as u8;
            lo = lo.min(luma);
            hi = hi.max(luma);
            sum += u64::from(luma);
        }
        println!(
            "{:18} luma {:>3}..{:<3} mean {:5.1}  {}",
            material.key(),
            lo,
            hi,
            sum as f64 / (W * H) as f64,
            path
        );
    }
    std::fs::write(format!("{dir}/manifest.txt"), format!("{W} {H} bgra8\n"))
        .expect("writing the manifest");
}
