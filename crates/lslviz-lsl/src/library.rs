//! Finding and loading liblsl at runtime.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use libloading::Library;

use crate::LslError;
use crate::ffi::Fns;

/// Environment variable with an explicit path to the liblsl library file.
pub const LIBRARY_ENV_VAR: &str = "LSLVIZ_LIBLSL";

/// A loaded liblsl. Cheap to clone (reference counted); every stream object
/// keeps one, so the library stays loaded as long as anything uses it.
#[derive(Clone)]
pub struct Lsl {
    inner: Arc<Inner>,
}

struct Inner {
    fns: Fns,
    path: PathBuf,
    // Declared last, so it is dropped last: the function pointers in `fns`
    // point into this library. (We never actually unload it while an `Lsl`
    // exists, because `Inner` lives as long as the last `Arc`.)
    _lib: Library,
}

impl Lsl {
    /// Finds and loads liblsl. The first candidate that loads wins:
    ///
    /// 1. `explicit` (the path from `settings.yaml`),
    /// 2. the `LSLVIZ_LIBLSL` environment variable,
    /// 3. next to the running executable (macOS: also `../Frameworks`), where
    ///    `cargo fetch-liblsl` and our release archives put it,
    /// 4. the system's library search path (system-wide installs).
    ///
    /// The error lists every place tried and why it failed.
    pub fn load(explicit: Option<&Path>) -> Result<Lsl, LslError> {
        let env = std::env::var_os(LIBRARY_ENV_VAR).map(PathBuf::from);
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf));
        let mut attempts = Vec::new();
        for path in candidates(
            explicit,
            env.as_deref(),
            exe_dir.as_deref(),
            std::env::consts::OS,
        ) {
            // A path with a directory must exist; a bare name ("liblsl.so.2")
            // is resolved by the OS loader, so we can't check it beforehand.
            if path.components().count() > 1 && !path.exists() {
                log::debug!("liblsl not at {}", path.display());
                attempts.push((path, "not found".to_string()));
                continue;
            }
            // SAFETY: loading a library runs its initialisation code. We only
            // load files named like liblsl, from the places listed above;
            // liblsl's initialisers just set up its own static state.
            match unsafe { Library::new(&path) } {
                Ok(lib) => {
                    let fns = Fns::load(&lib, &path)?;
                    let lsl = Lsl {
                        inner: Arc::new(Inner {
                            fns,
                            path,
                            _lib: lib,
                        }),
                    };
                    // The user asked for a specific file but we fell back:
                    // say so, or they'd debug the wrong liblsl.
                    if let Some(wanted) = explicit.or(env.as_deref())
                        && wanted != lsl.path()
                        && let Some((_, why)) = attempts.iter().find(|(p, _)| p == wanted)
                    {
                        log::warn!(
                            "cannot use liblsl {} ({why}); using {} instead",
                            wanted.display(),
                            lsl.path().display()
                        );
                    }
                    let v = lsl.library_version();
                    log::info!(
                        "loaded liblsl {}.{} from {}",
                        v / 100,
                        v % 100,
                        lsl.path().display()
                    );
                    return Ok(lsl);
                }
                Err(e) => {
                    log::debug!("cannot load {}: {e}", path.display());
                    attempts.push((path, e.to_string()));
                }
            }
        }
        Err(LslError::NotFound { attempts })
    }

    /// The library file that was loaded (or the bare name the OS resolved).
    pub fn path(&self) -> &Path {
        &self.inner.path
    }

    /// liblsl version × 100 (e.g. 117 for 1.17).
    pub fn library_version(&self) -> i32 {
        // SAFETY: no arguments; returns a constant.
        unsafe { (self.inner.fns.library_version)() }
    }

    /// LSL network protocol version × 100.
    pub fn protocol_version(&self) -> i32 {
        // SAFETY: no arguments; returns a constant.
        unsafe { (self.inner.fns.protocol_version)() }
    }

    /// LSL's clock in seconds (monotonic, shared by all LSL timestamps on
    /// this machine).
    pub fn local_clock(&self) -> f64 {
        // SAFETY: no arguments; reads a clock.
        unsafe { (self.inner.fns.local_clock)() }
    }

    pub(crate) fn fns(&self) -> &Fns {
        &self.inner.fns
    }
}

/// File name of liblsl next to our executable, per OS.
fn local_name(os: &str) -> &'static str {
    match os {
        "windows" => "lsl.dll",
        "macos" => "liblsl.dylib",
        _ => "liblsl.so",
    }
}

/// The search list of [`Lsl::load`], as a pure function so it can be tested
/// for every OS on any OS.
fn candidates(
    explicit: Option<&Path>,
    env: Option<&Path>,
    exe_dir: Option<&Path>,
    os: &str,
) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = Vec::new();
    v.extend(explicit.map(Path::to_path_buf));
    v.extend(env.map(Path::to_path_buf));
    if let Some(dir) = exe_dir {
        v.push(dir.join(local_name(os)));
        if os == "macos" {
            v.push(dir.join("..").join("Frameworks").join("liblsl.dylib"));
        }
    }
    let system: &[&str] = match os {
        "windows" => &["lsl.dll"],
        "macos" => &[
            "liblsl.dylib",
            "/opt/homebrew/lib/liblsl.dylib",
            "/usr/local/lib/liblsl.dylib",
        ],
        _ => &["liblsl.so.2", "liblsl.so"],
    };
    v.extend(system.iter().map(PathBuf::from));
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_order_per_os() {
        let exe = Path::new("/app/bin");
        let c = candidates(
            Some(Path::new("/cfg/l.so")),
            Some(Path::new("/env/l.so")),
            Some(exe),
            "linux",
        );
        assert_eq!(
            c,
            [
                "/cfg/l.so",
                "/env/l.so",
                "/app/bin/liblsl.so",
                "liblsl.so.2",
                "liblsl.so"
            ]
            .map(PathBuf::from)
        );
        let c = candidates(None, None, Some(exe), "macos");
        assert_eq!(c[0], PathBuf::from("/app/bin/liblsl.dylib"));
        assert_eq!(
            c[1],
            Path::new("/app/bin")
                .join("..")
                .join("Frameworks")
                .join("liblsl.dylib")
        );
        let c = candidates(None, None, Some(exe), "windows");
        assert_eq!(c, [exe.join("lsl.dll"), PathBuf::from("lsl.dll")]);
    }
}
