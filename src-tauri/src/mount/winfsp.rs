#![cfg(windows)]

use std::ffi::{c_void, CString};
use std::fs;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use windows::core::{PCSTR, PCWSTR};
use windows::Win32::Foundation::{LocalFree, HMODULE};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{GetSecurityDescriptorLength, PSECURITY_DESCRIPTOR};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};

use super::bridge::{wide_to_path, Bridge};
use super::winvfs;
use crate::error::{AppError, Result};
use crate::security::crypto::data_dir;
use crate::vfs::types::{path_parent, OpenFlags, VfsAttr};

#[cfg(xdrives_winfsp_bundled)]
const BUNDLED_DLL: &[u8] =
    include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/vendor/winfsp/winfsp-x64.dll"));

const WINFSP_MSI_URL: &str =
    "https://github.com/winfsp/winfsp/releases/download/v2.1/winfsp-2.1.25156.msi";

const STATUS_SUCCESS: i32 = 0;
const STATUS_BUFFER_OVERFLOW: i32 = 0x8000_0005u32 as i32;
const STATUS_END_OF_FILE: i32 = 0xC000_0011u32 as i32;
const STATUS_ACCESS_DENIED: i32 = 0xC000_0022u32 as i32;
const STATUS_OBJECT_NAME_INVALID: i32 = 0xC000_0033u32 as i32;
const STATUS_OBJECT_NAME_NOT_FOUND: i32 = 0xC000_0034u32 as i32;
const STATUS_OBJECT_NAME_COLLISION: i32 = 0xC000_0035u32 as i32;
const STATUS_INVALID_PARAMETER: i32 = 0xC000_000Du32 as i32;
const STATUS_DISK_FULL: i32 = 0xC000_007Fu32 as i32;
const STATUS_MEDIA_WRITE_PROTECTED: i32 = 0xC000_00A2u32 as i32;
const STATUS_FILE_IS_A_DIRECTORY: i32 = 0xC000_00BAu32 as i32;
const STATUS_DIRECTORY_NOT_EMPTY: i32 = 0xC000_0101u32 as i32;
const STATUS_NOT_A_DIRECTORY: i32 = 0xC000_0103u32 as i32;
const STATUS_NAME_TOO_LONG: i32 = 0xC000_0106u32 as i32;
const STATUS_UNEXPECTED_IO_ERROR: i32 = 0xC000_00E9u32 as i32;
const STATUS_SHARING_VIOLATION: i32 = 0xC000_0043u32 as i32;

const FILE_DIRECTORY_FILE: u32 = 0x0000_0001;
const FILE_NON_DIRECTORY_FILE: u32 = 0x0000_0040;
const FSP_CLEANUP_DELETE: u32 = 0x01;
const DIR_INFO_BASE: usize = 104;
const VOLUME_PARAMS_SIZE: usize = 504;
const SECTOR: u64 = 4096;

type NtStatus = i32;
type FileSystem = *mut c_void;

#[repr(C)]
struct VolumeInfo {
    total_size: u64,
    free_size: u64,
    volume_label_length: u16,
    volume_label: [u16; 32],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FileInfo {
    file_attributes: u32,
    reparse_tag: u32,
    allocation_size: u64,
    file_size: u64,
    creation_time: u64,
    last_access_time: u64,
    last_write_time: u64,
    change_time: u64,
    index_number: u64,
    hard_links: u32,
    ea_size: u32,
}

#[repr(C)]
struct FileSystemInterface {
    get_volume_info: Option<unsafe extern "C" fn(FileSystem, *mut VolumeInfo) -> NtStatus>,
    set_volume_label: Option<unsafe extern "C" fn(FileSystem, *mut u16, *mut VolumeInfo) -> NtStatus>,
    get_security_by_name: Option<
        unsafe extern "C" fn(FileSystem, *mut u16, *mut u32, *mut c_void, *mut usize) -> NtStatus,
    >,
    create: Option<
        unsafe extern "C" fn(
            FileSystem,
            *mut u16,
            u32,
            u32,
            u32,
            *mut c_void,
            u64,
            *mut *mut c_void,
            *mut FileInfo,
        ) -> NtStatus,
    >,
    open: Option<
        unsafe extern "C" fn(FileSystem, *mut u16, u32, u32, *mut *mut c_void, *mut FileInfo) -> NtStatus,
    >,
    overwrite: Option<
        unsafe extern "C" fn(FileSystem, *mut c_void, u32, u8, u64, *mut FileInfo) -> NtStatus,
    >,
    cleanup: Option<unsafe extern "C" fn(FileSystem, *mut c_void, *mut u16, u32)>,
    close: Option<unsafe extern "C" fn(FileSystem, *mut c_void)>,
    read: Option<
        unsafe extern "C" fn(FileSystem, *mut c_void, *mut c_void, u64, u32, *mut u32) -> NtStatus,
    >,
    write: Option<
        unsafe extern "C" fn(
            FileSystem,
            *mut c_void,
            *mut c_void,
            u64,
            u32,
            u8,
            u8,
            *mut u32,
            *mut FileInfo,
        ) -> NtStatus,
    >,
    flush: Option<unsafe extern "C" fn(FileSystem, *mut c_void, *mut FileInfo) -> NtStatus>,
    get_file_info: Option<unsafe extern "C" fn(FileSystem, *mut c_void, *mut FileInfo) -> NtStatus>,
    set_basic_info: Option<
        unsafe extern "C" fn(
            FileSystem,
            *mut c_void,
            u32,
            u64,
            u64,
            u64,
            u64,
            *mut FileInfo,
        ) -> NtStatus,
    >,
    set_file_size:
        Option<unsafe extern "C" fn(FileSystem, *mut c_void, u64, u8, *mut FileInfo) -> NtStatus>,
    can_delete: Option<unsafe extern "C" fn(FileSystem, *mut c_void, *mut u16) -> NtStatus>,
    rename: Option<
        unsafe extern "C" fn(FileSystem, *mut c_void, *mut u16, *mut u16, u8) -> NtStatus,
    >,
    get_security:
        Option<unsafe extern "C" fn(FileSystem, *mut c_void, *mut c_void, *mut usize) -> NtStatus>,
    set_security: Option<unsafe extern "C" fn(FileSystem, *mut c_void, u32, *mut c_void) -> NtStatus>,
    read_directory: Option<
        unsafe extern "C" fn(
            FileSystem,
            *mut c_void,
            *mut u16,
            *mut u16,
            *mut c_void,
            u32,
            *mut u32,
        ) -> NtStatus,
    >,
    _unused: [*mut c_void; 45],
}

struct Api {
    create: unsafe extern "C" fn(*mut u16, *const u8, *const FileSystemInterface, *mut FileSystem) -> NtStatus,
    set_mount_point: unsafe extern "C" fn(FileSystem, *mut u16) -> NtStatus,
    start_dispatcher: unsafe extern "C" fn(FileSystem, u32) -> NtStatus,
    stop_dispatcher: unsafe extern "C" fn(FileSystem),
    remove_mount_point: unsafe extern "C" fn(FileSystem),
    delete: unsafe extern "C" fn(FileSystem),
    add_dir_info: unsafe extern "C" fn(*mut u8, *mut c_void, u32, *mut u32) -> u8,
}

struct Handle {
    path: String,
}

struct FsState {
    bridge: Bridge,
    sd: Vec<u8>,
    label: Vec<u16>,
    stat_cache: Mutex<Option<(Instant, u64, u64)>>,
}

pub struct WinFspMount {
    fs: FileSystem,
    state: *mut FsState,
    interface: *mut FileSystemInterface,
    letter: String,
}

unsafe impl Send for WinFspMount {}
unsafe impl Sync for WinFspMount {}

static API: OnceLock<std::result::Result<Api, String>> = OnceLock::new();

fn api() -> Result<&'static Api> {
    match API.get_or_init(load_api) {
        Ok(api) => Ok(api),
        Err(e) => Err(AppError::DriverMissing(e.clone())),
    }
}

pub fn available() -> bool {
    api().is_ok()
}

fn load_api() -> std::result::Result<Api, String> {
    let path = dll_path().ok_or_else(|| "bundled WinFsp DLL is missing".to_string())?;
    let wide = to_wide(&path);
    let module = unsafe { LoadLibraryW(PCWSTR(wide.as_ptr())) }.map_err(|e| e.to_string())?;
    if module.is_invalid() {
        return Err(format!("could not load {}", path.display()));
    }
    unsafe {
        Ok(Api {
            create: proc(module, "FspFileSystemCreate")?,
            set_mount_point: proc(module, "FspFileSystemSetMountPoint")?,
            start_dispatcher: proc(module, "FspFileSystemStartDispatcher")?,
            stop_dispatcher: proc(module, "FspFileSystemStopDispatcher")?,
            remove_mount_point: proc(module, "FspFileSystemRemoveMountPoint")?,
            delete: proc(module, "FspFileSystemDelete")?,
            add_dir_info: proc(module, "FspFileSystemAddDirInfo")?,
        })
    }
}

fn dll_name() -> &'static str {
    #[cfg(target_arch = "x86_64")]
    {
        "winfsp-x64.dll"
    }
    #[cfg(target_arch = "x86")]
    {
        "winfsp-x86.dll"
    }
    #[cfg(target_arch = "aarch64")]
    {
        "winfsp-a64.dll"
    }
}

fn dll_path() -> Option<PathBuf> {
    for p in bundled_dll_candidates() {
        if dll_looks_valid(&p) {
            return Some(p);
        }
    }
    if let Ok(path) = extract_bundled_dll() {
        return Some(path);
    }
    if let Some(dir) = install_dir() {
        let p = dir.join("bin").join(dll_name());
        if dll_looks_valid(&p) {
            return Some(p);
        }
    }
    for root in [
        r"C:\Program Files (x86)\WinFsp",
        r"C:\Program Files\WinFsp",
    ] {
        let p = Path::new(root).join("bin").join(dll_name());
        if dll_looks_valid(&p) {
            return Some(p);
        }
    }
    None
}

fn dll_looks_valid(path: &Path) -> bool {
    fs::metadata(path).map(|m| m.len() > 10_000).unwrap_or(false)
}

fn bundled_dll_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            out.push(dir.join(dll_name()));
            out.push(dir.join("vendor").join("winfsp").join(dll_name()));
        }
    }
    if let Ok(dir) = data_dir() {
        out.push(dir.join("native").join(dll_name()));
    }
    out
}

fn extract_bundled_dll() -> Result<PathBuf> {
    #[cfg(xdrives_winfsp_bundled)]
    {
        let dir = data_dir()?.join("native");
        fs::create_dir_all(&dir)?;
        let path = dir.join(dll_name());
        let bytes = BUNDLED_DLL;
        let stale = fs::metadata(&path)
            .map(|m| m.len() as usize != bytes.len())
            .unwrap_or(true);
        if stale {
            fs::write(&path, bytes)?;
        }
        return Ok(path);
    }
    #[cfg(not(xdrives_winfsp_bundled))]
    Err(AppError::DriverMissing("WinFsp DLL was not bundled".into()))
}

fn kernel_ready() -> bool {
    install_dir().is_some()
        || Path::new(r"C:\Program Files (x86)\WinFsp\bin")
            .join(dll_name())
            .exists()
        || Path::new(r"C:\Program Files\WinFsp\bin")
            .join(dll_name())
            .exists()
}

fn ensure_kernel() -> Result<()> {
    if kernel_ready() {
        return Ok(());
    }
    let dir = data_dir()?.join("native");
    fs::create_dir_all(&dir)?;
    let msi = dir.join("winfsp.msi");
    if !msi.exists() || fs::metadata(&msi).map(|m| m.len() < 100_000).unwrap_or(true) {
        let status = Command::new("powershell")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                &format!(
                    "Invoke-WebRequest -Uri '{}' -OutFile '{}'",
                    WINFSP_MSI_URL,
                    msi.display()
                ),
            ])
            .status()
            .map_err(|e| AppError::Mount(e.to_string()))?;
        if !status.success() {
            return Err(AppError::Mount(
                "could not download the bundled WinFsp installer".into(),
            ));
        }
    }
    let arglist = format!(
        "'/i','{}','/qn','/norestart'",
        msi.display().to_string().replace('\'', "''")
    );
    let status = Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &format!("Start-Process msiexec -ArgumentList {arglist} -Verb RunAs -Wait"),
        ])
        .status()
        .map_err(|e| AppError::Mount(e.to_string()))?;
    if !status.success() || !kernel_ready() {
        return Err(AppError::Mount(
            "WinFsp kernel driver is not installed. Approve the UAC prompt to install it once."
                .into(),
        ));
    }
    Ok(())
}

fn install_dir() -> Option<std::path::PathBuf> {
    let key = to_wide(r"SOFTWARE\WOW6432Node\WinFsp");
    let name = to_wide("InstallDir");
    let mut buf = [0u16; 260];
    let mut size = (buf.len() * 2) as u32;
    let ok = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(key.as_ptr()),
            PCWSTR(name.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    if ok.is_err() {
        return None;
    }
    let n = (size as usize / 2).saturating_sub(1).min(buf.len());
    let text = String::from_utf16_lossy(&buf[..n]);
    let text = text.trim_end_matches('\0').trim();
    if text.is_empty() {
        None
    } else {
        Some(std::path::PathBuf::from(text))
    }
}

unsafe fn proc<T>(module: HMODULE, name: &str) -> std::result::Result<T, String> {
    let c = CString::new(name).map_err(|_| format!("bad symbol {name}"))?;
    let p = unsafe { GetProcAddress(module, PCSTR(c.as_ptr().cast())) }
        .ok_or_else(|| format!("WinFsp missing {name}"))?;
    Ok(unsafe { std::mem::transmute_copy(&p) })
}

fn default_sd() -> Result<Vec<u8>> {
    let sddl = to_wide("O:BAG:BAD:P(A;;FA;;;WD)(A;;FA;;;BA)(A;;FA;;;SY)");
    let mut sd = PSECURITY_DESCRIPTOR::default();
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl.as_ptr()),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )
        .map_err(|e| AppError::Mount(e.to_string()))?;
        let len = GetSecurityDescriptorLength(sd) as usize;
        let bytes = std::slice::from_raw_parts(sd.0 as *const u8, len).to_vec();
        let _ = LocalFree(Some(windows::Win32::Foundation::HLOCAL(sd.0)));
        Ok(bytes)
    }
}

pub fn mount(bridge: Bridge, letter: &str) -> Result<WinFspMount> {
    ensure_kernel()?;
    let api = api()?;
    let letter = winvfs::parse_letter(letter).ok_or_else(|| {
        AppError::Mount(format!("WinFsp needs a drive letter, got {letter}"))
    })?;
    winvfs::release_letter(&letter);

    let label = if bridge.volume_label.trim().is_empty() {
        "xDrives".to_string()
    } else {
        bridge.volume_label.clone()
    };
    let serial = {
        let id = bridge.backend.config().id;
        let b = id.as_u128().to_le_bytes();
        u32::from_le_bytes([b[0], b[1], b[2], b[3]]) | 1
    };
    let params = volume_params(bridge.readonly, serial);
    let iface = Box::new(FileSystemInterface {
        get_volume_info: Some(op_get_volume_info),
        set_volume_label: None,
        get_security_by_name: Some(op_get_security_by_name),
        create: Some(op_create),
        open: Some(op_open),
        overwrite: Some(op_overwrite),
        cleanup: Some(op_cleanup),
        close: Some(op_close),
        read: Some(op_read),
        write: Some(op_write),
        flush: Some(op_flush),
        get_file_info: Some(op_get_file_info),
        set_basic_info: Some(op_set_basic_info),
        set_file_size: Some(op_set_file_size),
        can_delete: Some(op_can_delete),
        rename: Some(op_rename),
        get_security: Some(op_get_security),
        set_security: None,
        read_directory: Some(op_read_directory),
        _unused: [ptr::null_mut(); 45],
    });
    let interface = Box::into_raw(iface);
    let mut device = to_wide("WinFsp.Disk");
    let mut fs = ptr::null_mut();
    let status = unsafe { (api.create)(device.as_mut_ptr(), params.as_ptr(), interface, &mut fs) };
    if status < 0 || fs.is_null() {
        unsafe { drop(Box::from_raw(interface)) };
        return Err(AppError::Mount(format!(
            "FspFileSystemCreate 0x{status:08X}"
        )));
    }

    let state = Box::new(FsState {
        bridge: bridge.clone(),
        sd: default_sd()?,
        label: encode_label(&label),
        stat_cache: Mutex::new(None),
    });
    let state = Box::into_raw(state);
    unsafe {
        let slot = fs.cast::<u8>().add(8).cast::<*mut FsState>();
        *slot = state;
    }

    let mut mount = to_wide(&letter);
    let mut status = unsafe { (api.set_mount_point)(fs, mount.as_mut_ptr()) };
    if status < 0 {
        winvfs::release_letter(&letter);
        status = unsafe { (api.set_mount_point)(fs, mount.as_mut_ptr()) };
    }
    if status < 0 {
        unsafe {
            (api.delete)(fs);
            drop(Box::from_raw(state));
            drop(Box::from_raw(interface));
        }
        return Err(AppError::Mount(format!(
            "WinFsp mount {letter} 0x{status:08X}"
        )));
    }
    let status = unsafe { (api.start_dispatcher)(fs, 0) };
    if status < 0 {
        unsafe {
            (api.remove_mount_point)(fs);
            (api.delete)(fs);
            drop(Box::from_raw(state));
            drop(Box::from_raw(interface));
        }
        return Err(AppError::Mount(format!(
            "WinFsp dispatcher 0x{status:08X}"
        )));
    }

    winvfs::set_drive_appearance(&letter, &label);
    winvfs::notify_shell(&letter, true);
    crate::platform::remote_shell::register_mount(
        bridge.backend.config(),
        &letter,
        Path::new(&format!("{letter}\\")),
    );
    tracing::info!(letter = %letter, "mounted with WinFsp (Explorer volume size from remote)");

    Ok(WinFspMount {
        fs,
        state,
        interface,
        letter,
    })
}

impl WinFspMount {
    pub fn unmount(self) {
        crate::platform::remote_shell::unregister_mount(&self.letter);
        winvfs::clear_drive_appearance(&self.letter);
        winvfs::notify_shell(&self.letter, false);
        if let Ok(api) = api() {
            unsafe {
                (api.stop_dispatcher)(self.fs);
                (api.remove_mount_point)(self.fs);
                (api.delete)(self.fs);
            }
        }
        unsafe {
            drop(Box::from_raw(self.state));
            drop(Box::from_raw(self.interface));
        }
    }
}

fn volume_params(readonly: bool, serial: u32) -> [u8; VOLUME_PARAMS_SIZE] {
    let mut p = [0u8; VOLUME_PARAMS_SIZE];
    put_u16(&mut p, 0, VOLUME_PARAMS_SIZE as u16);
    put_u16(&mut p, 2, SECTOR as u16);
    put_u16(&mut p, 4, 1);
    put_u16(&mut p, 6, 255);
    put_u64(&mut p, 8, unix_to_filetime(Utc::now()));
    put_u32(&mut p, 16, serial);
    put_u32(&mut p, 32, 1000);
    let mut flags = (1 << 1) | (1 << 2) | (1 << 10) | (1 << 12) | (1 << 16);
    if readonly {
        flags |= 1 << 9;
    }
    put_u32(&mut p, 36, flags);
    write_wide(&mut p, 424, "XDRIVES", 16);
    put_u32(&mut p, 456, 1);
    put_u32(&mut p, 460, 1000);
    p
}

fn put_u16(buf: &mut [u8], off: usize, v: u16) {
    buf[off..off + 2].copy_from_slice(&v.to_le_bytes());
}

fn put_u32(buf: &mut [u8], off: usize, v: u32) {
    buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

fn put_u64(buf: &mut [u8], off: usize, v: u64) {
    buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

fn write_wide(buf: &mut [u8], off: usize, s: &str, max_chars: usize) {
    let mut w: Vec<u16> = s.encode_utf16().take(max_chars.saturating_sub(1)).collect();
    w.push(0);
    for (i, ch) in w.iter().enumerate() {
        let o = off + i * 2;
        if o + 1 < buf.len() {
            buf[o..o + 2].copy_from_slice(&ch.to_le_bytes());
        }
    }
}

fn to_wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    s.as_ref()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn encode_label(label: &str) -> Vec<u16> {
    label.encode_utf16().take(32).collect()
}

fn from_wide(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut len = 0;
    unsafe {
        while *p.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(p, len))
    }
}

fn unix_to_filetime(dt: DateTime<Utc>) -> u64 {
    const DIFF: i64 = 11_644_473_600;
    let secs = dt.timestamp() + DIFF;
    (secs.max(0) as u64)
        .saturating_mul(10_000_000)
        .saturating_add(u64::from(dt.timestamp_subsec_nanos()) / 100)
}

fn map_err(err: &AppError) -> NtStatus {
    match err {
        AppError::NotFound(_) => STATUS_OBJECT_NAME_NOT_FOUND,
        AppError::AlreadyExists(_) => STATUS_OBJECT_NAME_COLLISION,
        AppError::PermissionDenied(s) if s.contains("read-only") => STATUS_MEDIA_WRITE_PROTECTED,
        AppError::PermissionDenied(_) | AppError::Auth(_) => STATUS_ACCESS_DENIED,
        AppError::NotADirectory(_) => STATUS_NOT_A_DIRECTORY,
        AppError::IsADirectory(_) => STATUS_FILE_IS_A_DIRECTORY,
        AppError::DirectoryNotEmpty(_) => STATUS_DIRECTORY_NOT_EMPTY,
        AppError::Invalid(_) => STATUS_OBJECT_NAME_INVALID,
        AppError::NoSpace => STATUS_DISK_FULL,
        AppError::NameTooLong(_) => STATUS_NAME_TOO_LONG,
        AppError::Busy(_) => STATUS_SHARING_VIOLATION,
        _ => STATUS_UNEXPECTED_IO_ERROR,
    }
}

fn guarded(f: impl FnOnce() -> NtStatus) -> NtStatus {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(s) => s,
        Err(_) => STATUS_UNEXPECTED_IO_ERROR,
    }
}

unsafe fn state<'a>(fs: FileSystem) -> &'a FsState {
    let slot = unsafe { fs.cast::<u8>().add(8).cast::<*mut FsState>() };
    unsafe { &*(*slot) }
}

unsafe fn handle<'a>(ctx: *mut c_void) -> &'a Handle {
    unsafe { &*(ctx as *const Handle) }
}

fn vfs_path(name: *const u16) -> String {
    wide_to_path(&from_wide(name))
}

fn fill_info(attr: &VfsAttr, out: *mut FileInfo) {
    if out.is_null() {
        return;
    }
    let alloc = attr.size.next_multiple_of(SECTOR).max(if attr.is_dir() {
        SECTOR
    } else {
        attr.size
    });
    unsafe {
        *out = FileInfo {
            file_attributes: attr.windows_attributes(),
            reparse_tag: 0,
            allocation_size: alloc,
            file_size: attr.size,
            creation_time: unix_to_filetime(attr.crtime),
            last_access_time: unix_to_filetime(attr.atime),
            last_write_time: unix_to_filetime(attr.mtime),
            change_time: unix_to_filetime(attr.ctime),
            index_number: attr.ino,
            hard_links: attr.nlink,
            ea_size: 0,
        };
    }
}

fn copy_sd(fs: &FsState, dest: *mut c_void, size: *mut usize) -> NtStatus {
    if size.is_null() {
        return STATUS_SUCCESS;
    }
    let need = fs.sd.len();
    unsafe {
        let have = *size;
        *size = need;
        if dest.is_null() {
            return STATUS_SUCCESS;
        }
        if have < need {
            return STATUS_BUFFER_OVERFLOW;
        }
        ptr::copy_nonoverlapping(fs.sd.as_ptr(), dest.cast(), need);
    }
    STATUS_SUCCESS
}

fn open_handle(path: String, attr: &VfsAttr, out_ctx: *mut *mut c_void, out_info: *mut FileInfo) -> NtStatus {
    fill_info(attr, out_info);
    let boxed = Box::new(Handle { path });
    unsafe {
        *out_ctx = Box::into_raw(boxed).cast();
    }
    STATUS_SUCCESS
}

unsafe extern "C" fn op_get_volume_info(fs: FileSystem, info: *mut VolumeInfo) -> NtStatus {
    guarded(|| {
        let fs = unsafe { state(fs) };
        if info.is_null() {
            return STATUS_INVALID_PARAMETER;
        }
        let (total, free) = volume_sizes(fs);
        let mut label = [0u16; 32];
        let n = fs.label.len().min(32);
        label[..n].copy_from_slice(&fs.label[..n]);
        unsafe {
            *info = VolumeInfo {
                total_size: total,
                free_size: free,
                volume_label_length: (n * 2) as u16,
                volume_label: label,
            };
        }
        STATUS_SUCCESS
    })
}

fn volume_sizes(fs: &FsState) -> (u64, u64) {
    if let Ok(guard) = fs.stat_cache.lock() {
        if let Some((at, total, free)) = *guard {
            if at.elapsed() < Duration::from_secs(5) {
                return (total, free);
            }
        }
    }
    let (total, free) = match fs.bridge.block(fs.bridge.backend.cached_statfs()) {
        Ok(s) if s.blocks > 0 => {
            let unit = u64::from(s.bsize.max(1));
            (s.blocks.saturating_mul(unit), s.bavail.saturating_mul(unit))
        }
        _ => (0, 0),
    };
    if let Ok(mut guard) = fs.stat_cache.lock() {
        *guard = Some((Instant::now(), total, free));
    }
    (total, free)
}

unsafe extern "C" fn op_get_security_by_name(
    fs: FileSystem,
    name: *mut u16,
    attrs: *mut u32,
    sd: *mut c_void,
    sd_size: *mut usize,
) -> NtStatus {
    guarded(|| {
        let fs = unsafe { state(fs) };
        let path = vfs_path(name);
        let attr = match fs.bridge.block(fs.bridge.backend.cached_getattr(&path)) {
            Ok(a) => a,
            Err(e) => return map_err(&e),
        };
        if !attrs.is_null() {
            unsafe { *attrs = attr.windows_attributes() };
        }
        copy_sd(fs, sd, sd_size)
    })
}

unsafe extern "C" fn op_open(
    fs: FileSystem,
    name: *mut u16,
    options: u32,
    _access: u32,
    ctx: *mut *mut c_void,
    info: *mut FileInfo,
) -> NtStatus {
    guarded(|| {
        let fs = unsafe { state(fs) };
        let path = vfs_path(name);
        let attr = match fs.bridge.block(fs.bridge.backend.cached_getattr(&path)) {
            Ok(a) => a,
            Err(e) => return map_err(&e),
        };
        if options & FILE_DIRECTORY_FILE != 0 && !attr.is_dir() {
            return STATUS_NOT_A_DIRECTORY;
        }
        if options & FILE_NON_DIRECTORY_FILE != 0 && attr.is_dir() {
            return STATUS_FILE_IS_A_DIRECTORY;
        }
        open_handle(path, &attr, ctx, info)
    })
}

unsafe extern "C" fn op_create(
    fs: FileSystem,
    name: *mut u16,
    options: u32,
    _access: u32,
    _attrs: u32,
    _sd: *mut c_void,
    _alloc: u64,
    ctx: *mut *mut c_void,
    info: *mut FileInfo,
) -> NtStatus {
    guarded(|| {
        let fs = unsafe { state(fs) };
        if let Err(e) = fs.bridge.require_write() {
            return map_err(&e);
        }
        let path = vfs_path(name);
        let attr = if options & FILE_DIRECTORY_FILE != 0 {
            fs.bridge.block(fs.bridge.backend.cached_mkdir(&path))
        } else {
            fs.bridge
                .block(fs.bridge.backend.cached_create(&path, OpenFlags::read_write()))
        };
        match attr {
            Ok(attr) => open_handle(path, &attr, ctx, info),
            Err(e) => map_err(&e),
        }
    })
}

unsafe extern "C" fn op_overwrite(
    fs: FileSystem,
    ctx: *mut c_void,
    _attrs: u32,
    _replace: u8,
    _alloc: u64,
    info: *mut FileInfo,
) -> NtStatus {
    guarded(|| {
        let fs = unsafe { state(fs) };
        let h = unsafe { handle(ctx) };
        if let Err(e) = fs.bridge.require_write() {
            return map_err(&e);
        }
        if let Err(e) = fs
            .bridge
            .block(fs.bridge.backend.cached_truncate(&h.path, 0))
        {
            return map_err(&e);
        }
        match fs.bridge.block(fs.bridge.backend.cached_getattr(&h.path)) {
            Ok(attr) => {
                fill_info(&attr, info);
                STATUS_SUCCESS
            }
            Err(e) => map_err(&e),
        }
    })
}

unsafe extern "C" fn op_cleanup(fs: FileSystem, ctx: *mut c_void, name: *mut u16, flags: u32) {
    let _ = guarded(|| {
        if flags & FSP_CLEANUP_DELETE == 0 {
            return STATUS_SUCCESS;
        }
        let fs = unsafe { state(fs) };
        if fs.bridge.require_write().is_err() {
            return STATUS_SUCCESS;
        }
        let path = if name.is_null() {
            unsafe { handle(ctx) }.path.clone()
        } else {
            vfs_path(name)
        };
        let is_dir = fs
            .bridge
            .block(fs.bridge.backend.cached_getattr(&path))
            .map(|a| a.is_dir())
            .unwrap_or(false);
        let _ = if is_dir {
            fs.bridge.block(fs.bridge.backend.cached_rmdir(&path))
        } else {
            fs.bridge.block(fs.bridge.backend.cached_unlink(&path))
        };
        STATUS_SUCCESS
    });
}

unsafe extern "C" fn op_close(_fs: FileSystem, ctx: *mut c_void) {
    if !ctx.is_null() {
        unsafe { drop(Box::from_raw(ctx as *mut Handle)) };
    }
}

unsafe extern "C" fn op_read(
    fs: FileSystem,
    ctx: *mut c_void,
    buffer: *mut c_void,
    offset: u64,
    length: u32,
    transferred: *mut u32,
) -> NtStatus {
    guarded(|| {
        let fs = unsafe { state(fs) };
        let h = unsafe { handle(ctx) };
        let attr = match fs.bridge.block(fs.bridge.backend.cached_getattr(&h.path)) {
            Ok(a) => a,
            Err(e) => return map_err(&e),
        };
        if offset >= attr.size {
            unsafe {
                if !transferred.is_null() {
                    *transferred = 0;
                }
            }
            return STATUS_END_OF_FILE;
        }
        match fs
            .bridge
            .block(fs.bridge.backend.cached_read(&h.path, offset, length))
        {
            Ok(data) => {
                let n = data.len().min(length as usize);
                if n > 0 && !buffer.is_null() {
                    unsafe { ptr::copy_nonoverlapping(data.as_ptr(), buffer.cast(), n) };
                }
                unsafe {
                    if !transferred.is_null() {
                        *transferred = n as u32;
                    }
                }
                STATUS_SUCCESS
            }
            Err(e) => map_err(&e),
        }
    })
}

unsafe extern "C" fn op_write(
    fs: FileSystem,
    ctx: *mut c_void,
    buffer: *mut c_void,
    offset: u64,
    length: u32,
    write_eof: u8,
    constrained: u8,
    transferred: *mut u32,
    info: *mut FileInfo,
) -> NtStatus {
    guarded(|| {
        let fs = unsafe { state(fs) };
        let h = unsafe { handle(ctx) };
        if let Err(e) = fs.bridge.require_write() {
            return map_err(&e);
        }
        let mut off = offset;
        if write_eof != 0 {
            match fs.bridge.block(fs.bridge.backend.cached_getattr(&h.path)) {
                Ok(a) => off = a.size,
                Err(e) => return map_err(&e),
            }
        }
        if constrained != 0 {
            match fs.bridge.block(fs.bridge.backend.cached_getattr(&h.path)) {
                Ok(a) if off >= a.size => {
                    unsafe {
                        if !transferred.is_null() {
                            *transferred = 0;
                        }
                    }
                    fill_info(&a, info);
                    return STATUS_SUCCESS;
                }
                Ok(a) => {
                    let max = a.size.saturating_sub(off) as u32;
                    let length = length.min(max);
                    return write_bytes(fs, h, buffer, off, length, transferred, info);
                }
                Err(e) => return map_err(&e),
            }
        }
        write_bytes(fs, h, buffer, off, length, transferred, info)
    })
}

fn write_bytes(
    fs: &FsState,
    h: &Handle,
    buffer: *mut c_void,
    offset: u64,
    length: u32,
    transferred: *mut u32,
    info: *mut FileInfo,
) -> NtStatus {
    if length == 0 {
        unsafe {
            if !transferred.is_null() {
                *transferred = 0;
            }
        }
        if let Ok(attr) = fs.bridge.block(fs.bridge.backend.cached_getattr(&h.path)) {
            fill_info(&attr, info);
        }
        return STATUS_SUCCESS;
    }
    let data = unsafe { std::slice::from_raw_parts(buffer as *const u8, length as usize) };
    match fs
        .bridge
        .block(fs.bridge.backend.cached_write(&h.path, offset, data))
    {
        Ok(n) => {
            unsafe {
                if !transferred.is_null() {
                    *transferred = n;
                }
            }
            match fs.bridge.block(fs.bridge.backend.cached_getattr(&h.path)) {
                Ok(attr) => fill_info(&attr, info),
                Err(e) => return map_err(&e),
            }
            STATUS_SUCCESS
        }
        Err(e) => map_err(&e),
    }
}

unsafe extern "C" fn op_flush(fs: FileSystem, ctx: *mut c_void, info: *mut FileInfo) -> NtStatus {
    guarded(|| {
        if ctx.is_null() {
            return STATUS_SUCCESS;
        }
        let fs = unsafe { state(fs) };
        let h = unsafe { handle(ctx) };
        match fs.bridge.block(fs.bridge.backend.cached_getattr(&h.path)) {
            Ok(attr) => {
                fill_info(&attr, info);
                STATUS_SUCCESS
            }
            Err(e) => map_err(&e),
        }
    })
}

unsafe extern "C" fn op_get_file_info(fs: FileSystem, ctx: *mut c_void, info: *mut FileInfo) -> NtStatus {
    guarded(|| {
        let fs = unsafe { state(fs) };
        let h = unsafe { handle(ctx) };
        match fs.bridge.block(fs.bridge.backend.cached_getattr(&h.path)) {
            Ok(attr) => {
                fill_info(&attr, info);
                STATUS_SUCCESS
            }
            Err(e) => map_err(&e),
        }
    })
}

unsafe extern "C" fn op_set_basic_info(
    fs: FileSystem,
    ctx: *mut c_void,
    _attrs: u32,
    _ctime: u64,
    _atime: u64,
    _mtime: u64,
    _chg: u64,
    info: *mut FileInfo,
) -> NtStatus {
    unsafe { op_get_file_info(fs, ctx, info) }
}

unsafe extern "C" fn op_set_file_size(
    fs: FileSystem,
    ctx: *mut c_void,
    new_size: u64,
    set_alloc: u8,
    info: *mut FileInfo,
) -> NtStatus {
    guarded(|| {
        let fs = unsafe { state(fs) };
        let h = unsafe { handle(ctx) };
        if set_alloc == 0 {
            if let Err(e) = fs.bridge.require_write() {
                return map_err(&e);
            }
            if let Err(e) = fs
                .bridge
                .block(fs.bridge.backend.cached_truncate(&h.path, new_size))
            {
                return map_err(&e);
            }
        }
        match fs.bridge.block(fs.bridge.backend.cached_getattr(&h.path)) {
            Ok(attr) => {
                fill_info(&attr, info);
                STATUS_SUCCESS
            }
            Err(e) => map_err(&e),
        }
    })
}

unsafe extern "C" fn op_can_delete(fs: FileSystem, ctx: *mut c_void, _name: *mut u16) -> NtStatus {
    guarded(|| {
        let fs = unsafe { state(fs) };
        let h = unsafe { handle(ctx) };
        match fs.bridge.block(fs.bridge.backend.cached_getattr(&h.path)) {
            Ok(attr) if attr.is_dir() => {
                match fs.bridge.block(fs.bridge.backend.cached_readdir(&h.path)) {
                    Ok(entries) if entries.is_empty() => STATUS_SUCCESS,
                    Ok(_) => STATUS_DIRECTORY_NOT_EMPTY,
                    Err(e) => map_err(&e),
                }
            }
            Ok(_) => STATUS_SUCCESS,
            Err(e) => map_err(&e),
        }
    })
}

unsafe extern "C" fn op_rename(
    fs: FileSystem,
    ctx: *mut c_void,
    _old: *mut u16,
    new_name: *mut u16,
    replace: u8,
) -> NtStatus {
    guarded(|| {
        let fs = unsafe { state(fs) };
        let from = unsafe { handle(ctx) }.path.clone();
        if let Err(e) = fs.bridge.require_write() {
            return map_err(&e);
        }
        let to = vfs_path(new_name);
        if replace == 0 {
            if fs.bridge.block(fs.bridge.backend.cached_getattr(&to)).is_ok() {
                return STATUS_OBJECT_NAME_COLLISION;
            }
        }
        match fs
            .bridge
            .block(fs.bridge.backend.cached_rename(&from, &to))
        {
            Ok(()) => {
                unsafe {
                    (*ctx.cast::<Handle>()).path = to;
                }
                STATUS_SUCCESS
            }
            Err(e) => map_err(&e),
        }
    })
}

unsafe extern "C" fn op_get_security(
    fs: FileSystem,
    _ctx: *mut c_void,
    sd: *mut c_void,
    sd_size: *mut usize,
) -> NtStatus {
    guarded(|| {
        let fs = unsafe { state(fs) };
        copy_sd(fs, sd, sd_size)
    })
}

unsafe extern "C" fn op_read_directory(
    fs: FileSystem,
    ctx: *mut c_void,
    _pattern: *mut u16,
    marker: *mut u16,
    buffer: *mut c_void,
    length: u32,
    transferred: *mut u32,
) -> NtStatus {
    guarded(|| {
        let api = match api() {
            Ok(a) => a,
            Err(_) => return STATUS_UNEXPECTED_IO_ERROR,
        };
        let fs = unsafe { state(fs) };
        let h = unsafe { handle(ctx) };
        let marker = from_wide(marker);
        let entries = match fs.bridge.block(fs.bridge.backend.cached_readdir(&h.path)) {
            Ok(e) => e,
            Err(e) => return map_err(&e),
        };
        let parent = if h.path == "/" {
            h.path.clone()
        } else {
            path_parent(&h.path)
        };
        let parent_attr = fs
            .bridge
            .block(fs.bridge.backend.cached_getattr(&parent))
            .ok();
        let self_attr = fs
            .bridge
            .block(fs.bridge.backend.cached_getattr(&h.path))
            .ok();

        let mut names: Vec<(String, Option<VfsAttr>)> = vec![
            (".".into(), self_attr.clone()),
            ("..".into(), parent_attr),
        ];
        for e in entries {
            names.push((e.name, Some(e.attr)));
        }
        let mut skip = !marker.is_empty();
        unsafe {
            if !transferred.is_null() {
                *transferred = 0;
            }
        }
        for (name, attr) in names {
            if skip {
                if name.eq_ignore_ascii_case(&marker) {
                    skip = false;
                }
                continue;
            }
            let attr = attr.unwrap_or_else(VfsAttr::dir);
            if !add_dir(api, &name, &attr, buffer, length, transferred) {
                return STATUS_SUCCESS;
            }
        }
        unsafe {
            (api.add_dir_info)(ptr::null_mut(), buffer, length, transferred);
        }
        STATUS_SUCCESS
    })
}

fn add_dir(
    api: &Api,
    name: &str,
    attr: &VfsAttr,
    buffer: *mut c_void,
    length: u32,
    transferred: *mut u32,
) -> bool {
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = wide.len() * 2;
    let mut raw = vec![0u8; DIR_INFO_BASE + bytes];
    let size = (DIR_INFO_BASE + bytes) as u16;
    raw[0..2].copy_from_slice(&size.to_le_bytes());
    let mut info = FileInfo::default();
    fill_info(attr, &mut info as *mut FileInfo);
    unsafe {
        ptr::copy_nonoverlapping(
            (&info as *const FileInfo).cast::<u8>(),
            raw.as_mut_ptr().add(8),
            std::mem::size_of::<FileInfo>(),
        );
        ptr::copy_nonoverlapping(
            wide.as_ptr().cast::<u8>(),
            raw.as_mut_ptr().add(DIR_INFO_BASE),
            bytes,
        );
        (api.add_dir_info)(raw.as_mut_ptr(), buffer, length, transferred) != 0
    }
}

const _: () = assert!(std::mem::size_of::<FileSystemInterface>() == 512);
const _: () = assert!(std::mem::size_of::<FileInfo>() == 72);
const _: () = assert!(std::mem::size_of::<VolumeInfo>() == 88);
