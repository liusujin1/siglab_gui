use std::{env, fs, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let repository = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("../..");
    let output = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let version = env::var("CARGO_PKG_VERSION").unwrap();
    let version_numbers = format!("{},0", version.replace('.', ","));
    let sdk = PathBuf::from(env::var_os("ProgramFiles(x86)").expect("Windows SDK is required"))
        .join("Windows Kits/10/bin");
    let mut candidates: Vec<_> = fs::read_dir(sdk).expect("Windows SDK bin directory")
        .filter_map(|entry| entry.ok()).map(|entry| entry.path().join("x64/rc.exe"))
        .filter(|path| path.is_file()).collect();
    candidates.sort();
    let compiler = candidates.pop().unwrap_or_else(|| PathBuf::from("rc.exe"));
    for (binary, icon) in [
        ("PythonVNATest", "python_vna_icon.ico"),
        ("VIanalysis", "vianalysis_icon.ico"),
    ] {
        println!("cargo:rustc-link-arg-bin={binary}=/SUBSYSTEM:WINDOWS,6.01");
        // Debug egui frames can exceed the default 1 MiB thread stack.
        println!("cargo:rustc-link-arg-bin={binary}=/STACK:4194304");
        let icon = repository.join("assets").join(icon);
        println!("cargo:rerun-if-changed={}", icon.display());
        let resource = output.join(format!("{binary}.rc"));
        let compiled = output.join(format!("{binary}.res"));
        let icon = icon.to_string_lossy().replace('\\', "/");
        fs::write(&resource, format!(
            "1 ICON \"{icon}\"\n\
             1 VERSIONINFO\nFILEVERSION {version_numbers}\nPRODUCTVERSION {version_numbers}\n\
             FILEFLAGSMASK 0x3fL\nFILEFLAGS 0x2L\nFILEOS 0x40004L\nFILETYPE 1\n\
             BEGIN\nBLOCK \"StringFileInfo\"\nBEGIN\nBLOCK \"040904b0\"\nBEGIN\n\
             VALUE \"FileDescription\", \"{binary} Rust extended preview\\0\"\n\
             VALUE \"FileVersion\", \"{version}-preview\\0\"\n\
             VALUE \"ProductName\", \"PythonVNA Native Extended Preview\\0\"\n\
             VALUE \"ProductVersion\", \"{version}-preview; Python baseline 3.2.41\\0\"\n\
             END\nEND\nBLOCK \"VarFileInfo\"\nBEGIN\nVALUE \"Translation\", 0x409, 1200\nEND\nEND\n"
        )).unwrap();
        let result = Command::new(&compiler).args(["/nologo", "/fo"]).arg(&compiled)
            .arg(&resource).output().expect("Windows SDK rc.exe is required");
        assert!(result.status.success(), "resource compiler failed: {} {}",
            String::from_utf8_lossy(&result.stdout), String::from_utf8_lossy(&result.stderr));
        println!("cargo:rustc-link-arg-bin={binary}={}", compiled.display());
    }
    println!("cargo:rustc-link-arg-bin=vna-native-check=/SUBSYSTEM:CONSOLE,6.01");
}
