use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const TARGET_OS: &str = "windows";
const TARGET_ARCH: &str = "x86_64";
const VENDOR_DIR_RELATIVE: &str = "vendor/conpty/win-x64";
const CONPTY_BINARIES: [&str; 2] = ["conpty.dll", "OpenConsole.exe"];
const CARGO_BUILD_DIR_NAME: &str = "build";

fn main() -> Result<(), Box<dyn std::error::Error>> {
    for binary in CONPTY_BINARIES {
        println!("cargo:rerun-if-changed={VENDOR_DIR_RELATIVE}/{binary}");
    }

    let target_os = env::var("CARGO_CFG_TARGET_OS")?;
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH")?;
    if target_os != TARGET_OS || target_arch != TARGET_ARCH {
        return Ok(());
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?);
    let source_dir = manifest_dir.join(VENDOR_DIR_RELATIVE);
    let out_dir = PathBuf::from(env::var("OUT_DIR")?);
    let profile_dir = resolve_profile_dir(&out_dir)?;
    fs::create_dir_all(&profile_dir)?;

    for binary in CONPTY_BINARIES {
        copy_binary(&source_dir.join(binary), &profile_dir.join(binary))?;
    }

    Ok(())
}

fn resolve_profile_dir(out_dir: &Path) -> Result<PathBuf, io::Error> {
    let build_dir = out_dir
        .ancestors()
        .find(|ancestor| ancestor.file_name() == Some(OsStr::new(CARGO_BUILD_DIR_NAME)))
        .ok_or_else(|| {
            io::Error::other(format!(
                "could not locate Cargo build directory from OUT_DIR '{}'",
                out_dir.display()
            ))
        })?;
    let profile_dir = build_dir.parent().ok_or_else(|| {
        io::Error::other(format!(
            "Cargo build directory '{}' has no profile parent",
            build_dir.display()
        ))
    })?;

    if !profile_dir.is_dir() {
        return Err(io::Error::other(format!(
            "Cargo profile directory '{}' does not exist",
            profile_dir.display()
        )));
    }

    Ok(profile_dir.to_path_buf())
}

fn copy_binary(source: &Path, destination: &Path) -> Result<(), io::Error> {
    fs::copy(source, destination).map_err(|err| {
        io::Error::other(format!(
            "failed to copy '{}' to '{}': {err}",
            source.display(),
            destination.display()
        ))
    })?;
    Ok(())
}
