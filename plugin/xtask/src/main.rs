use std::path::{Path, PathBuf};

#[cfg(target_os = "macos")]
struct Auv2Spec {
    package: &'static str,
    bundle_name: &'static str,
    bundle_id: &'static str,
    description: &'static str,
    au_type: &'static str,
    au_subtype: &'static str,
    au_manufacturer: &'static str,
}

#[cfg(target_os = "macos")]
const AUV2_SPECS: &[Auv2Spec] = &[
    Auv2Spec {
        package: "maac-plugin",
        bundle_name: "MaaC Arranger",
        bundle_id: "dev.maac.arranger.auv2",
        description: "MaaC Arranger — AI Music-as-a-Code DAW Instrument",
        au_type: "aumu",
        au_subtype: "MArg",
        au_manufacturer: "MaaC",
    },
    Auv2Spec {
        package: "maac-listen",
        bundle_name: "MaaC Listen",
        bundle_id: "dev.maac.listen.auv2",
        description: "MaaC Listen — Zero-Latency AI DAW Mixing Analyzer",
        au_type: "aufx",
        au_subtype: "MLst",
        au_manufacturer: "MaaC",
    },
];

fn main() -> nih_plug_xtask::Result<()> {
    // `plugin/` is a standalone Cargo workspace nested inside the main `maac` repo
    // (which also has a root `Cargo.toml`). `nih_plug_xtask::chdir_workspace_root`
    // walks all the way up to the outermost `Cargo.toml`, so we explicitly anchor
    // cwd to `plugin/` before invoking `build` and `bundle`.
    let xtask_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let plugin_root = xtask_dir
        .parent()
        .expect("xtask must live inside plugin/")
        .to_path_buf();
    std::env::set_current_dir(&plugin_root)?;

    let target_dir = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| plugin_root.join("target"));

    let mut args = std::env::args().skip(1);
    let command = args.next().unwrap_or_else(|| "bundle".to_owned());
    let mut packages: Vec<String> = Vec::new();
    let mut other_args: Vec<String> = Vec::new();

    let mut iter = args.peekable();
    if iter.peek().map(String::as_str) == Some("--all") {
        let _ = iter.next();
        packages.push("maac-plugin".to_owned());
        packages.push("maac-listen".to_owned());
    } else if iter.peek().map(String::as_str) == Some("-p") {
        while iter.peek().map(String::as_str) == Some("-p") {
            let _ = iter.next();
            if let Some(pkg) = iter.next() {
                packages.push(pkg);
            }
        }
    } else if let Some(first) = iter.next() {
        if first.starts_with('-') {
            packages.push("maac-plugin".to_owned());
            other_args.push(first);
        } else {
            packages.push(first);
        }
    } else {
        packages.push("maac-plugin".to_owned());
    }
    other_args.extend(iter);

    match command.as_str() {
        "bundle" => {
            nih_plug_xtask::build(&packages, &other_args)?;
            for pkg in &packages {
                nih_plug_xtask::bundle(&target_dir, pkg, &other_args, false)?;
                maybe_bundle_auv2(&target_dir, pkg)?;
            }
            Ok(())
        }
        "bundle-universal" => {
            let mut x86_args = other_args.clone();
            x86_args.push("--target=x86_64-apple-darwin".to_owned());
            nih_plug_xtask::build(&packages, &x86_args)?;

            let mut arm_args = other_args.clone();
            arm_args.push("--target=aarch64-apple-darwin".to_owned());
            nih_plug_xtask::build(&packages, &arm_args)?;

            for pkg in &packages {
                nih_plug_xtask::bundle(&target_dir, pkg, &other_args, true)?;
                maybe_bundle_auv2(&target_dir, pkg)?;
            }
            Ok(())
        }
        other => {
            eprintln!(
                "Usage: cargo run --package xtask -- bundle [--all | maac-plugin | maac-listen] [--release]"
            );
            std::process::exit(if other == "--help" { 0 } else { 1 });
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn maybe_bundle_auv2(_target_dir: &Path, _package: &str) -> nih_plug_xtask::Result<()> {
    Ok(())
}

#[cfg(target_os = "macos")]
fn maybe_bundle_auv2(target_dir: &Path, package: &str) -> nih_plug_xtask::Result<()> {
    let Some(spec) = AUV2_SPECS.iter().find(|s| s.package == package) else {
        return Ok(());
    };

    let bundled = target_dir.join("bundled");
    let clap_bin = bundled
        .join(format!("{}.clap", spec.bundle_name))
        .join("Contents")
        .join("MacOS")
        .join(spec.bundle_name);
    if !clap_bin.is_file() {
        return Ok(());
    }

    let comp_dir = bundled.join(format!("{}.component", spec.bundle_name));
    let contents_dir = comp_dir.join("Contents");
    let macos_dir = contents_dir.join("MacOS");
    if comp_dir.exists() {
        std::fs::remove_dir_all(&comp_dir)?;
    }
    std::fs::create_dir_all(&macos_dir)?;

    let dest_bin = macos_dir.join(spec.bundle_name);
    std::fs::copy(&clap_bin, &dest_bin)?;
    std::fs::write(contents_dir.join("PkgInfo"), "BNDL????")?;

    let version = read_workspace_version(target_dir.parent().unwrap_or(Path::new(".")));
    let version_int = encode_au_version(&version);
    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>English</string>
  <key>CFBundleExecutable</key>
  <string>{bundle_name}</string>
  <key>CFBundleIdentifier</key>
  <string>{bundle_id}</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>{bundle_name}</string>
  <key>CFBundlePackageType</key>
  <string>BNDL</string>
  <key>CFBundleShortVersionString</key>
  <string>{version}</string>
  <key>CFBundleSignature</key>
  <string>????</string>
  <key>CFBundleVersion</key>
  <string>{version}</string>
  <key>CSResourcesFileMapped</key>
  <true/>
  <key>AudioComponents</key>
  <array>
    <dict>
      <key>description</key>
      <string>{description}</string>
      <key>factoryFunction</key>
      <string>GetPluginFactoryAUV2</string>
      <key>manufacturer</key>
      <string>{au_manufacturer}</string>
      <key>name</key>
      <string>MaaC: {bundle_name}</string>
      <key>sandboxSafe</key>
      <true/>
      <key>subtype</key>
      <string>{au_subtype}</string>
      <key>type</key>
      <string>{au_type}</string>
      <key>version</key>
      <integer>{version_int}</integer>
    </dict>
  </array>
</dict>
</plist>
"#,
        bundle_name = spec.bundle_name,
        bundle_id = spec.bundle_id,
        version = version,
        description = spec.description,
        au_manufacturer = spec.au_manufacturer,
        au_subtype = spec.au_subtype,
        au_type = spec.au_type,
        version_int = version_int,
    );
    std::fs::write(contents_dir.join("Info.plist"), plist)?;

    // Ad-hoc sign so macOS Apple Silicon allows immediate local auval/DAW loading.
    let _ = std::process::Command::new("codesign")
        .args(["--force", "--deep", "--sign", "-"])
        .arg(&comp_dir)
        .status();

    println!("Created an AUv2 bundle at '{}'", comp_dir.display());
    Ok(())
}

#[cfg(target_os = "macos")]
fn read_workspace_version(plugin_root: &Path) -> String {
    if let Ok(raw) = std::fs::read_to_string(plugin_root.join("Cargo.toml")) {
        for line in raw.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("version = \"") {
                if let Some(ver) = rest.strip_suffix('"') {
                    return ver.to_owned();
                }
            }
        }
    }
    "0.10.0".to_owned()
}

#[cfg(target_os = "macos")]
fn encode_au_version(version: &str) -> u32 {
    let mut parts = version.split('.');
    let major = parts
        .next()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0)
        .min(255);
    let minor = parts
        .next()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0)
        .min(255);
    let patch = parts
        .next()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0)
        .min(255);
    (major << 16) | (minor << 8) | patch
}
