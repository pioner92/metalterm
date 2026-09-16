//! Release symbols: one merged universal dSYM kept beside the bundle, then `strip -x`.

use super::*;

pub(super) fn prepare_distribution_symbols(
    root: &Path,
    binary: &Path,
    architecture_binaries: &[PathBuf],
) -> Result<(), String> {
    if architecture_binaries.len() != UNIVERSAL_TARGETS.len() {
        return Err(format!(
            "release symbols need {} architecture binaries, got {}",
            UNIVERSAL_TARGETS.len(),
            architecture_binaries.len()
        ));
    }
    let dsym = root.join("dist").join(format!("{APP_NAME}.app.dSYM"));
    if dsym.exists() {
        fs::remove_dir_all(&dsym)
            .map_err(|error| format!("clearing {}: {error}", dsym.display()))?;
    }
    let dwarf_dir = dsym.join("Contents/Resources/DWARF");
    fs::create_dir_all(&dwarf_dir)
        .map_err(|error| format!("creating {}: {error}", dwarf_dir.display()))?;
    let architecture_dwarfs = architecture_binaries
        .iter()
        .map(|executable| {
            let name = executable
                .file_name()
                .ok_or_else(|| format!("binary has no file name: {}", executable.display()))?;
            let source = executable.with_file_name(format!("{}.dSYM", name.to_string_lossy()));
            find_dsym_binary(&source)
        })
        .collect::<Result<Vec<_>, String>>()?;
    let dwarf = dwarf_dir.join(APP_NAME);
    run(
        "lipo",
        &[
            "-create".as_ref(),
            architecture_dwarfs[0].as_os_str(),
            architecture_dwarfs[1].as_os_str(),
            "-output".as_ref(),
            dwarf.as_os_str(),
        ],
    )?;
    fs::write(dsym.join("Contents/Info.plist"), dsym_info_plist())
        .map_err(|error| format!("writing dSYM Info.plist: {error}"))?;
    verify_universal_binary(&dwarf)?;
    run(
        "xcrun",
        &["strip".as_ref(), "-x".as_ref(), binary.as_os_str()],
    )?;
    verify_matching_dsym_uuids(binary, &dsym)?;
    println!(
        "xtask: retained release symbols in {} and stripped local symbols from the app",
        dsym.display()
    );
    Ok(())
}

pub(super) fn find_dsym_binary(dsym: &Path) -> Result<PathBuf, String> {
    let directory = dsym.join("Contents/Resources/DWARF");
    let mut files = Vec::new();
    for entry in fs::read_dir(&directory)
        .map_err(|error| format!("reading {}: {error}", directory.display()))?
    {
        let path = entry
            .map_err(|error| format!("reading entry in {}: {error}", directory.display()))?
            .path();
        if path.is_file() {
            files.push(path);
        }
    }
    if files.len() != 1 {
        return Err(format!(
            "{} must contain exactly one DWARF binary, found {}",
            directory.display(),
            files.len()
        ));
    }
    Ok(files.pop().expect("length checked"))
}

pub(super) fn verify_matching_dsym_uuids(binary: &Path, dsym: &Path) -> Result<(), String> {
    let uuids = |path: &Path| -> Result<Vec<String>, String> {
        let output = Command::new("xcrun")
            .args(["dwarfdump", "--uuid"])
            .arg(path)
            .output()
            .map_err(|error| format!("xcrun dwarfdump: {error}"))?;
        if !output.status.success() {
            return Err(format!(
                "dwarfdump --uuid {} failed: {}",
                path.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(parse_dwarfdump_uuids(&output.stdout))
    };
    let binary_uuids = uuids(binary)?;
    let dsym_uuids = uuids(dsym)?;
    if binary_uuids != dsym_uuids || binary_uuids.len() != UNIVERSAL_TARGETS.len() {
        return Err(format!(
            "dSYM UUIDs do not match the universal executable: binary={binary_uuids:?}, dSYM={dsym_uuids:?}"
        ));
    }
    Ok(())
}

pub(super) fn parse_dwarfdump_uuids(output: &[u8]) -> Vec<String> {
    let mut uuids = String::from_utf8_lossy(output)
        .lines()
        .filter(|line| line.starts_with("UUID: "))
        .filter_map(|line| line.split_whitespace().nth(1).map(str::to_owned))
        .collect::<Vec<_>>();
    uuids.sort_unstable();
    uuids
}

pub(super) fn dsym_info_plist() -> &'static str {
    r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleDevelopmentRegion</key><string>en</string>
<key>CFBundleExecutable</key><string>Metalterm</string>
<key>CFBundleIdentifier</key><string>dev.metalterm.Metalterm.dSYM</string>
<key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
<key>CFBundlePackageType</key><string>dSYM</string>
<key>CFBundleSignature</key><string>????</string>
<key>CFBundleVersion</key><string>1</string>
</dict></plist>
"#
}
