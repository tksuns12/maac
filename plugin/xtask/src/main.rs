use std::path::PathBuf;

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
    if iter.peek().map(String::as_str) == Some("-p") {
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
            }
            Ok(())
        }
        other => {
            eprintln!("Usage: cargo run --package xtask -- bundle [maac-plugin] [--release]");
            std::process::exit(if other == "--help" { 0 } else { 1 });
        }
    }
}
