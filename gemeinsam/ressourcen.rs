// Bettet Icon, Manifest (asInvoker, DPI) und Versionsinfo in jede der EXEs ein.
// Name und Version kommen aus der Cargo.toml des Programms.
use std::{env, fs, path::Path, path::PathBuf, process::Command};

fn main() {
    let hier = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let wurzel = hier.ancestors().find(|d| d.join("gemeinsam/res").is_dir()).expect("gemeinsam/res").to_path_buf();
    let res = wurzel.join("gemeinsam/res");
    for f in ["app.manifest", "app.ico"] {
        println!("cargo:rerun-if-changed={}", res.join(f).display());
    }
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let version = env::var("CARGO_PKG_VERSION").unwrap();
    let beschreibung = env::var("CARGO_PKG_DESCRIPTION").unwrap();
    let name = beschreibung.split(" - ").next().unwrap().to_string();
    let exe = format!("{}.exe", name.to_lowercase());
    let zahlen = version.replace('.', ",");
    let rc = format!(
        r#"1 ICON "app.ico"
1 24 "app.manifest"

1 VERSIONINFO
FILEVERSION {zahlen},0
PRODUCTVERSION {zahlen},0
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040704B0"
    BEGIN
      VALUE "CompanyName", "Bitwedel"
      VALUE "FileDescription", "{beschreibung}"
      VALUE "FileVersion", "{version}"
      VALUE "ProductName", "{name}"
      VALUE "ProductVersion", "{version}"
      VALUE "OriginalFilename", "{exe}"
      VALUE "LegalCopyright", "(c) Bitwedel"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x407, 1200
  END
END
"#
    );
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let (rc_datei, obj) = (out.join("app.rc"), out.join("app_res.o"));
    fs::write(&rc_datei, rc).unwrap();
    let windres = env::var("WINDRES").unwrap_or_else(|_| "x86_64-w64-mingw32-windres".into());
    let status = Command::new(windres)
        .args(["--output-format=coff", "--include-dir"])
        .arg(Path::new(&res))
        .arg("--input")
        .arg(&rc_datei)
        .arg("--output")
        .arg(&obj)
        .status()
        .expect("windres nicht gefunden");
    assert!(status.success(), "windres fehlgeschlagen");
    println!("cargo:rustc-link-arg-bins={}", obj.display());
}
