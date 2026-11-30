use sha2::{Digest, Sha256};
use std::{
    ffi::c_void,
    fs::File,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
use vna_core::{library::Library, Error, Result};

const CHUNK_SIZE: usize = 256 * 1024;
const MAX_TEXT_BYTES: usize = 4 * 1024 * 1024;

// WinHTTP constants (documented Win32 ABI, supported on Windows 7 SP1+)
const WINHTTP_ACCESS_TYPE_DEFAULT_PROXY: u32 = 0;
const WINHTTP_FLAG_SECURE: u32 = 0x0080_0000;
const WINHTTP_OPTION_SECURE_PROTOCOLS: u32 = 84;
const WINHTTP_FLAG_SECURE_PROTOCOL_TLS1: u32 = 0x0000_0080;
const WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_1: u32 = 0x0000_0200;
const WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2: u32 = 0x0000_0800;
const WINHTTP_QUERY_STATUS_CODE: u32 = 19;
const WINHTTP_QUERY_CONTENT_LENGTH: u32 = 5;
const WINHTTP_QUERY_FLAG_NUMBER: u32 = 0x2000_0000;

type HInternet = *mut c_void;
type WinHttpOpenFn = unsafe extern "system" fn(*const u16, u32, *const u16, *const u16, u32) -> HInternet;
type WinHttpCloseHandleFn = unsafe extern "system" fn(HInternet) -> i32;
type WinHttpSetTimeoutsFn = unsafe extern "system" fn(HInternet, i32, i32, i32, i32) -> i32;
type WinHttpSetOptionFn = unsafe extern "system" fn(HInternet, u32, *const c_void, u32) -> i32;
type WinHttpConnectFn = unsafe extern "system" fn(HInternet, *const u16, u16, u32) -> HInternet;
type WinHttpOpenRequestFn = unsafe extern "system" fn(
    HInternet,
    *const u16,
    *const u16,
    *const u16,
    *const u16,
    *const *const u16,
    u32,
) -> HInternet;
type WinHttpSendRequestFn = unsafe extern "system" fn(HInternet, *const u16, u32, *mut c_void, u32, u32, usize) -> i32;
type WinHttpReceiveResponseFn = unsafe extern "system" fn(HInternet, *mut c_void) -> i32;
type WinHttpQueryHeadersFn = unsafe extern "system" fn(HInternet, u32, *const u16, *mut c_void, *mut u32, *mut u32) -> i32;
type WinHttpReadDataFn = unsafe extern "system" fn(HInternet, *mut c_void, u32, *mut u32) -> i32;

struct WinHttpHandle<'a> {
    close: WinHttpCloseHandleFn,
    handle: HInternet,
    _marker: std::marker::PhantomData<&'a Library>,
}

impl<'a> WinHttpHandle<'a> {
    fn new(close: WinHttpCloseHandleFn, handle: HInternet, action: &str) -> Result<Self> {
        if handle.is_null() {
            return Err(Error::Backend(format!(
                "WinHTTP {action} 失败：{}",
                std::io::Error::last_os_error()
            )));
        }
        Ok(Self { close, handle, _marker: std::marker::PhantomData })
    }
}

impl Drop for WinHttpHandle<'_> {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                (self.close)(self.handle);
            }
        }
    }
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(Some(0)).collect()
}

pub fn resolve_url(manifest_url: &str, reference: &str) -> String {
    let reference = reference.trim();
    if reference.is_empty() {
        return manifest_url.trim().to_owned();
    }
    let lower = reference.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("file://") {
        return reference.to_owned();
    }
    let base = manifest_url.trim();
    if base.is_empty() {
        return reference.to_owned();
    }
    let Some(scheme_pos) = base.find("://") else {
        return reference.to_owned();
    };
    let after_scheme = &base[scheme_pos + 3..];
    let authority_end = after_scheme.find('/').map(|i| scheme_pos + 3 + i).unwrap_or(base.len());
    let origin = &base[..authority_end];
    let base_path = &base[authority_end..];
    let base_path = base_path.split(['?', '#']).next().unwrap_or(base_path);

    let combined = if reference.starts_with('/') {
        reference.to_owned()
    } else {
        let dir = match base_path.rfind('/') {
            Some(pos) => &base_path[..=pos],
            None => "/",
        };
        format!("{dir}{reference}")
    };

    let (path_part, suffix) = match combined.find(['?', '#']) {
        Some(pos) => (&combined[..pos], &combined[pos..]),
        None => (combined.as_str(), ""),
    };
    let normalized = normalize_url_path(path_part);
    format!("{origin}{normalized}{suffix}")
}

fn normalize_url_path(path: &str) -> String {
    let trailing_slash = path.ends_with('/') && path.len() > 1;
    let mut segments: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            other => segments.push(other),
        }
    }
    let mut out = String::from("/");
    out.push_str(&segments.join("/"));
    if trailing_slash && !out.ends_with('/') {
        out.push('/');
    }
    out
}

pub fn file_url_to_path(url: &str) -> Result<PathBuf> {
    let raw = url
        .strip_prefix("file://")
        .or_else(|| url.strip_prefix("FILE://"))
        .ok_or_else(|| Error::Invalid(format!("无效的 file:// URL：{url}")))?;
    let decoded = percent_decode(raw)?;
    if let Some(rest) = decoded.strip_prefix('/') {
        // file:///C:/path -> C:\path
        let trimmed = if rest.len() >= 2 && rest.as_bytes()[1] == b':' {
            rest
        } else if let Some(local) = rest.strip_prefix("localhost/") {
            local
        } else {
            &decoded
        };
        Ok(PathBuf::from(trimmed.replace('/', "\\")))
    } else if let Some(rest) = decoded.strip_prefix("localhost/") {
        Ok(PathBuf::from(rest.replace('/', "\\")))
    } else {
        // file://server/share/path -> \\server\share\path
        Ok(PathBuf::from(format!("\\\\{}", decoded.replace('/', "\\"))))
    }
}

fn percent_decode(input: &str) -> Result<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3])
                .map_err(|_| Error::Invalid(format!("URL 编码无效：{input}")))?;
            let value = u8::from_str_radix(hex, 16)
                .map_err(|_| Error::Invalid(format!("URL 十六进制编码无效：{input}")))?;
            out.push(value);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| Error::Invalid(format!("URL UTF-8 解码失败：{input}")))
}

struct ParsedHttpUrl {
    secure: bool,
    host: String,
    port: u16,
    path_and_query: String,
}

fn parse_http_url(url: &str) -> Result<ParsedHttpUrl> {
    let lower = url.to_ascii_lowercase();
    let (secure, rest) = if lower.starts_with("https://") {
        (true, &url[8..])
    } else if lower.starts_with("http://") {
        (false, &url[7..])
    } else {
        return Err(Error::Invalid(format!("不支持的更新协议：{url}")));
    };
    let rest = rest.split('#').next().unwrap_or(rest);
    let (authority, path_and_query) = match rest.find(['/', '?']) {
        Some(pos) if rest.as_bytes()[pos] == b'/' => (&rest[..pos], rest[pos..].to_owned()),
        Some(pos) => (&rest[..pos], format!("/{}", &rest[pos..])),
        None => (rest, "/".to_owned()),
    };
    if authority.is_empty() {
        return Err(Error::Invalid(format!("URL 缺少主机名：{url}")));
    }
    let default_port = if secure { 443 } else { 80 };
    let (host, port) = if authority.starts_with('[') {
        let close = authority
            .find(']')
            .ok_or_else(|| Error::Invalid(format!("IPv6 主机格式无效：{url}")))?;
        let host = &authority[1..close];
        let port = if let Some(port_str) = authority[close + 1..].strip_prefix(':') {
            port_str.parse::<u16>().map_err(|_| Error::Invalid(format!("端口无效：{url}")))?
        } else {
            default_port
        };
        (host.to_owned(), port)
    } else if let Some((host, port_str)) = authority.rsplit_once(':') {
        let port = port_str.parse::<u16>().map_err(|_| Error::Invalid(format!("端口无效：{url}")))?;
        (host.to_owned(), port)
    } else {
        (authority.to_owned(), default_port)
    };
    Ok(ParsedHttpUrl {
        secure,
        host,
        port,
        path_and_query,
    })
}

fn check_cancelled(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Acquire) {
        return Err(Error::Invalid(crate::updater::CANCELLED_MESSAGE.into()));
    }
    Ok(())
}

pub fn fetch_text(url: &str, timeout_ms: i32, cancel: &AtomicBool) -> Result<String> {
    check_cancelled(cancel)?;
    let lower = url.trim().to_ascii_lowercase();
    if lower.starts_with("file://") {
        let path = file_url_to_path(url.trim())?;
        let size = std::fs::metadata(&path)?.len();
        if size > MAX_TEXT_BYTES as u64 {
            return Err(Error::Invalid(format!(
                "更新清单过大（{size} 字节，上限 {MAX_TEXT_BYTES} 字节）"
            )));
        }
        let bytes = std::fs::read(&path)?;
        return String::from_utf8(bytes)
            .map_err(|error| Error::Invalid(format!("更新清单不是有效的 UTF-8：{error}")));
    }
    let mut buffer = Vec::new();
    stream_http(url.trim(), timeout_ms, cancel, &mut |chunk, _, _| {
        if buffer.len().saturating_add(chunk.len()) > MAX_TEXT_BYTES {
            return Err(Error::Invalid(format!(
                "更新清单响应过大（超过 {MAX_TEXT_BYTES} 字节上限）"
            )));
        }
        buffer.extend_from_slice(chunk);
        Ok(())
    })?;
    String::from_utf8(buffer)
        .map_err(|error| Error::Invalid(format!("更新清单不是有效的 UTF-8：{error}")))
}

pub fn download_file(
    url: &str,
    destination: &Path,
    timeout_ms: i32,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(u64, u64),
) -> Result<String> {
    check_cancelled(cancel)?;
    let lower = url.trim().to_ascii_lowercase();
    let mut output = File::create(destination)?;
    let mut hasher = Sha256::new();

    if lower.starts_with("file://") {
        let source_path = file_url_to_path(url.trim())?;
        let total = std::fs::metadata(&source_path)?.len();
        let mut input = File::open(&source_path)?;
        let mut buf = vec![0u8; CHUNK_SIZE];
        let mut downloaded = 0u64;
        loop {
            check_cancelled(cancel)?;
            let read = input.read(&mut buf)?;
            if read == 0 {
                break;
            }
            hasher.update(&buf[..read]);
            output.write_all(&buf[..read])?;
            downloaded += read as u64;
            on_progress(downloaded, total);
        }
        output.flush()?;
        return Ok(hex_lower(&hasher.finalize()));
    }

    stream_http(url.trim(), timeout_ms, cancel, &mut |chunk, downloaded, total| {
        hasher.update(chunk);
        output.write_all(chunk)?;
        on_progress(downloaded, total);
        Ok(())
    })?;
    output.flush()?;
    Ok(hex_lower(&hasher.finalize()))
}

fn stream_http(
    url: &str,
    timeout_ms: i32,
    cancel: &AtomicBool,
    sink: &mut dyn FnMut(&[u8], u64, u64) -> Result<()>,
) -> Result<()> {
    let parsed = parse_http_url(url)?;
    let lib = Library::system("winhttp.dll")?;
    unsafe {
        let open: WinHttpOpenFn = lib.symbol(b"WinHttpOpen\0")?;
        let close: WinHttpCloseHandleFn = lib.symbol(b"WinHttpCloseHandle\0")?;
        let set_timeouts: WinHttpSetTimeoutsFn = lib.symbol(b"WinHttpSetTimeouts\0")?;
        let set_option: WinHttpSetOptionFn = lib.symbol(b"WinHttpSetOption\0")?;
        let connect: WinHttpConnectFn = lib.symbol(b"WinHttpConnect\0")?;
        let open_request: WinHttpOpenRequestFn = lib.symbol(b"WinHttpOpenRequest\0")?;
        let send_request: WinHttpSendRequestFn = lib.symbol(b"WinHttpSendRequest\0")?;
        let receive_response: WinHttpReceiveResponseFn = lib.symbol(b"WinHttpReceiveResponse\0")?;
        let query_headers: WinHttpQueryHeadersFn = lib.symbol(b"WinHttpQueryHeaders\0")?;
        let read_data: WinHttpReadDataFn = lib.symbol(b"WinHttpReadData\0")?;

        let user_agent = wide("VNA-Updater");
        let session = WinHttpHandle::new(
            close,
            open(
                user_agent.as_ptr(),
                WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                std::ptr::null(),
                std::ptr::null(),
                0,
            ),
            "WinHttpOpen",
        )?;
        let _ = set_timeouts(session.handle, timeout_ms, timeout_ms, timeout_ms, timeout_ms);

        // Enable TLS 1.2 (essential for Windows 7 SP1 SChannel HTTPS).
        let protocols: u32 = WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2
            | WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_1
            | WINHTTP_FLAG_SECURE_PROTOCOL_TLS1;
        if set_option(
            session.handle,
            WINHTTP_OPTION_SECURE_PROTOCOLS,
            (&protocols as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        ) == 0
        {
            let tls12: u32 = WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2;
            let _ = set_option(
                session.handle,
                WINHTTP_OPTION_SECURE_PROTOCOLS,
                (&tls12 as *const u32).cast(),
                std::mem::size_of::<u32>() as u32,
            );
        }

        let host_w = wide(&parsed.host);
        let connection = WinHttpHandle::new(
            close,
            connect(session.handle, host_w.as_ptr(), parsed.port, 0),
            "WinHttpConnect",
        )?;
        let verb = wide("GET");
        let path_w = wide(&parsed.path_and_query);
        let flags = if parsed.secure { WINHTTP_FLAG_SECURE } else { 0 };
        let request = WinHttpHandle::new(
            close,
            open_request(
                connection.handle,
                verb.as_ptr(),
                path_w.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                flags,
            ),
            "WinHttpOpenRequest",
        )?;

        check_cancelled(cancel)?;
        if send_request(request.handle, std::ptr::null(), 0, std::ptr::null_mut(), 0, 0, 0) == 0 {
            return Err(Error::Backend(format!(
                "HTTP 请求发送失败（{url}）：{}",
                std::io::Error::last_os_error()
            )));
        }
        if receive_response(request.handle, std::ptr::null_mut()) == 0 {
            return Err(Error::Backend(format!(
                "HTTP 响应接收失败（{url}）：{}",
                std::io::Error::last_os_error()
            )));
        }

        let mut status: u32 = 0;
        let mut status_len = std::mem::size_of::<u32>() as u32;
        if query_headers(
            request.handle,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            std::ptr::null(),
            (&mut status as *mut u32).cast(),
            &mut status_len,
            std::ptr::null_mut(),
        ) == 0
        {
            return Err(Error::Backend(format!(
                "无法读取 HTTP 状态码（{url}）：{}",
                std::io::Error::last_os_error()
            )));
        }
        if !(200..300).contains(&status) {
            return Err(Error::Backend(format!("HTTP {status}：{url}")));
        }

        let mut len_buf = [0u16; 64];
        let mut len_bytes = (len_buf.len() * 2) as u32;
        let total = if query_headers(
            request.handle,
            WINHTTP_QUERY_CONTENT_LENGTH,
            std::ptr::null(),
            len_buf.as_mut_ptr().cast(),
            &mut len_bytes,
            std::ptr::null_mut(),
        ) != 0
        {
            let count = (len_bytes as usize) / 2;
            String::from_utf16_lossy(&len_buf[..count]).trim().parse::<u64>().unwrap_or(0)
        } else {
            0
        };

        let mut chunk = vec![0u8; CHUNK_SIZE];
        let mut downloaded = 0u64;
        loop {
            check_cancelled(cancel)?;
            let mut read: u32 = 0;
            if read_data(
                request.handle,
                chunk.as_mut_ptr().cast(),
                chunk.len() as u32,
                &mut read,
            ) == 0
            {
                return Err(Error::Backend(format!(
                    "HTTP 读取数据失败（{url}）：{}",
                    std::io::Error::last_os_error()
                )));
            }
            if read == 0 {
                break;
            }
            downloaded += u64::from(read);
            sink(&chunk[..read as usize], downloaded, total)?;
        }
    }
    Ok(())
}

pub fn sha256_bytes(data: &[u8]) -> String {
    hex_lower(&Sha256::digest(data))
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_relative_and_absolute_urls_like_urljoin() {
        assert_eq!(
            resolve_url("https://nas.example.com/pythonvna/manifest.json", "pkg.zip"),
            "https://nas.example.com/pythonvna/pkg.zip"
        );
        assert_eq!(
            resolve_url("https://nas.example.com/pythonvna/manifest.json", "/releases/pkg.zip"),
            "https://nas.example.com/releases/pkg.zip"
        );
        assert_eq!(
            resolve_url("https://nas.example.com/pythonvna/v1/manifest.json", "../pkg.zip"),
            "https://nas.example.com/pythonvna/pkg.zip"
        );
        assert_eq!(
            resolve_url("file:///C:/share/pythonvna/manifest.json", "update.zip"),
            "file:///C:/share/pythonvna/update.zip"
        );
        assert_eq!(
            resolve_url("https://a.example/m.json", "http://b.example/x.zip"),
            "http://b.example/x.zip"
        );
    }

    #[test]
    fn converts_local_and_unc_file_urls() {
        assert_eq!(
            file_url_to_path("file:///C:/Temp/test%20dir/manifest.json").unwrap(),
            PathBuf::from(r"C:\Temp\test dir\manifest.json")
        );
        assert_eq!(
            file_url_to_path("file://nas01/share/vna/manifest.json").unwrap(),
            PathBuf::from(r"\\nas01\share\vna\manifest.json")
        );
    }

    #[test]
    fn parses_query_without_slash_in_http_url() {
        let parsed = parse_http_url("https://update.example.com?token=abc#frag").unwrap();
        assert!(parsed.secure);
        assert_eq!(parsed.host, "update.example.com");
        assert_eq!(parsed.port, 443);
        assert_eq!(parsed.path_and_query, "/?token=abc");
    }
}
