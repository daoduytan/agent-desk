use std::env;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=assets/Info.plist");
    println!("cargo:rerun-if-changed=build.rs");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }

    let manifest_dir = match env::var("CARGO_MANIFEST_DIR") {
        Ok(dir) => PathBuf::from(dir),
        Err(err) => panic!("failed to read CARGO_MANIFEST_DIR: {err}"),
    };

    let plist_path = manifest_dir.join("assets").join("Info.plist");
    if !plist_path.is_file() {
        panic!(
            "required macOS Info.plist not found at {}",
            plist_path.display()
        );
    }

    let abs_path = match plist_path.to_str() {
        Some(path) => path,
        None => panic!(
            "macOS Info.plist path is not valid UTF-8: {}",
            plist_path.display()
        ),
    };

    println!("cargo:rustc-link-arg-bin=agent-desk=-Wl,-sectcreate,__TEXT,__info_plist,{abs_path}");
}
