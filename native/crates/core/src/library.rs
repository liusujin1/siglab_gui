use crate::{Error, Result};
use std::{os::windows::ffi::OsStrExt, path::{Path, PathBuf}};
use windows_sys::Win32::Foundation::FreeLibrary;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW};

pub struct Library(isize);
impl Library {
    pub fn open(path: &Path) -> Result<Self> {
        if !path.is_absolute() { return Err(Error::Invalid("A DLL path must be absolute".into())); }
        let wide: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let module = unsafe { LoadLibraryExW(wide.as_ptr(), 0, 0) };
        if module == 0 { return Err(Error::Backend(format!("Cannot load {}: {}", path.display(), std::io::Error::last_os_error()))); }
        Ok(Self(module))
    }
    pub fn system(name: &str) -> Result<Self> {
        if name.contains(['/', '\\']) { return Err(Error::Invalid("Invalid system DLL name".into())); }
        Self::open(&PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into())).join("System32").join(name))
    }
    /// The caller supplies the exact ABI of a trusted, documented export.
    pub unsafe fn symbol<T: Copy>(&self, name: &'static [u8]) -> Result<T> {
        if name.last() != Some(&0) || std::mem::size_of::<T>() != std::mem::size_of::<usize>() {
            return Err(Error::Invalid("Invalid DLL symbol request".into()));
        }
        let function = GetProcAddress(self.0, name.as_ptr()).ok_or_else(||
            Error::Backend(format!("Missing DLL export {}", String::from_utf8_lossy(&name[..name.len()-1]))))?;
        Ok(std::mem::transmute_copy(&function))
    }
}
impl Drop for Library { fn drop(&mut self) { unsafe { FreeLibrary(self.0); } } }
