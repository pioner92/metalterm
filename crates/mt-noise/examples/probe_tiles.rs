//! Statistics for one tile, or for every tile. A bake is only checkable against a number.
//!
//! ```text
//! cargo run -p mt-noise --example probe_tiles -- lattice
//! ```
fn main() {
    let want = std::env::args().nth(1);
    for spec in &mt_noise::SPECS {
        if want.as_ref().is_some_and(|w| w != spec.id.name()) {
            continue;
        }
        let baked = mt_noise::bake(spec);
        let st = mt_noise::stats(&baked);
        println!(
            "{:12} {:>3}x{:<3} luma {:.3} sd {:.3} [{:.3}-{:.3}]  alpha {:.3} sd {:.3}  {} B",
            spec.id.name(),
            spec.width,
            spec.height,
            st.luma_mean,
            st.luma_sd,
            st.luma_min,
            st.luma_max,
            st.alpha_mean,
            st.alpha_sd,
            baked.len()
        );
    }
}
