use std::{env, fs, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rustc-link-arg-bins=/SUBSYSTEM:WINDOWS,6.01");
    println!("cargo:rerun-if-changed=build.rs");
    let repository = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("../..");
    let output = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let sdk = PathBuf::from(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let mut candidates: Vec<_> = fs::read_dir(&sdk)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path().join("x64/rc.exe"))
        .filter(|p| p.is_file())
        .collect();
    candidates.sort();
    let compiler = candidates.pop().unwrap_or_else(|| PathBuf::from("rc.exe"));
    for (binary, icon) in [
        ("PythonVNATest", "python_vna_icon.ico"),
        ("VIanalysis", "vianalysis_icon.ico"),
    ] {
        let icon = repository.join("assets").join(icon);
        println!("cargo:rerun-if-changed={}", icon.display());
        let resource = output.join(format!("{binary}.rc"));
        let compiled = output.join(format!("{binary}.res"));
        let icon_path = icon.to_string_lossy().replace('\\', "/");
        fs::write(
            &resource,
            format!(
            "1 ICON \"{icon_path}\"\n\
             1 VERSIONINFO\nFILEVERSION 0,1,0,0\nPRODUCTVERSION 0,1,0,0\n\
             FILEFLAGSMASK 0x3fL\nFILEFLAGS 0x2L\nFILEOS 0x40004L\nFILETYPE 1\n\
             BEGIN\nBLOCK \"StringFileInfo\"\nBEGIN\nBLOCK \"040904b0\"\nBEGIN\n\
             VALUE \"FileDescription\", \"{binary} Rust native preview\\0\"\n\
             VALUE \"FileVersion\", \"0.1.0-preview\\0\"\n\
             VALUE \"ProductName\", \"PythonVNA Native Preview\\0\"\n\
             VALUE \"ProductVersion\", \"0.1.0-preview; Python baseline 3.2.41\\0\"\n\
             END\nEND\nBLOCK \"VarFileInfo\"\nBEGIN\nVALUE \"Translation\", 0x409, 1200\nEND\nEND\n"
        ),
        )
        .unwrap();
        let result = Command::new(&compiler)
            .args(["/nologo", "/fo"])
            .arg(&compiled)
            .arg(&resource)
            .output()
            .expect("Windows SDK rc.exe is required");
        assert!(
            result.status.success(),
            "Resource compiler failed: {} {}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        println!("cargo:rustc-link-arg-bin={binary}={}", compiled.display());
    }
}
