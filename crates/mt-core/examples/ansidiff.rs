//! Prints every theme's ANSI 16, for diffing against `palettes.resolved.json`.

fn main() {
    for theme in mt_core::THEMES {
        let row: Vec<String> = theme
            .ansi()
            .iter()
            .map(|rgba| format!("#{:06x}", rgba >> 8))
            .collect();
        println!("{} {}", theme.key, row.join(" "));
    }
}
