use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=src/voice/macos_stt.m");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=CC");
    println!("cargo:rerun-if-env-changed=DEVELOPER_DIR");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }

    if let Err(err) = build_macos_stt() {
        panic!("failed to build macOS STT bridge: {err}");
    }
}

fn build_macos_stt() -> Result<(), String> {
    let manifest_dir = PathBuf::from(
        env::var("CARGO_MANIFEST_DIR").map_err(|e| format!("CARGO_MANIFEST_DIR: {e}"))?,
    );
    let out_dir = PathBuf::from(env::var("OUT_DIR").map_err(|e| format!("OUT_DIR: {e}"))?);
    let target_arch =
        env::var("CARGO_CFG_TARGET_ARCH").map_err(|e| format!("CARGO_CFG_TARGET_ARCH: {e}"))?;
    let clang_arch = match target_arch.as_str() {
        "aarch64" => "arm64",
        "x86_64" => "x86_64",
        other => return Err(format!("unsupported macOS target arch: {other}")),
    };

    let clang = resolve_clang()?;
    let sdk_path = command_stdout("xcrun", &["--show-sdk-path"])?;

    let src_path = manifest_dir.join("src/voice/macos_stt.m");
    let obj_path = out_dir.join("macos_stt.o");
    let lib_path = out_dir.join("libagent_desk_macos_stt.a");

    let status = Command::new(&clang)
        .args([
            "-c",
            "-fobjc-arc",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-O2",
            "-mmacosx-version-min=12.0",
            "-arch",
            clang_arch,
            "-isysroot",
            &sdk_path,
            "-o",
        ])
        .arg(&obj_path)
        .arg(&src_path)
        .status()
        .map_err(|e| format!("failed to spawn {clang}: {e}"))?;
    if !status.success() {
        return Err(format!("{clang} exited with status {status}"));
    }

    let ar_status = Command::new("ar")
        .arg("rcs")
        .arg(&lib_path)
        .arg(&obj_path)
        .status()
        .map_err(|e| format!("failed to spawn ar: {e}"))?;
    if !ar_status.success() {
        return Err(format!("ar exited with status {ar_status}"));
    }

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=agent_desk_macos_stt");
    println!("cargo:rustc-link-lib=framework=Speech");
    println!("cargo:rustc-link-lib=framework=AVFoundation");
    println!("cargo:rustc-link-lib=framework=Foundation");
    Ok(())
}

fn resolve_clang() -> Result<String, String> {
    if let Ok(cc) = env::var("CC") {
        let trimmed = cc.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
    }
    command_stdout("xcrun", &["--find", "clang"])
}

fn command_stdout(program: &str, args: &[&str]) -> Result<String, String> {
    let output = Command::new(program)
        .args(args)
        .output()
        .map_err(|e| format!("failed to run {program}: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "{program} exited with {}: {}",
            output.status,
            stderr.trim()
        ));
    }
    let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if value.is_empty() {
        return Err(format!("{program} returned empty output"));
    }
    Ok(value)
}
