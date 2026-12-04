use std::{env, fs, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../VERSION");
    let repository = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("../..");
    let output = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let version = include_str!("../VERSION").trim();
    let version_numbers = format!("{},0", version.replace('.', ","));
    let sdk = PathBuf::from(env::var_os("ProgramFiles(x86)").expect("Windows SDK is required"))
        .join("Windows Kits/10/bin");
    let mut candidates: Vec<_> = fs::read_dir(sdk).expect("Windows SDK bin directory")
        .filter_map(|entry| entry.ok()).map(|entry| entry.path().join("x64/rc.exe"))
        .filter(|path| path.is_file()).collect();
    candidates.sort();
    let compiler = candidates.pop().unwrap_or_else(|| PathBuf::from("rc.exe"));
    let manifest = output.join("vna-dpi.manifest");
    fs::write(
        &manifest,
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{35138b9a-5d96-4fbd-8e2d-a2440225f93a}"/>
      <supportedOS Id="{4a2f28e3-53b9-4441-ba9c-d69d4a4a6e38}"/>
      <supportedOS Id="{1f676c76-80e1-4239-95bb-83d0f6d0da78}"/>
      <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
    </application>
  </compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2, PerMonitor</dpiAwareness>
    </windowsSettings>
  </application>
</assembly>
"#,
    )
    .unwrap();
    let manifest_rc = manifest.to_string_lossy().replace('\\', "/");

    for (binary, icon) in [
        ("VNATest", "python_vna_icon.ico"),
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
             1 24 \"{manifest_rc}\"\n\
             1 VERSIONINFO\nFILEVERSION {version_numbers}\nPRODUCTVERSION {version_numbers}\n\
             FILEFLAGSMASK 0x3fL\nFILEFLAGS 0x2L\nFILEOS 0x40004L\nFILETYPE 1\n\
             BEGIN\nBLOCK \"StringFileInfo\"\nBEGIN\nBLOCK \"040904b0\"\nBEGIN\n\
             VALUE \"FileDescription\", \"{binary}\\0\"\n\
             VALUE \"FileVersion\", \"{version}\\0\"\n\
             VALUE \"ProductName\", \"VNA Native\\0\"\n\
             VALUE \"ProductVersion\", \"{version}\\0\"\n\
             END\nEND\nBLOCK \"VarFileInfo\"\nBEGIN\nVALUE \"Translation\", 0x409, 1200\nEND\nEND\n"
        )).unwrap();
        let result = Command::new(&compiler).args(["/nologo", "/fo"]).arg(&compiled)
            .arg(&resource).output().expect("Windows SDK rc.exe is required");
        assert!(result.status.success(), "resource compiler failed: {} {}",
            String::from_utf8_lossy(&result.stdout), String::from_utf8_lossy(&result.stderr));
        println!("cargo:rustc-link-arg-bin={binary}={}", compiled.display());
    }
    println!("cargo:rustc-link-arg-bin=vna-native-check=/SUBSYSTEM:CONSOLE,6.01");
    // The checker also hosts the Win32 reference window in Debug builds.
    println!("cargo:rustc-link-arg-bin=vna-native-check=/STACK:4194304");
}
