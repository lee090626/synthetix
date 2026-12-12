//! Supplies the static Z3 library that `z3-sys` links on Linux and macOS.
//!
//! The library comes from Z3's official release archive, pinned by version
//! and SHA-256. It is downloaded once into a per-user cache shared by every
//! checkout and build folder. Each run of this script checks the cached
//! library against its own pinned SHA-256 before pointing the linker at it.
//! Windows builds Z3 from source (`vendored`) and skips all of this.

use std::{
    env,
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

use sha2::{Digest, Sha256};

/// Must equal `Z3_SYS_Z3_VERSION` in `.cargo/config.toml`, which tells
/// `z3-sys` which Z3 it is linked against.
const VERSION: &str = "5.1.0";

struct Asset {
    os: &'static str,
    arch: &'static str,
    /// Release file name without `.zip`; also the archive's top folder.
    stem: &'static str,
    /// SHA-256 of the archive, as GitHub lists it for the release asset.
    zip_sha256: &'static str,
    /// SHA-256 of `bin/libz3.a` inside the archive.
    lib_sha256: &'static str,
}

const ASSETS: &[Asset] = &[
    Asset {
        os: "macos",
        arch: "aarch64",
        stem: "z3-5.1.0-arm64-osx-13.3",
        zip_sha256: "81d29e934fd863079a74af35eecaeaef8047e0e12414d33ca322b358d68383db",
        lib_sha256: "4866b1b378e5817432f0ac7365682e6d78e755e85a7b6e2b63db95083faf674d",
    },
    Asset {
        os: "macos",
        arch: "x86_64",
        stem: "z3-5.1.0-x64-osx-13.3",
        zip_sha256: "f25cabdb01a32942a42227c36902c0846c759dcaabef4aca3b2e86331447f6ff",
        lib_sha256: "8546023ccd8d02aaa8bb67deb0e681717dea615b6efd3fe47e67d7f06959f18b",
    },
    Asset {
        os: "linux",
        arch: "x86_64",
        stem: "z3-5.1.0-x64-glibc-2.39",
        zip_sha256: "f47be8d27d3230e823bf1eeede2fe0abaca55bb78d0b59974370e6689a92284a",
        lib_sha256: "7536c35c38a91de082f6b8e079feda9e1dfd5a2dae45bc53b326184d52b8e1cf",
    },
    Asset {
        os: "linux",
        arch: "aarch64",
        stem: "z3-5.1.0-arm64-glibc-2.38",
        zip_sha256: "2832cfd43c6862fbaf78834b5f1e35d031b4a87e85456b696c1c6f609cd5609e",
        lib_sha256: "c7d9aca8231d40668aa1b1319999e0623bde615df597857c4dc55689af0fae21",
    },
];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    for name in [
        "AXIOM_Z3_CACHE",
        "XDG_CACHE_HOME",
        "HOME",
        "Z3_SYS_Z3_VERSION",
    ] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    let os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if os == "windows" {
        return;
    }
    if let Err(error) = provide_z3(&os) {
        panic!("{error}");
    }
}

fn provide_z3(os: &str) -> Result<(), String> {
    let configured = env::var("Z3_SYS_Z3_VERSION").unwrap_or_default();
    if configured != VERSION {
        return Err(format!(
            "Z3_SYS_Z3_VERSION is {configured:?} but crates/axiom-verify/build.rs pins {VERSION}; \
             keep .cargo/config.toml and build.rs in step"
        ));
    }
    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let asset = ASSETS
        .iter()
        .find(|asset| asset.os == os && asset.arch == arch)
        .ok_or_else(|| format!("no pinned Z3 {VERSION} release for {os}/{arch}"))?;

    let root = cache_root()?;
    fs::create_dir_all(&root).map_err(|e| format!("cannot create {}: {e}", root.display()))?;
    check_private(&root)?;
    let dir = root.join(asset.stem);
    let lib = dir.join("libz3.a");
    if fs::symlink_metadata(&lib).is_err() {
        download(asset, &root, &dir)?;
    }
    check_private(&dir)?;
    check_private(&lib)?;
    let actual = file_sha256(&lib)?;
    if actual != asset.lib_sha256 {
        return Err(format!(
            "{}: SHA-256 is {actual}, expected {}; delete {} and build again",
            lib.display(),
            asset.lib_sha256,
            dir.display()
        ));
    }
    // Another user can no longer write the library between this check and
    // the link: check_private made it and its folders ours alone.
    // Rerun (and download again) if the cached library is removed or changed.
    println!("cargo:rerun-if-changed={}", lib.display());
    // The folder holds only libz3.a, so `-lz3` links statically.
    println!("cargo:rustc-link-search=native={}", dir.display());
    Ok(())
}

fn cache_root() -> Result<PathBuf, String> {
    if let Some(dir) = env::var_os("AXIOM_Z3_CACHE").filter(|d| !d.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    let base = match env::var_os("XDG_CACHE_HOME").filter(|d| !d.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => env::var_os("HOME")
            .filter(|d| !d.is_empty())
            .map(|home| PathBuf::from(home).join(".cache"))
            .ok_or("HOME is not set; set AXIOM_Z3_CACHE to a folder for the Z3 download")?,
    };
    Ok(base.join("synthetix"))
}

/// Refuses a cache entry that is a link or belongs to someone else (another
/// user could have planted it), and takes group and other write away from
/// one of ours (a umask of 002 leaves it group-writable).
#[cfg(unix)]
fn check_private(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let meta =
        fs::symlink_metadata(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    // Cargo creates OUT_DIR as the user running this build.
    let out_dir = env::var_os("OUT_DIR").ok_or("OUT_DIR is not set")?;
    let me = fs::metadata(&out_dir)
        .map_err(|e| format!("cannot read OUT_DIR: {e}"))?
        .uid();
    if meta.file_type().is_symlink() || meta.uid() != me {
        return Err(format!(
            "{} must be a real file or folder owned by you; \
             remove it or set AXIOM_Z3_CACHE to a private folder",
            path.display()
        ));
    }
    if meta.mode() & 0o022 != 0 {
        let mode = meta.mode() & 0o7755;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
            .map_err(|e| format!("cannot make {} private: {e}", path.display()))?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn check_private(_path: &Path) -> Result<(), String> {
    Ok(())
}

/// Downloads the archive, checks its SHA-256, and moves only `libz3.a` into
/// `dir`. The work happens in a new folder only this user can open, renamed
/// into place, so a parallel build never sees a half-written library.
fn download(asset: &Asset, root: &Path, dir: &Path) -> Result<(), String> {
    remove_abandoned_work(root);
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let work = root.join(format!(".z3-download-{}-{nonce}", std::process::id()));
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    // `create`, not `create_all`: fails if the name already exists.
    builder
        .create(&work)
        .map_err(|e| format!("cannot create {}: {e}", work.display()))?;
    let result = download_into(asset, &work, dir);
    let _ = fs::remove_dir_all(&work);
    result
}

/// Removes work folders that an interrupted build (Ctrl-C) left behind.
/// Only folders older than a day are touched, so a download running in
/// another build right now is left alone.
fn remove_abandoned_work(root: &Path) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|time| time.elapsed().ok())
            .is_some_and(|age| age.as_secs() > 24 * 60 * 60);
        if old
            && entry
                .file_name()
                .to_string_lossy()
                .starts_with(".z3-download-")
        {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

fn download_into(asset: &Asset, work: &Path, dir: &Path) -> Result<(), String> {
    let stem = asset.stem;
    let zip = work.join(format!("{stem}.zip"));
    let url = format!("https://github.com/Z3Prover/z3/releases/download/z3-{VERSION}/{stem}.zip");
    run(Command::new("curl")
        .args(["--fail", "--silent", "--show-error", "--location"])
        .args([
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--retry",
            "3",
            // Give up on a stalled connection instead of hanging the build.
            "--connect-timeout",
            "30",
            "--speed-limit",
            "1024",
            "--speed-time",
            "60",
        ])
        .arg("--output")
        .arg(&zip)
        .arg(&url))?;
    let actual = file_sha256(&zip)?;
    if actual != asset.zip_sha256 {
        return Err(format!(
            "{stem}.zip: SHA-256 is {actual}, expected {}; refusing to use it",
            asset.zip_sha256
        ));
    }

    let staged = work.join("lib");
    fs::create_dir(&staged).map_err(|e| format!("cannot create {}: {e}", staged.display()))?;
    run(Command::new("unzip")
        .args(["-q", "-j"])
        .arg(&zip)
        .arg(format!("{stem}/bin/libz3.a"))
        .arg("-d")
        .arg(&staged))?;
    // provide_z3 checks the library's own SHA-256 once it is in place.
    match fs::rename(&staged, dir) {
        Ok(()) => Ok(()),
        // Another build finished the same download first.
        Err(_) if fs::symlink_metadata(dir.join("libz3.a")).is_ok() => Ok(()),
        Err(e) => Err(format!("cannot move Z3 into {}: {e}", dir.display())),
    }
}

fn run(command: &mut Command) -> Result<(), String> {
    let program = command.get_program().to_string_lossy().into_owned();
    let status = command
        .status()
        .map_err(|e| format!("cannot run {program} (needed once to fetch Z3): {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{program} failed while fetching Z3: {status}"))
    }
}

fn file_sha256(path: &Path) -> Result<String, String> {
    let mut file = File::open(path).map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 1 << 20];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}
