use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/clipflow.rc");
    println!("cargo:rerun-if-changed=assets/clipflow.ico");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let rc_file = Path::new("assets/clipflow.rc");
    let ico_file = Path::new("assets/clipflow.ico");
    if !rc_file.exists() || !ico_file.exists() {
        return;
    }

    let Some(rc_exe) = find_rc_exe() else {
        println!("cargo:warning=Windows SDK rc.exe not found; skipping embedded icon resource");
        return;
    };

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let res_path = out_dir.join("clipflow.res");

    let status = Command::new(&rc_exe)
        .args(["/nologo", "/fo"])
        .arg(&res_path)
        .arg(rc_file)
        .status()
        .expect("failed to execute rc.exe");

    if !status.success() {
        panic!("rc.exe failed to compile assets/clipflow.rc");
    }

    // Link the compiled Windows resource (.res) directly into the clipflow binary.
    println!(
        "cargo:rustc-link-arg-bin=clipflow={}",
        res_path.display()
    );
}

fn find_rc_exe() -> Option<PathBuf> {
    if let Ok(path_env) = env::var("PATH") {
        for dir in env::split_paths(&path_env) {
            let candidate = dir.join("rc.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    let kits_bin = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    if kits_bin.is_dir() {
        let mut versions: Vec<PathBuf> = fs::read_dir(kits_bin)
            .ok()?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_dir())
            .collect();
        versions.sort();
        versions.reverse();
        for ver in versions {
            let candidate = ver.join("x64").join("rc.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}
