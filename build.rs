use std::env;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;

include!("src/sha256.rs");

fn hash_filter(manifest_dir: &str, name: &str) -> std::io::Result<String> {
    let path = Path::new(manifest_dir).join("assets/filters").join(name);
    match fs::read(&path) {
        Ok(bytes) => Ok(sha256_hex(&bytes)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(error),
    }
}

/// MSVC-style resource compilers treat a leading `/` as an option, so POSIX
/// absolute paths cannot be passed as arguments. The command runs from the
/// output directory and receives just the file name, which works regardless of
/// where `CARGO_TARGET_DIR` places the build.
fn compiler_arg(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

enum CompileAttempt {
    Succeeded,
    Failed(String),
    NotFound,
}

fn try_compile(program: &str, args: &[&str], current_dir: &Path) -> CompileAttempt {
    match Command::new(program)
        .current_dir(current_dir)
        .args(args)
        .output()
    {
        Ok(output) if output.status.success() => CompileAttempt::Succeeded,
        Ok(output) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            CompileAttempt::Failed(format!(
                "{program} exited with {}: {}",
                output.status,
                stderr.trim()
            ))
        }
        Err(error) if error.kind() == ErrorKind::NotFound => CompileAttempt::NotFound,
        Err(error) => CompileAttempt::Failed(format!("could not run {program}: {error}")),
    }
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/sha256.rs");
    println!("cargo:rerun-if-changed=assets/icons/windows/kasumi-browser.ico");
    println!("cargo:rerun-if-changed=assets/filters/easylist.txt");
    println!("cargo:rerun-if-changed=assets/filters/easyprivacy.txt");
    println!("cargo:rerun-if-changed=assets/filters/provenance.json");
    println!("cargo:rerun-if-env-changed=CARGO_CFG_TARGET_OS");
    println!("cargo:rerun-if-env-changed=TARGET");

    let manifest_dir = env::var("CARGO_MANIFEST_DIR").unwrap_or_default();
    if let Ok(hash) = hash_filter(&manifest_dir, "easylist.txt") {
        println!("cargo:rustc-env=KASUMI_EASYLIST_SHA256={hash}");
    }
    if let Ok(hash) = hash_filter(&manifest_dir, "easyprivacy.txt") {
        println!("cargo:rustc-env=KASUMI_EASYPRIVACY_SHA256={hash}");
    }

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os == "linux" {
        // Resolve the CEF runtime (`libcef.so`) beside the executable for both
        // staged releases and direct `target/<profile>` development launches.
        println!("cargo:rustc-link-arg=-Wl,-rpath,$ORIGIN");
    }
    let target_triple = env::var("TARGET").unwrap_or_default();
    if target_os != "windows" && !target_triple.contains("windows") {
        return;
    }
    // cargo-xwin's MSVC CRT libraries reference build-machine PDB paths that
    // are not present; suppress the resulting non-fatal LNK4099 noise.
    println!("cargo:rustc-link-arg=/ignore:4099");

    let Some(out_dir) = env::var_os("OUT_DIR") else {
        return;
    };
    let out_dir = PathBuf::from(out_dir);
    let icon =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets/icons/windows/kasumi-browser.ico");
    if !icon.exists() {
        eprintln!("Windows icon missing: {}", icon.display());
        return;
    }

    let rc_path = out_dir.join("kasumi-browser.rc");
    let res_path = out_dir.join("kasumi-browser.res");
    let escaped_icon = icon.to_string_lossy().replace('\\', "\\\\");
    if let Err(error) = fs::write(&rc_path, format!("32512 ICON \"{escaped_icon}\"\n")) {
        eprintln!("Failed to write Windows icon resource script: {error}");
        return;
    }

    let rc_arg = compiler_arg(&rc_path);
    let res_arg = compiler_arg(&res_path);
    let attempts = [
        (
            "llvm-rc",
            vec![
                "/nologo".to_string(),
                "/FO".to_string(),
                res_arg.clone(),
                rc_arg.clone(),
            ],
        ),
        (
            "windres",
            vec![
                "-i".to_string(),
                rc_arg.clone(),
                "-o".to_string(),
                res_arg.clone(),
                "-O".to_string(),
                "coff".to_string(),
            ],
        ),
        (
            "rc",
            vec![
                "/nologo".to_string(),
                "/fo".to_string(),
                res_arg.clone(),
                rc_arg.clone(),
            ],
        ),
    ];

    let mut compiled = false;
    let mut failures = Vec::new();
    for (program, args) in attempts {
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        match try_compile(program, &arg_refs, &out_dir) {
            CompileAttempt::Succeeded => {
                compiled = true;
                break;
            }
            CompileAttempt::Failed(error) => {
                println!("cargo:warning={error}; trying the next resource compiler");
                failures.push(error);
            }
            CompileAttempt::NotFound => {}
        }
    }

    if compiled {
        println!(
            "cargo:rustc-link-arg-bin=kasumi-browser={}",
            res_path.display()
        );
        // The Windows client is the module that creates the winit window, so
        // winit resolves `Icon::from_resource` against the DLL image; embed
        // the same resource group (32512) into the cdylib target as well.
        println!("cargo:rustc-link-arg-cdylib={}", res_path.display());
    } else if failures.is_empty() {
        eprintln!("No Windows resource compiler found; building without an embedded icon");
    } else {
        panic!(
            "Windows resource compiler failed; fix or install a working compiler:\n{}",
            failures.join("\n")
        );
    }
}
