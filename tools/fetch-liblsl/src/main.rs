//! `fetch-liblsl`: puts the official, pinned liblsl build next to our
//! executables.
//!
//! ```text
//! cargo fetch-liblsl                     download, verify, install
//! cargo fetch-liblsl --archive FILE      use an already downloaded file (offline labs)
//! ```
//!
//! Steps:
//! 1. pick the release file for this OS/CPU from the pinned table below;
//! 2. download it with the system `curl` (cached in `target/liblsl/`);
//! 3. **verify its SHA-256**: we are about to run this code, so only the exact
//!    file that was checked once is ever accepted;
//! 4. unpack it with the system `tar` (also handles `.zip`);
//! 5. copy the library into `target/debug/` and `target/release/`, where the
//!    loader in `lslviz-lsl` looks first.
//!
//! To move to a new liblsl version, update `VERSION` and the table (names and
//! digests from `gh api repos/sccn/liblsl/releases/tags/vX.Y.Z`).

mod sha256;

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};

const VERSION: &str = "1.17.7";
const BASE_URL: &str = "https://github.com/sccn/liblsl/releases/download/v1.17.7/";

/// One release file. `os`/`arch` use Rust's names (`std::env::consts`).
struct Asset {
    os: &'static str,
    arch: &'static str,
    file: &'static str,
    sha256: &'static str,
}

/// Pinned release files and their SHA-256 digests (from the GitHub API).
/// Linux uses the Ubuntu 22.04 ("jammy") builds: the oldest glibc offered,
/// so they also run on newer distributions. macOS uses the universal
/// xcframework (Intel + Apple Silicon in one file).
const ASSETS: &[Asset] = &[
    Asset {
        os: "linux",
        arch: "x86_64",
        file: "liblsl-1.17.7-jammy_amd64.tar.gz",
        sha256: "a73dfca12aaffe65d22599032fa6ba683e9a54e2f8e4212cfdb05d5854b86bec",
    },
    Asset {
        os: "linux",
        arch: "aarch64",
        file: "liblsl-1.17.7-jammy_arm64.tar.gz",
        sha256: "73512bd00c6c4ad88f9a4269ca3f2e42520bdb69ce52014e19690baae6496acb",
    },
    Asset {
        os: "linux",
        arch: "arm",
        file: "liblsl-1.17.7-jammy_arm.tar.gz",
        sha256: "d7e20cd3111e68deb5849014b50bff772a7ec0ba7b4ba5a198aa0e2e70de9a18",
    },
    Asset {
        os: "windows",
        arch: "x86_64",
        file: "liblsl-1.17.7-Win_amd64.zip",
        sha256: "1285c4846f705108d417f5b7e57727f7e864941692d936fa18f8e7ab9b7112e1",
    },
    Asset {
        os: "windows",
        arch: "aarch64",
        file: "liblsl-1.17.7-Win_arm64.zip",
        sha256: "cb581610684e53a8d384f3018a94d75898d5cc8d480fe29349eabad86bc3da29",
    },
    Asset {
        os: "windows",
        arch: "x86",
        file: "liblsl-1.17.7-Win_i386.zip",
        sha256: "3e9ca3f5c7f6f0e64b99f71b0f942914e2ef1e86d3129c61c8c56e375b83074e",
    },
    Asset {
        os: "macos",
        arch: "x86_64",
        file: "lsl.xcframework.1.17.zip",
        sha256: "7886450aa2abe8545417f2c7eb11a9e1b224c9e33d716cfccb13a01706d5b593",
    },
    Asset {
        os: "macos",
        arch: "aarch64",
        file: "lsl.xcframework.1.17.zip",
        sha256: "7886450aa2abe8545417f2c7eb11a9e1b224c9e33d716cfccb13a01706d5b593",
    },
];

/// The file name the loader in `lslviz-lsl` looks for next to the executable.
fn installed_name(os: &str) -> &'static str {
    match os {
        "windows" => "lsl.dll",
        "macos" => "liblsl.dylib",
        _ => "liblsl.so",
    }
}

fn main() -> Result<()> {
    let mut archive_arg: Option<PathBuf> = None;
    let mut args = std::env::args_os().skip(1);
    while let Some(a) = args.next() {
        if a == "--archive" {
            archive_arg = Some(args.next().context("--archive needs a file")?.into());
        } else {
            bail!("usage: cargo fetch-liblsl [--archive FILE]");
        }
    }

    let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
    let asset = ASSETS
        .iter()
        .find(|a| a.os == os && a.arch == arch)
        .with_context(|| format!("no official liblsl {VERSION} build for {os}/{arch}"))?;
    let target_dir = target_dir()?;
    let cache = target_dir.join("liblsl").join(VERSION);
    fs::create_dir_all(&cache).with_context(|| format!("cannot create {}", cache.display()))?;
    println!("liblsl {VERSION} for {os}/{arch}: {}", asset.file);

    let archive = match archive_arg {
        Some(p) => p,
        None => download(asset, &cache)?,
    };
    verify(&archive, asset.sha256)?;
    println!("  checksum OK (sha256 {}…)", &asset.sha256[..16]);

    let unpacked = cache.join("unpacked");
    let lib = unpack_and_find(&archive, &unpacked, os)?;
    for profile in ["debug", "release"] {
        let dir = target_dir.join(profile);
        fs::create_dir_all(&dir)?;
        let dest = dir.join(installed_name(os));
        fs::copy(&lib, &dest)
            .with_context(|| format!("cannot copy {} to {}", lib.display(), dest.display()))?;
        println!("  installed {}", dest.display());
    }
    println!("liblsl is MIT-licensed; see https://github.com/sccn/liblsl");
    Ok(())
}

/// `target/`, found from this program's own location
/// (`target/<profile>/fetch-liblsl`), so a custom `CARGO_TARGET_DIR` works too.
fn target_dir() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("cannot locate this executable")?;
    exe.parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .context("unexpected executable location; run via `cargo fetch-liblsl`")
}

/// Downloads into the cache unless a verified copy is already there.
fn download(asset: &Asset, cache: &Path) -> Result<PathBuf> {
    let dest = cache.join(asset.file);
    if dest.exists() && sha256_of(&dest)? == asset.sha256 {
        println!("  using cached {}", dest.display());
        return Ok(dest);
    }
    let partial = cache.join(format!("{}.part", asset.file));
    let url = format!("{BASE_URL}{}", asset.file);
    println!("  downloading {url}");
    let status = Command::new("curl")
        .args([
            "--fail",
            "--location",
            "--retry",
            "3",
            "--silent",
            "--show-error",
            "--output",
        ])
        .arg(&partial)
        .arg(&url)
        .status()
        .context("cannot run `curl` (it ships with Windows 10+, macOS and Linux)")?;
    ensure!(
        status.success(),
        "download failed: curl exited with {status}"
    );
    fs::rename(&partial, &dest)?;
    Ok(dest)
}

fn sha256_of(path: &Path) -> Result<String> {
    let mut f = fs::File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    let mut h = sha256::Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(sha256::hex(&h.finish()))
}

fn verify(path: &Path, expected: &str) -> Result<()> {
    let got = sha256_of(path)?;
    ensure!(
        got == expected,
        "checksum mismatch for {}\n  expected {expected}\n  got      {got}\n\
         The file is damaged or not the official release. Not installing it.",
        path.display()
    );
    Ok(())
}

/// Unpacks `archive` into a fresh `dir` and returns the library inside it.
fn unpack_and_find(archive: &Path, dir: &Path, os: &str) -> Result<PathBuf> {
    if dir.exists() {
        fs::remove_dir_all(dir).with_context(|| format!("cannot clear {}", dir.display()))?;
    }
    fs::create_dir_all(dir)?;
    let status = Command::new(tar_program())
        .arg("-xf")
        .arg(archive)
        .arg("-C")
        .arg(dir)
        .status()
        .context("cannot run `tar`")?;
    ensure!(
        status.success(),
        "unpacking {} failed: tar exited with {status}",
        archive.display()
    );

    let mut files = Vec::new();
    collect_files(dir, &mut files)?;
    find_library(&files, os).with_context(|| {
        let listing: Vec<String> = files
            .iter()
            .take(40)
            .map(|f| format!("  {}", f.display()))
            .collect();
        format!(
            "no liblsl library found in {}. Files:\n{}",
            archive.display(),
            listing.join("\n")
        )
    })
}

/// Windows: use the `tar.exe` that ships with Windows (bsdtar, which unpacks
/// `.zip`), not a GNU tar from Git Bash that may come first on the PATH.
fn tar_program() -> PathBuf {
    if cfg!(windows)
        && let Some(root) = std::env::var_os("SystemRoot")
    {
        let p = PathBuf::from(root).join("System32").join("tar.exe");
        if p.exists() {
            return p;
        }
    }
    PathBuf::from("tar")
}

/// All regular files below `dir` (symlinks are skipped, so on Linux we pick
/// the real `liblsl.so.1.x.y`, not a link to it).
fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.is_dir() {
            collect_files(&path, out)?;
        } else if meta.is_file() {
            out.push(path);
        }
    }
    Ok(())
}

/// Picks the shared library for `os` from the unpacked files.
fn find_library(files: &[PathBuf], os: &str) -> Option<PathBuf> {
    let name = |p: &PathBuf| {
        p.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string()
    };
    let mut candidates: Vec<&PathBuf> = match os {
        "windows" => files
            .iter()
            .filter(|p| name(p).eq_ignore_ascii_case("lsl.dll"))
            .collect(),
        "macos" => {
            // A plain dylib if there is one; otherwise the binary inside the
            // macOS slice of the xcframework (…/macos-…/lsl.framework/…/lsl).
            let dylibs: Vec<&PathBuf> = files
                .iter()
                .filter(|p| name(p).starts_with("liblsl") && name(p).ends_with(".dylib"))
                .collect();
            if dylibs.is_empty() {
                files
                    .iter()
                    .filter(|p| {
                        let s = p.to_string_lossy();
                        name(p) == "lsl" && s.contains("lsl.framework") && s.contains("macos")
                    })
                    .collect()
            } else {
                dylibs
            }
        }
        _ => files
            .iter()
            .filter(|p| name(p).starts_with("liblsl.so"))
            .collect(),
    };
    // Prefer the most specific name (`liblsl.so.1.17.7` over `liblsl.so`),
    // then sort for a deterministic choice.
    candidates.sort_by_key(|p| (std::cmp::Reverse(name(p).len()), (*p).clone()));
    candidates.first().map(|p| (*p).clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(v: &[&str]) -> Vec<PathBuf> {
        v.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn every_supported_platform_has_one_asset_with_a_valid_digest() {
        for (os, arch) in [
            ("linux", "x86_64"),
            ("linux", "aarch64"),
            ("windows", "x86_64"),
            ("macos", "aarch64"),
            ("macos", "x86_64"),
        ] {
            let n = ASSETS
                .iter()
                .filter(|a| a.os == os && a.arch == arch)
                .count();
            assert_eq!(n, 1, "{os}/{arch}");
        }
        for a in ASSETS {
            assert_eq!(a.sha256.len(), 64, "{}", a.file);
            assert!(
                a.sha256
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            );
        }
    }

    #[test]
    fn finds_the_library_for_each_os() {
        let linux = paths(&[
            "x/include/lsl_c.h",
            "x/lib/liblsl.so.1.17.7",
            "x/bin/lslver",
        ]);
        assert_eq!(
            find_library(&linux, "linux"),
            Some(PathBuf::from("x/lib/liblsl.so.1.17.7"))
        );

        let win = paths(&["x/bin/LSL.dll", "x/lib/lsl.lib", "x/include/lsl_c.h"]);
        assert_eq!(
            find_library(&win, "windows"),
            Some(PathBuf::from("x/bin/LSL.dll"))
        );

        let mac = paths(&[
            "lsl.xcframework/ios-arm64/lsl.framework/lsl",
            "lsl.xcframework/macos-arm64_x86_64/lsl.framework/Versions/A/lsl",
            "lsl.xcframework/Info.plist",
        ]);
        assert_eq!(
            find_library(&mac, "macos"),
            Some(PathBuf::from(
                "lsl.xcframework/macos-arm64_x86_64/lsl.framework/Versions/A/lsl"
            ))
        );
        assert_eq!(find_library(&paths(&["a/readme.txt"]), "linux"), None);
    }

    /// End-to-end unpacking with a fake release tarball (Linux CI/dev only).
    #[cfg(target_os = "linux")]
    #[test]
    fn unpacks_a_tarball_and_skips_symlinks() -> Result<()> {
        let base = std::env::temp_dir().join(format!("fetch-liblsl-test-{}", std::process::id()));
        let src = base.join("src/liblsl/lib");
        fs::create_dir_all(&src)?;
        fs::write(src.join("liblsl.so.1.17.7"), b"fake library")?;
        std::os::unix::fs::symlink("liblsl.so.1.17.7", src.join("liblsl.so"))?;
        let archive = base.join("fake.tar.gz");
        let ok = Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(base.join("src"))
            .arg("liblsl")
            .status()?
            .success();
        assert!(ok);
        let lib = unpack_and_find(&archive, &base.join("out"), "linux")?;
        assert!(lib.ends_with("liblsl/lib/liblsl.so.1.17.7"));
        assert_eq!(fs::read(&lib)?, b"fake library");
        fs::remove_dir_all(&base)?;
        Ok(())
    }
}
