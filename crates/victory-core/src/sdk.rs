//! NVIDIA Streamline / NGX SDK verification and HTTPS auto-fetcher.
//!
//! All SDK binaries live outside the repository and outside `game_dir`
//! (defaulting to `%LOCALAPPDATA%\victory\sdk`). Every downloaded or loaded
//! binary is checked against `ensure_outside_repo` / `ensure_outside_game_dir`,
//! optional pinned SHA-256 digests, and Windows Authenticode (`WinVerifyTrust`).

use std::fs::File;
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};

use crate::config;
use crate::policy::{self, PolicyError};

/// Maximum size accepted for a single downloaded SDK binary (256 MiB).
pub const MAX_SDK_FILE_BYTES: u64 = 256 * 1024 * 1024;

/// Core Streamline 2.14.16 Ada Suite DLL filenames.
pub const STREAMLINE_ADA_DLLS: &[&str] = &[
    "sl.interposer.dll",
    "sl.common.dll",
    "sl.dlss.dll",
    "sl.dlss_d.dll",
    "sl.dlss_g.dll",
    "sl.reflex.dll",
    "sl.pcl.dll",
    "sl.nis.dll",
    "sl.deepdvc.dll",
    "sl.nrd.dll",
];

#[derive(Debug, Clone)]
pub struct SdkComponent {
    pub file_name: String,
    pub url: Option<String>,
    pub expected_sha256: Option<[u8; 32]>,
    pub require_authenticode: bool,
    pub required: bool,
}

impl SdkComponent {
    pub fn new(file_name: impl Into<String>) -> Self {
        Self {
            file_name: file_name.into(),
            url: None,
            expected_sha256: None,
            require_authenticode: true,
            required: false,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct SdkReport {
    pub verified: Vec<String>,
    pub missing_optional: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum SdkError {
    #[error(transparent)]
    Policy(#[from] PolicyError),
    #[error("invalid SDK filename {0:?}")]
    InvalidFileName(String),
    #[error("refusing non-HTTPS SDK URL: {0}")]
    InsecureUrl(String),
    #[error("invalid SHA-256 hex digest: {0}")]
    InvalidDigest(String),
    #[error("SHA-256 mismatch for {path}: expected {expected}, got {actual}")]
    Sha256Mismatch {
        path: PathBuf,
        expected: String,
        actual: String,
    },
    #[error("Authenticode signature verification failed for {path} (code {code:#x})")]
    UntrustedSignature { path: PathBuf, code: u32 },
    #[error("required SDK component missing: {0}")]
    MissingRequired(PathBuf),
    #[error("downloaded SDK file exceeds {MAX_SDK_FILE_BYTES} bytes limit")]
    TooLarge,
    #[error("HTTPS fetch failed: {0}")]
    Http(String),
    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
}

/// Default SDK directory (`%LOCALAPPDATA%\victory\sdk`), verified outside the repo.
pub fn default_sdk_dir() -> Result<PathBuf, SdkError> {
    let root = config::default_victory_root().map_err(|e| SdkError::Io {
        path: PathBuf::from("victory"),
        source: std::io::Error::other(e.to_string()),
    })?;
    let dir = root.join("sdk");
    policy::ensure_outside_repo(&dir)?;
    Ok(dir)
}

/// Validates that `sdk_dir` is outside both the repository and `game_dir`.
pub fn validate_sdk_dir(sdk_dir: &Path, game_dir: Option<&Path>) -> Result<(), SdkError> {
    policy::ensure_writable_user_dir(sdk_dir, game_dir)?;
    Ok(())
}

/// Default Streamline 2.14.16 component list.
///
/// `[INCERTEZA-3]`: exact pinned SHA-256 digests for Streamline 2.14.16 DLLs
/// are supplied by the user's manifest or `VICTORY_STREAMLINE_MANIFEST`;
/// Authenticode (`WinVerifyTrust`) remains enforced by default.
pub fn default_streamline_manifest() -> Vec<SdkComponent> {
    STREAMLINE_ADA_DLLS
        .iter()
        .map(|&name| {
            let mut comp = SdkComponent::new(name);
            comp.required = name == "sl.interposer.dll";
            comp
        })
        .collect()
}

/// Verifies all components present in `sdk_dir` against policy, SHA-256 (if pinned),
/// and Windows Authenticode (`WinVerifyTrust`).
pub fn verify_sdk_dir(
    sdk_dir: &Path,
    manifest: &[SdkComponent],
    game_dir: Option<&Path>,
) -> Result<SdkReport, SdkError> {
    validate_sdk_dir(sdk_dir, game_dir)?;
    let mut report = SdkReport::default();

    for comp in manifest {
        validate_file_name(&comp.file_name)?;
        let path = sdk_dir.join(&comp.file_name);
        if !path.is_file() {
            if comp.required {
                return Err(SdkError::MissingRequired(path));
            }
            report.missing_optional.push(comp.file_name.clone());
            continue;
        }
        if let Some(expected) = comp.expected_sha256 {
            verify_sha256(&path, &expected)?;
        }
        if comp.require_authenticode {
            verify_authenticode(&path)?;
        }
        report.verified.push(comp.file_name.clone());
    }

    Ok(report)
}

fn validate_file_name(name: &str) -> Result<(), SdkError> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains(':')
    {
        return Err(SdkError::InvalidFileName(name.to_string()));
    }
    Ok(())
}

/// Computes the SHA-256 digest of an in-memory buffer.
pub fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher.finalize()
}

/// Computes the SHA-256 digest of a file using streaming 64 KiB reads.
pub fn sha256_file(path: &Path) -> Result<[u8; 32], SdkError> {
    let file = File::open(path).map_err(|source| SdkError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let mut reader = BufReader::new(file);
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf).map_err(|source| SdkError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize())
}

/// Verifies that `path` matches `expected` SHA-256 digest.
pub fn verify_sha256(path: &Path, expected: &[u8; 32]) -> Result<(), SdkError> {
    let actual = sha256_file(path)?;
    if &actual != expected {
        return Err(SdkError::Sha256Mismatch {
            path: path.to_path_buf(),
            expected: format_sha256_hex(expected),
            actual: format_sha256_hex(&actual),
        });
    }
    Ok(())
}

pub fn parse_sha256_hex(hex: &str) -> Result<[u8; 32], SdkError> {
    let trimmed = hex.trim();
    if trimmed.len() != 64 {
        return Err(SdkError::InvalidDigest(hex.to_string()));
    }
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        let pair = &trimmed[i * 2..i * 2 + 2];
        *slot = u8::from_str_radix(pair, 16)
            .map_err(|_| SdkError::InvalidDigest(hex.to_string()))?;
    }
    Ok(out)
}

pub fn format_sha256_hex(digest: &[u8; 32]) -> String {
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Verifies Windows Authenticode signature on `path` via `WinVerifyTrust`.
#[cfg(windows)]
pub fn verify_authenticode(path: &Path) -> Result<(), SdkError> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;

    #[repr(C)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    #[repr(C)]
    struct WinTrustFileInfo {
        cb_struct: u32,
        pcwsz_file_path: *const u16,
        h_file: *mut c_void,
        pg_known_subject: *mut Guid,
    }

    #[repr(C)]
    struct WinTrustData {
        cb_struct: u32,
        p_policy_callback_data: *mut c_void,
        p_sip_client_data: *mut c_void,
        dw_ui_choice: u32,
        fdw_revocation_checks: u32,
        dw_union_choice: u32,
        p_file: *mut WinTrustFileInfo,
        dw_state_action: u32,
        h_wv_data: *mut c_void,
        pwsz_url_reference: *mut u16,
        dw_prov_flags: u32,
        dw_ui_context: u32,
        p_signature_settings: *mut c_void,
    }

    #[link(name = "wintrust")]
    unsafe extern "system" {
        fn WinVerifyTrust(
            hwnd: *mut c_void,
            pg_action_id: *mut Guid,
            p_wvt_data: *mut c_void,
        ) -> i32;
    }

    const WTD_UI_NONE: u32 = 2;
    const WTD_REVOKE_NONE: u32 = 0;
    const WTD_CHOICE_FILE: u32 = 1;
    const WTD_STATEACTION_VERIFY: u32 = 1;
    const WTD_STATEACTION_CLOSE: u32 = 2;
    const WINTRUST_ACTION_GENERIC_VERIFY_V2: Guid = Guid {
        data1: 0x00aa_c56b,
        data2: 0xcd44,
        data3: 0x11d0,
        data4: [0x8c, 0xc2, 0x00, 0xc0, 0x4f, 0xc2, 0x95, 0xee],
    };

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut file_info = WinTrustFileInfo {
        cb_struct: size_of::<WinTrustFileInfo>() as u32,
        pcwsz_file_path: wide.as_ptr(),
        h_file: std::ptr::null_mut(),
        pg_known_subject: std::ptr::null_mut(),
    };
    let mut trust_data = WinTrustData {
        cb_struct: size_of::<WinTrustData>() as u32,
        p_policy_callback_data: std::ptr::null_mut(),
        p_sip_client_data: std::ptr::null_mut(),
        dw_ui_choice: WTD_UI_NONE,
        fdw_revocation_checks: WTD_REVOKE_NONE,
        dw_union_choice: WTD_CHOICE_FILE,
        p_file: &mut file_info,
        dw_state_action: WTD_STATEACTION_VERIFY,
        h_wv_data: std::ptr::null_mut(),
        pwsz_url_reference: std::ptr::null_mut(),
        dw_prov_flags: 0,
        dw_ui_context: 0,
        p_signature_settings: std::ptr::null_mut(),
    };
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;

    // SAFETY: `wide` stays alive for the duration of both WinVerifyTrust calls;
    // `file_info` and `trust_data` have valid `cb_struct` sizes and pointers.
    let status = unsafe {
        WinVerifyTrust(
            std::ptr::null_mut(),
            &mut action,
            (&raw mut trust_data).cast(),
        )
    };
    trust_data.dw_state_action = WTD_STATEACTION_CLOSE;
    // SAFETY: Closes the WinVerifyTrust state handle opened above.
    unsafe {
        WinVerifyTrust(
            std::ptr::null_mut(),
            &mut action,
            (&raw mut trust_data).cast(),
        );
    }

    if status == 0 {
        Ok(())
    } else {
        Err(SdkError::UntrustedSignature {
            path: path.to_path_buf(),
            code: status as u32,
        })
    }
}

#[cfg(not(windows))]
pub fn verify_authenticode(path: &Path) -> Result<(), SdkError> {
    let _ = path;
    Ok(())
}

/// Downloads an SDK binary over HTTPS (TLS) into `dest_dir/file_name` using
/// atomic `.part` staging, checking policy, SHA-256, and Authenticode before
/// promoting the file.
#[cfg(windows)]
pub fn fetch_https_verified(
    url: &str,
    dest_dir: &Path,
    file_name: &str,
    game_dir: Option<&Path>,
    expected_sha256: Option<&[u8; 32]>,
    require_authenticode: bool,
) -> Result<PathBuf, SdkError> {
    validate_file_name(file_name)?;
    validate_sdk_dir(dest_dir, game_dir)?;
    let (host, port, path_and_query) = parse_https_url(url)?;

    let part_path = dest_dir.join(format!("{file_name}.part"));
    let final_path = dest_dir.join(file_name);

    let download_res = (|| -> Result<(), SdkError> {
        let mut out = File::create(&part_path).map_err(|source| SdkError::Io {
            path: part_path.clone(),
            source,
        })?;
        winhttp_download_https(&host, port, &path_and_query, &mut out)?;
        out.flush().map_err(|source| SdkError::Io {
            path: part_path.clone(),
            source,
        })?;
        drop(out);

        if let Some(expected) = expected_sha256 {
            verify_sha256(&part_path, expected)?;
        }
        if require_authenticode {
            verify_authenticode(&part_path)?;
        }
        Ok(())
    })();

    if let Err(err) = download_res {
        let _ = std::fs::remove_file(&part_path);
        return Err(err);
    }

    std::fs::rename(&part_path, &final_path).map_err(|source| SdkError::Io {
        path: final_path.clone(),
        source,
    })?;
    Ok(final_path)
}

#[cfg(not(windows))]
pub fn fetch_https_verified(
    url: &str,
    dest_dir: &Path,
    file_name: &str,
    game_dir: Option<&Path>,
    _expected_sha256: Option<&[u8; 32]>,
    _require_authenticode: bool,
) -> Result<PathBuf, SdkError> {
    validate_file_name(file_name)?;
    validate_sdk_dir(dest_dir, game_dir)?;
    let _ = parse_https_url(url)?;
    Err(SdkError::Http(
        "HTTPS SDK fetcher is only supported on Windows".to_string(),
    ))
}

fn parse_https_url(url: &str) -> Result<(String, u16, String), SdkError> {
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| SdkError::InsecureUrl(url.to_string()))?;
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if authority.is_empty() || authority.contains('@') {
        return Err(SdkError::Http(format!("invalid authority in URL: {url}")));
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if !h.is_empty() => {
            let port: u16 = p
                .parse()
                .map_err(|_| SdkError::Http(format!("invalid port in URL: {url}")))?;
            (h.to_string(), port)
        }
        _ => (authority.to_string(), 443),
    };
    Ok((host, port, path.to_string()))
}

#[cfg(windows)]
fn winhttp_download_https(
    host: &str,
    port: u16,
    path: &str,
    out: &mut File,
) -> Result<(), SdkError> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;

    type HInternet = *mut c_void;

    #[link(name = "winhttp")]
    unsafe extern "system" {
        fn WinHttpOpen(
            psz_agent_w: *const u16,
            dw_access_type: u32,
            psz_proxy_w: *const u16,
            psz_proxy_bypass_w: *const u16,
            dw_flags: u32,
        ) -> HInternet;
        fn WinHttpConnect(
            h_session: HInternet,
            pswz_server_name: *const u16,
            n_server_port: u16,
            dw_reserved: u32,
        ) -> HInternet;
        fn WinHttpOpenRequest(
            h_connect: HInternet,
            pwsz_verb: *const u16,
            pwsz_object_name: *const u16,
            pwsz_version: *const u16,
            pwsz_referrer: *const u16,
            ppwsz_accept_types: *const *const u16,
            dw_flags: u32,
        ) -> HInternet;
        fn WinHttpSendRequest(
            h_request: HInternet,
            lpsz_headers: *const u16,
            dw_headers_length: u32,
            lp_optional: *mut c_void,
            dw_optional_length: u32,
            dw_total_length: u32,
            dw_context: usize,
        ) -> i32;
        fn WinHttpReceiveResponse(h_request: HInternet, lp_reserved: *mut c_void) -> i32;
        fn WinHttpQueryDataAvailable(
            h_request: HInternet,
            lpdw_number_of_bytes_available: *mut u32,
        ) -> i32;
        fn WinHttpReadData(
            h_request: HInternet,
            lp_buffer: *mut c_void,
            dw_number_of_bytes_to_read: u32,
            lpdw_number_of_bytes_read: *mut u32,
        ) -> i32;
        fn WinHttpCloseHandle(h_internet: HInternet) -> i32;
    }

    const WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY: u32 = 4;
    const WINHTTP_FLAG_SECURE: u32 = 0x0080_0000;

    fn to_wide(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    struct HandleGuard(HInternet);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: Handle was returned by a WinHttp* constructor and not yet closed.
                unsafe {
                    WinHttpCloseHandle(self.0);
                }
            }
        }
    }

    let agent = to_wide("VIctory-SDK-Fetcher/0.1");
    let host_w = to_wide(host);
    let verb_w = to_wide("GET");
    let path_w = to_wide(path);

    // SAFETY: Null-terminated UTF-16 strings outlive the WinHTTP calls.
    let session = HandleGuard(unsafe {
        WinHttpOpen(
            agent.as_ptr(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            std::ptr::null(),
            std::ptr::null(),
            0,
        )
    });
    if session.0.is_null() {
        return Err(SdkError::Http("WinHttpOpen failed".to_string()));
    }

    // SAFETY: `session` is valid and `host_w` is null-terminated.
    let connect = HandleGuard(unsafe { WinHttpConnect(session.0, host_w.as_ptr(), port, 0) });
    if connect.0.is_null() {
        return Err(SdkError::Http("WinHttpConnect failed".to_string()));
    }

    // SAFETY: `connect` is valid, `WINHTTP_FLAG_SECURE` enforces TLS.
    let request = HandleGuard(unsafe {
        WinHttpOpenRequest(
            connect.0,
            verb_w.as_ptr(),
            path_w.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        )
    });
    if request.0.is_null() {
        return Err(SdkError::Http("WinHttpOpenRequest failed".to_string()));
    }

    // SAFETY: `request` is valid; no optional body is passed.
    if unsafe { WinHttpSendRequest(request.0, std::ptr::null(), 0, std::ptr::null_mut(), 0, 0, 0) }
        == 0
    {
        return Err(SdkError::Http("WinHttpSendRequest failed".to_string()));
    }
    // SAFETY: `request` was sent above.
    if unsafe { WinHttpReceiveResponse(request.0, std::ptr::null_mut()) } == 0 {
        return Err(SdkError::Http("WinHttpReceiveResponse failed".to_string()));
    }

    let mut total: u64 = 0;
    let mut buf = [0u8; 64 * 1024];
    loop {
        let mut avail: u32 = 0;
        // SAFETY: `request` has a response; `avail` is a valid out-pointer.
        if unsafe { WinHttpQueryDataAvailable(request.0, &mut avail) } == 0 {
            return Err(SdkError::Http(
                "WinHttpQueryDataAvailable failed".to_string(),
            ));
        }
        if avail == 0 {
            break;
        }
        let to_read = (avail as usize).min(buf.len()) as u32;
        let mut read: u32 = 0;
        // SAFETY: `buf` has at least `to_read` bytes of writable capacity.
        if unsafe { WinHttpReadData(request.0, buf.as_mut_ptr().cast(), to_read, &mut read) } == 0 {
            return Err(SdkError::Http("WinHttpReadData failed".to_string()));
        }
        if read == 0 {
            break;
        }
        total = total.saturating_add(u64::from(read));
        if total > MAX_SDK_FILE_BYTES {
            return Err(SdkError::TooLarge);
        }
        out.write_all(&buf[..read as usize])
            .map_err(|source| SdkError::Io {
                path: PathBuf::from(path),
                source,
            })?;
    }
    Ok(())
}

// Pure-Rust FIPS 180-4 SHA-256 implementation (no external crate needed).
struct Sha256 {
    state: [u32; 8],
    bit_len: u64,
    buf: [u8; 64],
    buf_len: usize,
}

impl Sha256 {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            bit_len: 0,
            buf: [0; 64],
            buf_len: 0,
        }
    }

    fn update(&mut self, mut input: &[u8]) {
        self.bit_len = self.bit_len.wrapping_add((input.len() as u64) * 8);
        if self.buf_len > 0 {
            let need = 64 - self.buf_len;
            let take = need.min(input.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&input[..take]);
            self.buf_len += take;
            input = &input[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
        while input.len() >= 64 {
            let (block, rest) = input.split_at(64);
            self.compress(block.try_into().expect("64-byte slice"));
            input = rest;
        }
        if !input.is_empty() {
            self.buf[..input.len()].copy_from_slice(input);
            self.buf_len = input.len();
        }
    }

    fn finalize(mut self) -> [u8; 32] {
        let len = self.buf_len;
        self.buf[len] = 0x80;
        if len >= 56 {
            self.buf[len + 1..].fill(0);
            let block = self.buf;
            self.compress(&block);
            self.buf.fill(0);
        } else {
            self.buf[len + 1..56].fill(0);
        }
        self.buf[56..64].copy_from_slice(&self.bit_len.to_be_bytes());
        let block = self.buf;
        self.compress(&block);

        let mut out = [0u8; 32];
        for (i, word) in self.state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (i, chunk) in block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(Self::K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        let add = [a, b, c, d, e, f, g, h];
        for (slot, delta) in self.state.iter_mut().zip(add) {
            *slot = slot.wrapping_add(delta);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_known_vectors() {
        let empty = format_sha256_hex(&sha256_bytes(b""));
        assert_eq!(
            empty,
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        let abc = format_sha256_hex(&sha256_bytes(b"abc"));
        assert_eq!(
            abc,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn sdk_dir_rejects_repo_and_game_dir() {
        let repo_sdk = Path::new(env!("CARGO_MANIFEST_DIR")).join("sdk-test");
        assert!(matches!(
            validate_sdk_dir(&repo_sdk, None),
            Err(SdkError::Policy(PolicyError::InsideRepo { .. }))
        ));

        let temp = tempfile::tempdir().expect("tempdir");
        let game_dir = temp.path().join("game");
        std::fs::create_dir_all(&game_dir).expect("mkdir");
        let inside_game = game_dir.join("sdk");
        assert!(matches!(
            validate_sdk_dir(&inside_game, Some(&game_dir)),
            Err(SdkError::Policy(PolicyError::InsideGameDir { .. }))
        ));
    }

    #[test]
    fn verify_sha256_rejects_mismatch() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dll = temp.path().join("sl.interposer.dll");
        std::fs::write(&dll, b"synthetic-dll").expect("write");
        let wrong = [0u8; 32];
        assert!(matches!(
            verify_sha256(&dll, &wrong),
            Err(SdkError::Sha256Mismatch { .. })
        ));
        let right = sha256_bytes(b"synthetic-dll");
        verify_sha256(&dll, &right).expect("matching digest");
    }

    #[cfg(windows)]
    #[test]
    fn verify_authenticode_rejects_unsigned_file() {
        let temp = tempfile::tempdir().expect("tempdir");
        let fake = temp.path().join("unsigned.dll");
        std::fs::write(&fake, b"MZ-not-signed").expect("write");
        assert!(matches!(
            verify_authenticode(&fake),
            Err(SdkError::UntrustedSignature { .. })
        ));
    }

    #[test]
    fn fetch_rejects_non_https_url() {
        let temp = tempfile::tempdir().expect("tempdir");
        let err = fetch_https_verified(
            "http://example.com/sl.interposer.dll",
            temp.path(),
            "sl.interposer.dll",
            None,
            None,
            true,
        )
        .unwrap_err();
        assert!(matches!(err, SdkError::InsecureUrl(_)));
    }
}
