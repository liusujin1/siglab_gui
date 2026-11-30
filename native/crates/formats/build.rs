use std::path::PathBuf;

fn main() {
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let native_root = manifest_dir
        .parent()
        .and_then(|p| p.parent())
        .expect("native workspace root");
    println!("cargo:rerun-if-env-changed=VNA_NATIVE_BUILD_ROOT");
    let build_root = std::env::var_os("VNA_NATIVE_BUILD_ROOT")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from);
    let bridge = build_root.as_ref().map_or_else(
        || native_root.join("target").join("format-bridge"),
        |root| root.join("format-bridge"),
    );
    let bridge_release = bridge.join("Release");
    let matio_release = bridge.join("matio").join("Release");
    let vendor_lib = build_root.as_deref().unwrap_or(native_root)
        .join("vendor-build").join("install").join("lib");

    println!("cargo:rerun-if-changed={}", bridge_release.join("vna_formats_static.lib").display());
    println!("cargo:rerun-if-changed={}", matio_release.join("libmatio.lib").display());
    println!("cargo:rerun-if-changed={}", vendor_lib.join("libhdf5.lib").display());
    println!("cargo:rerun-if-changed={}", vendor_lib.join("libhdf5_hl.lib").display());
    println!("cargo:rerun-if-changed={}", vendor_lib.join("zlibstatic.lib").display());

    println!("cargo:rustc-link-search=native={}", bridge_release.display());
    println!("cargo:rustc-link-search=native={}", matio_release.display());
    println!("cargo:rustc-link-search=native={}", vendor_lib.display());

    println!("cargo:rustc-link-lib=static=vna_formats_static");
    println!("cargo:rustc-link-lib=static=libmatio");
    println!("cargo:rustc-link-lib=static=libhdf5_hl");
    println!("cargo:rustc-link-lib=static=libhdf5");
    println!("cargo:rustc-link-lib=static=zlibstatic");
    println!("cargo:rustc-link-lib=shlwapi");
}
