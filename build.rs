// Bettet Icon, Manifest (asInvoker, DPI) und Versionsinfo in die EXE ein.
use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=res/app.rc");
    println!("cargo:rerun-if-changed=res/app.manifest");
    println!("cargo:rerun-if-changed=res/app.ico");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out = PathBuf::from(env::var("OUT_DIR").unwrap()).join("app_res.o");
    let windres = env::var("WINDRES").unwrap_or_else(|_| "x86_64-w64-mingw32-windres".into());
    let status = Command::new(windres)
        .args(["--input", "res/app.rc", "--output-format=coff", "--include-dir", "res", "--output"])
        .arg(&out)
        .status()
        .expect("windres nicht gefunden");
    assert!(status.success(), "windres fehlgeschlagen");
    println!("cargo:rustc-link-arg={}", out.display());
}
