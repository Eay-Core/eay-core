//! Compiles `launcher.rs`, the program that starts the gateway at login on Windows without a window.
//! It is embedded in `eay-gateway.exe`, so a release and an update stay a single file.

use std::env::{var, var_os};
use std::path::PathBuf;
use std::process::Command;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=launcher.rs");
    if var_os("CARGO_CFG_WINDOWS").is_none() {
        return Ok(());
    }
    let exe = PathBuf::from(var("OUT_DIR")?).join("eay-gateway-login.exe");
    let mut rustc = Command::new(var("RUSTC")?);
    rustc.args(["launcher.rs", "--edition=2021", "--crate-type=bin", "-Dwarnings", "--target", &var("TARGET")?]);
    rustc.args(["-Copt-level=s", "-Cpanic=abort", "-Cstrip=symbols", "-Ctarget-feature=+crt-static", "-o"]).arg(&exe);
    if let Some(linker) = var_os("RUSTC_LINKER") {
        rustc.arg("-C").arg(format!("linker={}", linker.to_string_lossy()));
    }
    if !rustc.status()?.success() {
        return Err("cannot compile launcher.rs".into());
    }
    println!("cargo:rustc-env=EAY_GATEWAY_LAUNCHER={}", exe.display());
    Ok(())
}
