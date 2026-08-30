#![cfg(windows)]

use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use cloud_filter::error::{CResult, CloudErrorKind};
use cloud_filter::filter::{info, ticket, Request, SyncFilter};
use cloud_filter::metadata::Metadata;
use cloud_filter::placeholder_file::PlaceholderFile;
use cloud_filter::root::{
    Connection, HydrationType, PopulationType, SecurityId, Session, SyncRootId, SyncRootIdBuilder,
    SyncRootInfo,
};
use cloud_filter::utility::{FileTime, WriteAt};
use windows::core::PCWSTR;
use windows::Win32::Storage::FileSystem::{
    DefineDosDeviceW, GetFileAttributesW, QueryDosDeviceW, SetVolumeLabelW, DDD_EXACT_MATCH_ON_REMOVE,
    DDD_REMOVE_DEFINITION, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN,
    INVALID_FILE_ATTRIBUTES,
};
use windows::Win32::UI::Shell::{
    SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNE_DRIVEADD, SHCNE_DRIVEREMOVED, SHCNF_FLUSHNOWAIT,
    SHCNF_IDLIST, SHCNF_PATHW,
};

use super::bridge::Bridge;
use crate::error::{AppError, Result};
use crate::security::crypto::data_dir;
use crate::vfs::types::{join_path, normalize_path, FileKind};

const TRANSFER_CHUNK: usize = 65536;
const ALIGN: u64 = 4096;

pub struct WinMount {
    _session: Connection<WinFilter>,
    sync_root_id: SyncRootId,
    letter: Option<String>,
    root: PathBuf,
}

unsafe impl Send for WinMount {}
unsafe impl Sync for WinMount {}

struct WinFilter {
    bridge: Bridge,
    root: PathBuf,
    letter: Option<String>,
}

pub fn mount(bridge: Bridge, letter: &str) -> Result<WinMount> {
    if !cloud_filter::root::is_supported().unwrap_or(false) {
        return Err(AppError::DriverMissing(
            "Windows Cloud Files API requires Windows 10 version 1709 or newer.".into(),
        ));
    }
    cleanup_stale_mounts();

    let id = bridge.backend.config().id;
    let root = data_dir()?.join("mounts").join(id.to_string());
    if root.exists() {
        let _ = fs::remove_dir_all(&root);
    }
    fs::create_dir_all(&root)?;

    let sync_root_id = SyncRootIdBuilder::new("xDrives")
        .user_security_id(SecurityId::current_user().map_err(|e| AppError::Mount(e.to_string()))?)
        .account_name(id.as_simple().to_string())
        .build();
    if sync_root_id
        .is_registered()
        .map_err(|e| AppError::Mount(e.to_string()))?
    {
        let _ = sync_root_id.unregister();
    }

    let label = if bridge.volume_label.trim().is_empty() {
        "xDrives"
    } else {
        bridge.volume_label.as_str()
    };
    let info = SyncRootInfo::default()
        .with_display_name(label)
        .with_hydration_type(HydrationType::Progressive)
        .with_population_type(PopulationType::Full)
        .with_icon(provider_icon())
        .with_version(env!("CARGO_PKG_VERSION"))
        .with_show_siblings_as_group(false)
        .with_recycle_bin_uri("https://xdrives.local/recyclebin")
        .map_err(|e| AppError::Mount(e.to_string()))?
        .with_path(&root)
        .map_err(|e| AppError::Mount(e.to_string()))?;
    sync_root_id
        .register(info)
        .map_err(|e| AppError::Mount(e.to_string()))?;
    hide_cloud_namespaces();

    let letter = parse_letter(letter);
    let filter = WinFilter {
        bridge: bridge.clone(),
        root: root.clone(),
        letter: letter.clone(),
    };
    let session = Session::new()
        .connect(&root, filter)
        .map_err(|e| AppError::Mount(e.to_string()))?;

    if let Some(ref drive) = letter {
        if let Err(err) = map_drive(drive, &root, label) {
            drop(session);
            let _ = sync_root_id.unregister();
            let _ = fs::remove_dir_all(&root);
            return Err(err);
        }
        crate::platform::remote_shell::register_mount(bridge.backend.config(), drive, &root);
    }

    Ok(WinMount {
        _session: session,
        sync_root_id,
        letter,
        root,
    })
}

impl WinMount {
    pub fn unmount(self) {
        if let Some(ref drive) = self.letter {
            crate::platform::remote_shell::unregister_mount(drive);
            unmap_drive(drive, &self.root);
            clear_drive_appearance(drive);
        }
        drop(self._session);
        let _ = self.sync_root_id.unregister();
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl WinFilter {
    fn vfs_path(&self, request: &Request) -> String {
        vfs_from_windows_path(&self.root, &request.path(), self.letter.as_deref())
    }

    fn map_err(err: AppError) -> CloudErrorKind {
        match err {
            AppError::PermissionDenied(_) => CloudErrorKind::AccessDenied,
            AppError::NotFound(_) => CloudErrorKind::Unsuccessful,
            AppError::IsADirectory(_) | AppError::NotADirectory(_) => CloudErrorKind::NotSupported,
            AppError::Timeout => CloudErrorKind::RequestTimeout,
            AppError::Unsupported(_) => CloudErrorKind::NotSupported,
            _ => CloudErrorKind::Unsuccessful,
        }
    }
}

fn guarded(f: impl FnOnce() -> CResult<()>) -> CResult<()> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(result) => result,
        Err(_) => Err(CloudErrorKind::Unsuccessful),
    }
}

impl SyncFilter for WinFilter {
    fn fetch_data(
        &self,
        request: Request,
        ticket: ticket::FetchData,
        info: info::FetchData,
    ) -> CResult<()> {
        guarded(|| {
        let path = self.vfs_path(&request);
        let range = info.required_file_range();
        let end = range.end;
        let mut position = range.start;
        while position < end {
            let mut want = (end - position).min(TRANSFER_CHUNK as u64);
            let unaligned = want % ALIGN;
            if unaligned != 0 && position + want < end {
                want -= unaligned;
            }
            if want == 0 {
                want = (end - position).min(ALIGN);
            }
            let data = self
                .bridge
                .block(self.bridge.backend.cached_read(&path, position, want as u32))
                .map_err(Self::map_err)?;
            if data.is_empty() {
                break;
            }
            ticket
                .write_at(&data, position)
                .map_err(|_| CloudErrorKind::Unsuccessful)?;
            position += data.len() as u64;
            let _ = ticket.report_progress(end, position);
        }
        Ok(())
        })
    }

    fn fetch_placeholders(
        &self,
        request: Request,
        ticket: ticket::FetchPlaceholders,
        info: info::FetchPlaceholders,
    ) -> CResult<()> {
        guarded(|| {
        let parent = self.vfs_path(&request);
        let entries = self
            .bridge
            .block(self.bridge.backend.cached_readdir(&parent))
            .map_err(Self::map_err)?;
        let pattern = info.pattern();
        let mut placeholders: Vec<PlaceholderFile> = entries
            .into_iter()
            .filter(|e| pattern_matches(&pattern, &e.name))
            .filter(|e| {
                let local = self.root.join(parent.trim_start_matches('/').replace('/', "\\"));
                let child = if parent == "/" {
                    self.root.join(&e.name)
                } else {
                    local.join(&e.name)
                };
                !child.exists()
            })
            .filter_map(|e| {
                let vfs = join_path(&parent, &e.name).ok()?;
                let meta = match e.attr.kind {
                    FileKind::Directory => Metadata::directory(),
                    _ => Metadata::file(),
                }
                .size(e.attr.size)
                .accessed(unix_time(e.attr.atime.timestamp()))
                .written(unix_time(e.attr.mtime.timestamp()))
                .created(unix_time(e.attr.crtime.timestamp()));
                Some(
                    PlaceholderFile::new(&e.name)
                        .metadata(meta)
                        .mark_in_sync()
                        .overwrite()
                        .blob(vfs.into_bytes()),
                )
            })
            .collect();
        ticket
            .pass_with_placeholder(&mut placeholders)
            .map_err(|_| CloudErrorKind::Unsuccessful)?;
        Ok(())
        })
    }

    fn delete(&self, request: Request, ticket: ticket::Delete, info: info::Delete) -> CResult<()> {
        guarded(|| {
        if self.bridge.readonly {
            return Err(CloudErrorKind::AccessDenied);
        }
        if info.is_undelete() {
            return Err(CloudErrorKind::NotSupported);
        }
        let path = self.vfs_path(&request);
        if info.is_directory() {
            self.bridge
                .block(self.bridge.backend.cached_rmdir(&path))
                .map_err(Self::map_err)?;
        } else {
            self.bridge
                .block(self.bridge.backend.cached_unlink(&path))
                .map_err(Self::map_err)?;
        }
        ticket.pass().map_err(|_| CloudErrorKind::Unsuccessful)?;
        Ok(())
        })
    }

    fn rename(&self, request: Request, ticket: ticket::Rename, info: info::Rename) -> CResult<()> {
        guarded(|| {
        if self.bridge.readonly {
            return Err(CloudErrorKind::AccessDenied);
        }
        match (info.source_in_scope(), info.target_in_scope()) {
            (true, true) => {
                let from = self.vfs_path(&request);
                let to = vfs_from_windows_path(&self.root, &info.target_path(), self.letter.as_deref());
                self.bridge
                    .block(self.bridge.backend.cached_rename(&from, &to))
                    .map_err(Self::map_err)?;
            }
            (true, false) => {}
            (false, true) => return Err(CloudErrorKind::NotSupported),
            (false, false) => return Err(CloudErrorKind::InvalidRequest),
        }
        ticket.pass().map_err(|_| CloudErrorKind::Unsuccessful)?;
        Ok(())
        })
    }

    fn dehydrate(
        &self,
        _request: Request,
        ticket: ticket::Dehydrate,
        _info: info::Dehydrate,
    ) -> CResult<()> {
        guarded(|| {
        ticket.pass().map_err(|_| CloudErrorKind::Unsuccessful)?;
        Ok(())
        })
    }

    fn closed(&self, request: Request, info: info::Closed) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if info.deleted() || self.bridge.readonly {
            return;
        }
        let local = request.path();
        if is_placeholder_dehydrated(&local) {
            return;
        }
        let vfs = self.vfs_path(&request);
        if local.is_dir() {
            let _ = self.bridge.block(self.bridge.backend.cached_mkdir(&vfs));
            return;
        }
        let Ok(mut file) = fs::File::open(&local) else {
            return;
        };
        let Ok(meta) = file.metadata() else {
            return;
        };
        if meta.len() == 0 {
            let _ = self
                .bridge
                .block(self.bridge.backend.cached_create(&vfs, Default::default()));
            return;
        }
        let _ = self
            .bridge
            .block(self.bridge.backend.cached_create(&vfs, Default::default()));
        let mut buf = vec![0u8; 1024 * 1024];
        let mut offset = 0u64;
        loop {
            let n = match file.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(_) => break,
            };
            if self
                .bridge
                .block(
                    self.bridge
                        .backend
                        .cached_write(&vfs, offset, &buf[..n]),
                )
                .is_err()
            {
                break;
            }
            offset += n as u64;
        }
        let _ = file.seek(SeekFrom::Start(0));
        }));
    }
}

fn unix_time(ts: i64) -> FileTime {
    FileTime::from_unix_time(ts).unwrap_or_default()
}

fn pattern_matches(pattern: &str, name: &str) -> bool {
    let p = pattern.trim();
    p.is_empty() || p == "*" || p.eq_ignore_ascii_case(name)
}

pub fn local_to_vfs(root: &Path, local: &Path) -> String {
    vfs_from_windows_path(root, local, None)
}

fn path_components(s: &str) -> Vec<String> {
    let s = s.replace('/', "\\");
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    s.split('\\')
        .filter(|part| {
            !part.is_empty()
                && *part != "?"
                && !(part.len() == 2 && part.as_bytes()[1] == b':')
        })
        .map(str::to_string)
        .collect()
}

fn vfs_from_windows_path(root: &Path, local: &Path, letter: Option<&str>) -> String {
    let local_c = path_components(&local.to_string_lossy());
    let mut prefixes = vec![path_components(&root.to_string_lossy())];
    if let Ok(canon) = root.canonicalize() {
        prefixes.push(path_components(&canon.to_string_lossy()));
    }
    if let Some(letter) = letter {
        prefixes.push(path_components(letter));
    }
    for prefix in prefixes {
        if prefix.len() > local_c.len() {
            continue;
        }
        let matches = local_c
            .iter()
            .zip(prefix.iter())
            .all(|(a, b)| a.eq_ignore_ascii_case(b));
        if !matches {
            continue;
        }
        let rest = &local_c[prefix.len()..];
        if rest.is_empty() {
            return "/".into();
        }
        return normalize_path(&format!("/{}", rest.join("/")));
    }
    "/".into()
}

pub(crate) fn parse_letter(letter: &str) -> Option<String> {
    let ch = letter.chars().next()?.to_ascii_uppercase();
    if ('A'..='Z').contains(&ch) {
        Some(format!("{ch}:"))
    } else {
        None
    }
}

pub(crate) fn release_letter(letter: &str) {
    let Some(target) = dos_device_target(letter) else {
        return;
    };
    let low = target.to_ascii_lowercase();
    if low.contains("xdrives") || low.contains("sftpdrives") {
        unmap_letter(letter);
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    Path::new(s)
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn map_drive(letter: &str, root: &Path, label: &str) -> Result<()> {
    let target = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let device = to_wide(letter);
    let path = to_wide(&target.to_string_lossy());
    unsafe {
        DefineDosDeviceW(Default::default(), PCWSTR(device.as_ptr()), PCWSTR(path.as_ptr()))
            .map_err(|e| AppError::Mount(format!("drive letter {letter}: {e}")))?;
    }
    set_drive_appearance(letter, label);
    notify_shell(letter, true);
    Ok(())
}

fn unmap_drive(letter: &str, root: &Path) {
    let target = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let device = to_wide(letter);
    let path = to_wide(&target.to_string_lossy());
    unsafe {
        let _ = DefineDosDeviceW(
            DDD_REMOVE_DEFINITION | DDD_EXACT_MATCH_ON_REMOVE,
            PCWSTR(device.as_ptr()),
            PCWSTR(path.as_ptr()),
        );
    }
    notify_shell(letter, false);
}

pub(crate) fn notify_shell(letter: &str, added: bool) {
    let wide = to_wide(&format!("{letter}\\"));
    let event = if added {
        SHCNE_DRIVEADD
    } else {
        SHCNE_DRIVEREMOVED
    };
    unsafe {
        SHChangeNotify(event, SHCNF_PATHW, Some(wide.as_ptr().cast()), None);
        SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST | SHCNF_FLUSHNOWAIT, None, None);
    }
}

pub fn cleanup_stale_mounts() {
    if let Ok(roots) = cloud_filter::root::active_roots() {
        for info in roots {
            let path = info.path();
            let id = info.id();
            let id_text = id.to_os_string().to_string_lossy().to_string();
            let legacy = id_text.starts_with("SFTPDrives!")
                || path.to_string_lossy().contains("SFTPDrives");
            if !legacy {
                continue;
            }
            unmap_letters_pointing_at(&path);
            let _ = id.unregister();
            let _ = fs::remove_dir_all(&path);
        }
    }
    unmap_legacy_letters();
    if let Some(old) = directories::ProjectDirs::from("dev", "SFTPDrives", "SFTPDrives") {
        let mounts = old.data_dir().join("mounts");
        if mounts.exists() {
            if let Ok(rd) = fs::read_dir(&mounts) {
                for entry in rd.flatten() {
                    unmap_letters_pointing_at(&entry.path());
                    let _ = fs::remove_dir_all(entry.path());
                }
            }
            let _ = fs::remove_dir_all(&mounts);
        }
    }
    hide_cloud_namespaces();
}

fn hide_cloud_namespaces() {
    const NS: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\Desktop\NameSpace";
    let out = std::process::Command::new("reg").args(["query", NS]).output();
    let Ok(out) = out else {
        return;
    };
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        let line = line.trim();
        let Some(guid) = line.rsplit('\\').next() else {
            continue;
        };
        if !guid.starts_with('{') || !guid.ends_with('}') {
            continue;
        }
        if !is_our_namespace(guid) {
            continue;
        }
        unpin_namespace(guid);
    }
    unsafe {
        SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST | SHCNF_FLUSHNOWAIT, None, None);
    }
}

fn is_our_namespace(guid: &str) -> bool {
    let ns = reg_data(
        &format!(
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\Desktop\NameSpace\{guid}"
        ),
        None,
    );
    let clsid = reg_data(&format!(r"HKCU\Software\Classes\CLSID\{guid}"), None);
    let target = reg_data(
        &format!(r"HKCU\Software\Classes\CLSID\{guid}\Instance\InitPropertyBag"),
        Some("TargetFolderPath"),
    );
    let blob = format!("{ns} {clsid} {target}").to_ascii_lowercase();
    blob.contains("xdrives") || blob.contains("sftpdrives")
}

fn unpin_namespace(guid: &str) {
    let clsid = format!(r"HKCU\Software\Classes\CLSID\{guid}");
    let _ = std::process::Command::new("reg")
        .args([
            "add",
            &clsid,
            "/v",
            "System.IsPinnedToNameSpaceTree",
            "/t",
            "REG_DWORD",
            "/d",
            "0",
            "/f",
        ])
        .status();
    for hide in [
        r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\HideDesktopIcons\NewStartPanel",
        r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\HideDesktopIcons\ClassicStartMenu",
    ] {
        let _ = std::process::Command::new("reg")
            .args(["add", hide, "/v", guid, "/t", "REG_DWORD", "/d", "1", "/f"])
            .status();
    }
    let _ = std::process::Command::new("reg")
        .args([
            "delete",
            &format!(
                r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\Desktop\NameSpace\{guid}"
            ),
            "/f",
        ])
        .status();
}

fn reg_data(key: &str, value: Option<&str>) -> String {
    let mut cmd = std::process::Command::new("reg");
    cmd.arg("query").arg(key);
    match value {
        Some(v) => {
            cmd.args(["/v", v]);
        }
        None => {
            cmd.arg("/ve");
        }
    }
    let Ok(out) = cmd.output() else {
        return String::new();
    };
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        for tag in ["REG_SZ", "REG_EXPAND_SZ", "REG_DWORD"] {
            if let Some(rest) = line.splitn(2, tag).nth(1) {
                return rest.trim().to_string();
            }
        }
    }
    String::new()
}

fn provider_icon() -> String {
    if let Ok(dir) = data_dir() {
        let ico = dir.join("xdrives.ico");
        if !ico.exists() {
            let _ = fs::write(&ico, include_bytes!("../../icons/icon.ico"));
        }
        if ico.exists() {
            return format!("{},0", ico.display());
        }
    }
    std::env::current_exe()
        .ok()
        .map(|p| format!("{},0", p.display()))
        .unwrap_or_else(|| r"%SystemRoot%\system32\imageres.dll,15".into())
}

pub(crate) fn set_drive_appearance(letter: &str, label: &str) {
    let key = letter.trim_end_matches(':');
    let icon = provider_icon();
    let root = format!("{letter}\\");
    let root_w = to_wide(&root);
    let label_w = to_wide(label);
    unsafe {
        let _ = SetVolumeLabelW(PCWSTR(root_w.as_ptr()), PCWSTR(label_w.as_ptr()));
    }
    let _ = std::process::Command::new("reg")
        .args([
            "add",
            &format!(
                r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\DriveIcons\{key}\DefaultIcon"
            ),
            "/ve",
            "/d",
            &icon,
            "/f",
        ])
        .status();
    let _ = std::process::Command::new("reg")
        .args([
            "add",
            &format!(
                r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\DriveIcons\{key}\DefaultLabel"
            ),
            "/ve",
            "/d",
            label,
            "/f",
        ])
        .status();
}

pub(crate) fn clear_drive_appearance(letter: &str) {
    let key = letter.trim_end_matches(':');
    let _ = std::process::Command::new("reg")
        .args([
            "delete",
            &format!(r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\DriveIcons\{key}"),
            "/f",
        ])
        .status();
}

fn unmap_letter(letter: &str) {
    let device = to_wide(letter);
    unsafe {
        let _ = DefineDosDeviceW(DDD_REMOVE_DEFINITION, PCWSTR(device.as_ptr()), PCWSTR::null());
    }
    clear_drive_appearance(letter);
    notify_shell(letter, false);
}

fn dos_device_target(letter: &str) -> Option<String> {
    let device = to_wide(letter);
    let mut buf = vec![0u16; 2048];
    let n = unsafe { QueryDosDeviceW(PCWSTR(device.as_ptr()), Some(&mut buf)) };
    if n == 0 {
        return None;
    }
    let text = String::from_utf16_lossy(&buf[..n as usize]);
    let cleaned = text.trim_end_matches('\0').replace('\0', " ");
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

fn unmap_letters_pointing_at(root: &Path) {
    let needle = root.to_string_lossy().replace('/', "\\").to_ascii_lowercase();
    if needle.is_empty() {
        return;
    }
    for ch in 'A'..='Z' {
        let letter = format!("{ch}:");
        let Some(target) = dos_device_target(&letter) else {
            continue;
        };
        if target.to_ascii_lowercase().contains(&needle)
            || target.to_ascii_lowercase().contains("sftpdrives")
        {
            unmap_drive(&letter, root);
            unmap_letter(&letter);
        }
    }
}

fn unmap_legacy_letters() {
    for ch in 'A'..='Z' {
        let letter = format!("{ch}:");
        let Some(target) = dos_device_target(&letter) else {
            continue;
        };
        if target.to_ascii_lowercase().contains("sftpdrives") {
            unmap_letter(&letter);
        }
    }
}

fn is_placeholder_dehydrated(path: &Path) -> bool {
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let attrs = unsafe { GetFileAttributesW(PCWSTR(wide.as_ptr())) };
    if attrs == INVALID_FILE_ATTRIBUTES {
        return true;
    }
    (attrs & FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.0) != 0
        || (attrs & FILE_ATTRIBUTE_RECALL_ON_OPEN.0) != 0
}

#[cfg(test)]
mod tests {
    use super::local_to_vfs;
    use std::path::Path;

    #[test]
    fn maps_local_path_to_vfs() {
        let root = Path::new(r"C:\data\mounts\abc");
        assert_eq!(local_to_vfs(root, root), "/");
        assert_eq!(
            local_to_vfs(root, Path::new(r"C:\data\mounts\abc\docs\a.txt")),
            "/docs/a.txt"
        );
        assert_eq!(
            local_to_vfs(root, Path::new(r"\data\mounts\abc\docs\a.txt")),
            "/docs/a.txt"
        );
        assert_eq!(
            super::vfs_from_windows_path(root, Path::new(r"Z:\root\AniWorld.pl"), Some("Z:")),
            "/root/AniWorld.pl"
        );
        assert_eq!(
            super::vfs_from_windows_path(root, Path::new(r"Z:"), Some("Z:")),
            "/"
        );
    }
}
