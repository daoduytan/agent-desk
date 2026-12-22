use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=assets/Info.plist");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=AGENT_DESK_BUNDLE_BUILD");
    println!("cargo:rerun-if-env-changed=AGENT_DESK_UPDATE_REPO");
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }

    // Release .app bundle packaging provides Contents/Info.plist directly and
    // skips embedding a duplicate __TEXT,__info_plist section in the binary.
    if env::var("AGENT_DESK_BUNDLE_BUILD").as_deref() == Ok("1") {
        return;
    }

    let manifest_dir = match env::var("CARGO_MANIFEST_DIR") {
        Ok(dir) => PathBuf::from(dir),
        Err(err) => panic!("failed to read CARGO_MANIFEST_DIR: {err}"),
    };

    let plist_path = manifest_dir.join("assets").join("Info.plist");
    let plist_xml = match fs::read_to_string(&plist_path) {
        Ok(contents) => contents,
        Err(err) => panic!(
            "required macOS Info.plist could not be read at {}: {err}",
            plist_path.display()
        ),
    };

    let version = match env::var("CARGO_PKG_VERSION") {
        Ok(ver) => ver,
        Err(err) => panic!("failed to read CARGO_PKG_VERSION: {err}"),
    };

    let synced_plist = match sync_short_version_in_plist(&plist_xml, &version) {
        Ok(xml) => xml,
        Err(err) => panic!(
            "failed to sync CFBundleShortVersionString in {}: {err}",
            plist_path.display()
        ),
    };

    let out_dir = match env::var("OUT_DIR") {
        Ok(dir) => PathBuf::from(dir),
        Err(err) => panic!("failed to read OUT_DIR: {err}"),
    };

    let out_plist_path = out_dir.join("Info.plist");
    if let Err(err) = fs::write(&out_plist_path, synced_plist) {
        panic!(
            "failed to write synced Info.plist to {}: {err}",
            out_plist_path.display()
        );
    }

    let abs_path = match out_plist_path.to_str() {
        Some(path) => path,
        None => panic!(
            "macOS Info.plist path is not valid UTF-8: {}",
            out_plist_path.display()
        ),
    };

    println!("cargo:rustc-link-arg-bin=agent-desk=-Wl,-sectcreate,__TEXT,__info_plist,{abs_path}");
}

fn sync_short_version_in_plist(plist_xml: &str, version: &str) -> Result<String, String> {
    let key_tag = "<key>CFBundleShortVersionString</key>";
    let key_idx = plist_xml
        .find(key_tag)
        .ok_or_else(|| "missing <key>CFBundleShortVersionString</key>".to_string())?;
    let after_key = key_idx + key_tag.len();

    let open_rel = plist_xml[after_key..]
        .find("<string>")
        .ok_or_else(|| "missing <string> value for CFBundleShortVersionString".to_string())?;
    let value_start = after_key + open_rel + "<string>".len();

    let close_rel = plist_xml[value_start..].find("</string>").ok_or_else(|| {
        "missing </string> closing tag for CFBundleShortVersionString".to_string()
    })?;
    let value_end = value_start + close_rel;

    let escaped = version
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");

    let mut out = String::with_capacity(plist_xml.len() + escaped.len());
    out.push_str(&plist_xml[..value_start]);
    out.push_str(&escaped);
    out.push_str(&plist_xml[value_end..]);
    Ok(out)
}
