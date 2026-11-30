use std::{env, fs, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=VNA_THIRD_PARTY_NOTICES");
    let text = env::var_os("VNA_THIRD_PARTY_NOTICES")
        .filter(|path| !path.is_empty())
        .map(|path| {
            let path = PathBuf::from(path);
            println!("cargo:rerun-if-changed={}", path.display());
            fs::read_to_string(path).expect("read third-party notices")
        })
        .unwrap_or_default();
    let output = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    fs::write(output.join("third-party-notices.txt"), text).expect("embed third-party notices");
}
