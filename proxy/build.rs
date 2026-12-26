//! Tells the linker to export each Rust forwarding function under System32
//! `version.dll`'s exact name and ordinal, delay-loads `user32.dll` for cold-path
//! warning dialogs, and links an independently versioned `VS_VERSION_INFO`
//! resource (`ProductName = "Harmony"`, `ProxyRevision = "<n>"`) into `version.dll`.
use std::{env, fs, path::PathBuf};

/// Independent `version.dll` resource version, decoupled from the workspace's
/// core release version so core-only releases do not churn proxy metadata.
/// Bump only when `proxy/` (or its loader-path dependencies) changes in a way
/// players need on disk.
const PROXY_VERSION: &str = "2.0.0";

/// Monotonic revision read by `core/app/src/proxy.rs` (`ProxyRevision` in
/// `StringFileInfo`) to decide whether an installed `version.dll` needs an
/// automatic on-disk update. Legacy proxies (1.4.2 and earlier) omit it (`0`).
const PROXY_REVISION: &str = "2";

fn main() {
    assert_eq!(env::var("CARGO_CFG_TARGET_OS").unwrap(), "windows");
    assert_eq!(env::var("CARGO_CFG_TARGET_ARCH").unwrap(), "x86_64");
    println!("cargo:rerun-if-changed=version-exports.txt");
    let list = fs::read_to_string("version-exports.txt").expect("version-exports.txt");
    let mut table = String::new();
    let mut count = 0usize;
    for line in list.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("# ") {
            continue;
        }
        let mut parts = line.split_whitespace();
        let name = parts.next().unwrap();
        let ordinal: u32 = parts.next().unwrap().parse().expect("ordinal");
        assert!(!name.starts_with('#'), "ordinal-only export {name} requires an explicit wrapper");
        println!("cargo:rustc-cdylib-link-arg=/EXPORT:{name},@{ordinal}");
        table.push_str(&format!("    {name:?},\n"));
        count += 1;
    }
    println!("cargo:rustc-cdylib-link-arg=/EXPORT:eu4_harmony_proxy_interface,@18");
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    fs::write(
        out.join("export_table.rs"),
        format!(
            "pub const PROXY_VERSION: &str = {PROXY_VERSION:?};\n\
             pub const PROXY_REVISION: u32 = {PROXY_REVISION};\n\
             pub const EXPORT_COUNT: usize = {count};\n\
             pub static EXPORT_NAMES: [&str; {count}] = [\n{table}];\n"
        ),
    )
    .unwrap();

    // Compile DllMain in a non-exported C translation unit so the MSVC CRT
    // finds it without adding DllMain to the DLL's PE export table.
    println!("cargo:rerun-if-changed=src/dllmain.c");
    cc::Build::new().file("src/dllmain.c").warnings(true).compile("eu4h_proxy_dllmain");

    // Delay-load user32.dll so normal launches and non-EU4 hosts never load
    // user32.dll, while cold-path warning dialogs avoid manual LoadLibrary/
    // GetProcAddress dynamic API resolution.
    println!("cargo:rustc-cdylib-link-arg=/DELAYLOAD:user32.dll");
    println!("cargo:rustc-cdylib-link-arg=delayimp.lib");

    let meta = eu4_harmony_winres::VersionInfo::harmony(PROXY_VERSION, "Harmony for Europa Universalis IV", "version.dll")
        .with_extra_strings(&[("ProxyRevision", PROXY_REVISION)]);
    eu4_harmony_winres::emit_cdylib(&meta);
}
