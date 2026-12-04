fn main() {
    println!("cargo:rerun-if-changed=../../VERSION");
    let version = include_str!("../../VERSION").trim();
    println!("cargo:rustc-env=VNA_NATIVE_VERSION={version}");
}
