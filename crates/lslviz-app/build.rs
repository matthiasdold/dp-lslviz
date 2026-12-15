//! Build script: on Windows (MSVC), embeds the program icon and version
//! information into `dp-lslviz.exe` and `dp-lslviz-cli.exe`, so Explorer, the
//! taskbar and the file's Properties show them.
//!
//! No dependencies: it writes a small resource script (`.rc`), compiles it
//! with Microsoft's resource compiler `rc.exe` from the Windows SDK (which
//! the MSVC toolchain needs anyway), and hands the result (`.res`) to the
//! linker. Elsewhere, or if `rc.exe` isn't found, it does nothing: the
//! program then just has no icon in Explorer.
//!
//! (A build script is a small Rust program cargo compiles and runs before
//! the crate itself, like a `setup.py` step; `println!("cargo:…")` lines are
//! instructions back to cargo.)

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    let icon = Path::new("../../packaging/icons/dp-lslviz.ico");
    println!("cargo:rerun-if-changed={}", icon.display());
    println!("cargo:rerun-if-changed=build.rs");

    // CARGO_CFG_* describe the target we build for (not the machine we run on).
    let windows_msvc = env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    if !windows_msvc {
        return;
    }
    let Some(rc) = find_rc() else {
        println!("cargo:warning=rc.exe (Windows SDK) not found: building without an icon");
        return;
    };

    let out = PathBuf::from(env::var("OUT_DIR").expect("cargo sets OUT_DIR"));
    let icon = icon
        .canonicalize()
        .expect("packaging/icons/dp-lslviz.ico exists");
    let script = out.join("dp-lslviz.rc");
    let res = out.join("dp-lslviz.res");
    std::fs::write(&script, resource_script(&icon)).expect("write the .rc file");

    let status = Command::new(&rc)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res)
        .arg(&script)
        .status()
        .expect("run rc.exe");
    assert!(status.success(), "rc.exe failed on {}", script.display());

    // link.exe takes compiled resources (.res) as ordinary inputs. `-bins`:
    // only our executables, not the library or the tests.
    println!("cargo:rustc-link-arg-bins={}", res.display());
}

/// The resource script: icon 1 (Windows shows the lowest-numbered icon as the
/// file's icon) and a version block. Numbers instead of the SDK's names
/// (e.g. 1 = VS_VERSION_INFO), so no SDK headers have to be found.
fn resource_script(icon: &Path) -> String {
    let v = |name: &str| env::var(name).unwrap_or_else(|_| "0".into());
    let (major, minor, patch) = (
        v("CARGO_PKG_VERSION_MAJOR"),
        v("CARGO_PKG_VERSION_MINOR"),
        v("CARGO_PKG_VERSION_PATCH"),
    );
    let version = env::var("CARGO_PKG_VERSION").unwrap_or_default();
    // Backslashes in .rc strings must be doubled. canonicalize() gives a
    // `\\?\C:\…` path; rc.exe wants the plain form.
    let icon = icon.display().to_string();
    let icon = icon.trim_start_matches(r"\\?\").replace('\\', "\\\\");
    format!(
        r#"1 ICON "{icon}"

1 VERSIONINFO
FILEVERSION {major},{minor},{patch},0
PRODUCTVERSION {major},{minor},{patch},0
FILEOS 0x40004
FILETYPE 0x1
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "CompanyName", "Dareplane"
      VALUE "FileDescription", "dp-lslviz: viewer for LSL streams and XDF files"
      VALUE "FileVersion", "{version}"
      VALUE "LegalCopyright", "Copyright (c) 2026 Matthias Dold. MIT License."
      VALUE "ProductName", "dp-lslviz"
      VALUE "ProductVersion", "{version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#
    )
}

/// Finds `rc.exe`: on the PATH (a Visual Studio developer prompt), else the
/// newest Windows 10/11 SDK under "Windows Kits".
fn find_rc() -> Option<PathBuf> {
    if Command::new("rc.exe").arg("/?").output().is_ok() {
        return Some(PathBuf::from("rc.exe"));
    }
    let arch = match env::var("HOST").unwrap_or_default() {
        h if h.starts_with("aarch64") => "arm64",
        _ => "x64",
    };
    let program_files = env::var_os("ProgramFiles(x86)")?;
    let bin = Path::new(&program_files).join(r"Windows Kits\10\bin");
    let mut versions: Vec<PathBuf> = std::fs::read_dir(&bin)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.join(arch).join("rc.exe").is_file())
        .collect();
    // Folder names are versions ("10.0.22621.0"); compare them numerically.
    versions.sort_by_key(|p| {
        p.file_name().and_then(|n| n.to_str()).map(|n| {
            n.split('.')
                .map(|x| x.parse::<u32>().unwrap_or(0))
                .collect::<Vec<_>>()
        })
    });
    versions.pop().map(|p| p.join(arch).join("rc.exe"))
}
