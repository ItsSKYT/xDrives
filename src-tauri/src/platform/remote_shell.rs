use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::Result;
use crate::models::{ConnectionConfig, Protocol};
use crate::security::crypto::data_dir;
use crate::vfs::types::join_remote;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShellMap {
    pub id: Uuid,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub remote_path: String,
    pub mount_point: String,
    pub root: String,
}

fn hook_dir() -> Result<PathBuf> {
    let dir = data_dir()?.join("shell-hook");
    fs::create_dir_all(dir.join("maps"))?;
    Ok(dir)
}

fn map_path(letter: char) -> Result<PathBuf> {
    Ok(hook_dir()?.join("maps").join(format!("{letter}.json")))
}

fn letter_of(mount_point: &str) -> Option<char> {
    let ch = mount_point.chars().next()?;
    ch.is_ascii_alphabetic().then(|| ch.to_ascii_uppercase())
}

pub fn install_hooks() {
    #[cfg(windows)]
    windows_impl::install_hooks();
}

pub fn spawn_ssh_id(id: Uuid) -> Result<()> {
    let exe = std::env::current_exe()?;
    let mut cmd = std::process::Command::new(&exe);
    cmd.arg("--ssh-id").arg(id.to_string());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_CONSOLE: u32 = 0x00000010;
        cmd.creation_flags(CREATE_NEW_CONSOLE);
    }
    cmd.spawn()?;
    Ok(())
}

pub fn spawn_ssh_here(local: &str) -> Result<()> {
    let exe = std::env::current_exe()?;
    let mut cmd = std::process::Command::new(&exe);
    cmd.arg("--ssh-here").arg(local);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_CONSOLE: u32 = 0x00000010;
        cmd.creation_flags(CREATE_NEW_CONSOLE);
    }
    cmd.spawn()?;
    Ok(())
}

pub fn register_mount(cfg: &ConnectionConfig, letter: &str, root: &Path) {
    if cfg.protocol != Protocol::Sftp {
        return;
    }
    let Some(ch) = letter_of(letter) else {
        return;
    };
    let map = ShellMap {
        id: cfg.id,
        name: cfg.name.clone(),
        host: cfg.host.clone().unwrap_or_default(),
        port: cfg.port.unwrap_or(22),
        username: cfg.username.clone().unwrap_or_default(),
        remote_path: cfg.remote_path.clone(),
        mount_point: format!("{ch}:"),
        root: root.to_string_lossy().into_owned(),
    };
    if let Ok(path) = map_path(ch) {
        if let Ok(json) = serde_json::to_vec_pretty(&map) {
            let _ = fs::write(path, json);
        }
    }
    #[cfg(windows)]
    windows_impl::write_exe_path();
    #[cfg(windows)]
    windows_impl::sync_explorer_verbs();
}

pub fn unregister_mount(letter: &str) {
    if let Some(ch) = letter_of(letter) {
        if let Ok(path) = map_path(ch) {
            let _ = fs::remove_file(path);
        }
    }
    #[cfg(windows)]
    windows_impl::sync_explorer_verbs();
}

pub fn run_ssh_id(id: &str) -> i32 {
    #[cfg(windows)]
    {
        windows_impl::run_ssh_id(id)
    }
    #[cfg(not(windows))]
    {
        let _ = id;
        2
    }
}

pub fn run_ssh_here(cli_path: Option<&str>) -> i32 {
    #[cfg(windows)]
    {
        windows_impl::run_ssh_here(cli_path)
    }
    #[cfg(not(windows))]
    {
        let _ = cli_path;
        2
    }
}

pub fn map_local_to_remote(map: &ShellMap, local: &str) -> String {
    let local_n = normalize_windows_path(local);
    let prefixes = [
        normalize_windows_path(&map.mount_point),
        normalize_windows_path(&format!("{}:", map.mount_point.trim_end_matches(['\\', ':']))),
        normalize_windows_path(&map.root),
    ];
    let rel = prefixes
        .iter()
        .find_map(|prefix| strip_prefix_ci(&local_n, prefix))
        .unwrap_or("");
    join_remote(&map.remote_path, rel)
}

fn normalize_windows_path(s: &str) -> String {
    let s = s.trim().trim_matches('"').trim();
    let s = s
        .strip_prefix(r"\\?\")
        .or_else(|| s.strip_prefix(r"//?/"))
        .unwrap_or(s);
    s.replace('/', "\\")
        .trim_end_matches('\\')
        .to_string()
}

fn strip_prefix_ci<'a>(value: &'a str, prefix: &str) -> Option<&'a str> {
    let v = value.as_bytes();
    let p = prefix.as_bytes();
    if v.len() < p.len() {
        return None;
    }
    if !v[..p.len()].eq_ignore_ascii_case(p) {
        return None;
    }
    let rest = &value[p.len()..];
    Some(rest.trim_start_matches(['\\', '/']))
}

fn load_maps() -> Vec<ShellMap> {
    let Ok(dir) = hook_dir() else {
        return Vec::new();
    };
    let maps = dir.join("maps");
    let Ok(rd) = fs::read_dir(maps) else {
        return Vec::new();
    };
    rd.flatten()
        .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("json"))
        .filter_map(|e| fs::read(e.path()).ok())
        .filter_map(|b| serde_json::from_slice(&b).ok())
        .collect()
}

fn paths_from_cmdline(cmd: &str) -> Vec<String> {
    let mut out = Vec::new();
    let lower = cmd.to_ascii_lowercase();
    for key in ["pushd ", "cd /d ", "cd /d", "set-location "] {
        if let Some(idx) = lower.find(key) {
            let rest = cmd[idx + key.len()..].trim_start();
            let rest = rest.trim_start_matches("-literalpath ").trim_start();
            out.push(unquote_token(rest));
        }
    }
    for (i, ch) in cmd.char_indices() {
        if ch.is_ascii_alphabetic() {
            let bytes = cmd.as_bytes();
            if i + 1 < bytes.len() && bytes[i + 1] == b':' {
                let slice = &cmd[i..];
                let end = slice
                    .find(|c: char| c == '"' || c == '\'' || c.is_ascii_whitespace())
                    .unwrap_or(slice.len());
                let token = &slice[..end];
                if token.len() >= 2 {
                    out.push(token.to_string());
                }
            }
        }
    }
    out
}

fn unquote_token(s: &str) -> String {
    let s = s.trim();
    if let Some(stripped) = s.strip_prefix('"') {
        stripped.split('"').next().unwrap_or(stripped).to_string()
    } else if let Some(stripped) = s.strip_prefix('\'') {
        stripped.split('\'').next().unwrap_or(stripped).to_string()
    } else {
        s.split_whitespace().next().unwrap_or(s).to_string()
    }
}

fn find_map(local: &str) -> Option<ShellMap> {
    let maps = load_maps();
    let local_n = normalize_windows_path(local);
    maps.into_iter().find(|m| {
        let drive = normalize_windows_path(&format!(
            "{}:",
            letter_of(&m.mount_point).unwrap_or('?')
        ));
        let root = normalize_windows_path(&m.root);
        strip_prefix_ci(&local_n, &drive).is_some() || strip_prefix_ci(&local_n, &root).is_some()
    })
}

#[cfg(windows)]
mod windows_impl {
    use super::*;
    use std::process::Command;

    const PS_BEGIN: &str = "# BEGIN xDrives remote shell";
    const PS_END: &str = "# END xDrives remote shell";
    const VERB: &str = "xdrives.ssh";

    pub fn write_exe_path() {
        let Ok(dir) = hook_dir() else {
            return;
        };
        if let Ok(exe) = std::env::current_exe() {
            let _ = fs::write(dir.join("exe.path"), exe.to_string_lossy().as_bytes());
        }
    }

    pub fn install_hooks() {
        let Ok(dir) = hook_dir() else {
            return;
        };
        write_exe_path();
        uninstall_cmd_autorun();
        let hook_ps1 = dir.join("hook.ps1");
        let _ = fs::write(&hook_ps1, ps_hook_script(&dir));
        install_powershell_profile(&hook_ps1);
        sync_explorer_verbs();
        register_win11_context_menu();
    }

    fn uninstall_cmd_autorun() {
        let current = query_autorun();
        if current.is_empty() {
            return;
        }
        let lower = current.to_ascii_lowercase();
        if !lower.contains("shell-hook") && !lower.contains("xdrives-cmd-hook") && !lower.contains("hook.cmd")
        {
            return;
        }
        let _ = Command::new("reg")
            .args([
                "delete",
                r"HKCU\Software\Microsoft\Command Processor",
                "/v",
                "AutoRun",
                "/f",
            ])
            .status();
    }

    fn ps_hook_script(dir: &Path) -> String {
        let exe_path = dir.join("exe.path");
        format!(
            "function ssh-here {{\n  $exeFile = '{exe}'\n  if (-not (Test-Path -LiteralPath $exeFile)) {{ Write-Error 'xDrives nie jest uruchomiony.'; return }}\n  $exe = (Get-Content -LiteralPath $exeFile -TotalCount 1).Trim()\n  if (-not (Test-Path -LiteralPath $exe)) {{ Write-Error 'Nie znaleziono xdrives.exe'; return }}\n  & $exe --ssh-here (Get-Location).ProviderPath\n}}\n",
            exe = exe_path.display().to_string().replace('\'', "''")
        )
    }

    fn query_autorun() -> String {
        let out = Command::new("reg")
            .args([
                "query",
                r"HKCU\Software\Microsoft\Command Processor",
                "/v",
                "AutoRun",
            ])
            .output();
        let Ok(out) = out else {
            return String::new();
        };
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            if let Some(rest) = line.split("REG_SZ").nth(1) {
                return rest.trim().to_string();
            }
            if let Some(rest) = line.split("REG_EXPAND_SZ").nth(1) {
                return rest.trim().to_string();
            }
        }
        String::new()
    }

    fn install_powershell_profile(hook: &Path) {
        let snippet = format!(
            "\r\n{PS_BEGIN}\r\nif (Test-Path -LiteralPath '{path}') {{ . '{path}' }}\r\n{PS_END}\r\n",
            path = hook.display().to_string().replace('\'', "''")
        );
        let docs = directories::UserDirs::new()
            .and_then(|u| u.document_dir().map(|p| p.to_path_buf()));
        let Some(docs) = docs else {
            return;
        };
        for rel in [
            "WindowsPowerShell/Microsoft.PowerShell_profile.ps1",
            "PowerShell/Microsoft.PowerShell_profile.ps1",
        ] {
            let path = docs.join(rel);
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let existing = fs::read_to_string(&path).unwrap_or_default();
            let next = replace_ps_block(&existing, &snippet);
            let _ = fs::write(&path, next);
        }
    }

    fn replace_ps_block(existing: &str, snippet: &str) -> String {
        if let Some(start) = existing.find(PS_BEGIN) {
            if let Some(rel) = existing[start..].find(PS_END) {
                let end = start + rel + PS_END.len();
                let mut next = String::new();
                next.push_str(&existing[..start]);
                next.push_str(snippet.trim_start());
                next.push_str(&existing[end..]);
                return next;
            }
        }
        let mut next = existing.to_string();
        if !next.is_empty() && !next.ends_with(['\n', '\r']) {
            next.push('\n');
        }
        next.push_str(snippet);
        next
    }

    pub fn sync_explorer_verbs() {
        let maps = load_maps();
        let letters: Vec<char> = maps.iter().filter_map(|m| letter_of(&m.mount_point)).collect();
        if letters.is_empty() {
            remove_explorer_verbs();
            return;
        }
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let applies = letters
            .iter()
            .map(|l| format!("System.ItemPathDisplay:~<\"{l}:\\\""))
            .collect::<Vec<_>>()
            .join(" OR ");
        let command = format!(
            "cmd.exe /d /c start \"xDrives SSH\" /D \"%V\" \"{}\" --ssh-here \"%V\"",
            exe.display()
        );
        let clsid = format!("{{{SPARSE_CLSID}}}");
        for class in [
            r"HKCU\Software\Classes\Directory\shell",
            r"HKCU\Software\Classes\Directory\Background\shell",
        ] {
            let key = format!("{class}\\{VERB}");
            let _ = Command::new("reg")
                .args(["add", &key, "/ve", "/d", "xDrives SSH", "/f"])
                .status();
            let _ = Command::new("reg")
                .args(["add", &key, "/v", "Icon", "/d", &exe.display().to_string(), "/f"])
                .status();
            let _ = Command::new("reg")
                .args(["add", &key, "/v", "AppliesTo", "/d", &applies, "/f"])
                .status();
            let _ = Command::new("reg")
                .args(["add", &format!("{key}\\command"), "/ve", "/d", &command, "/f"])
                .status();
        }
        let drive = format!(r"HKCU\Software\Classes\Drive\shell\{VERB}");
        let _ = Command::new("reg")
            .args(["add", &drive, "/ve", "/d", "xDrives SSH", "/f"])
            .status();
        let _ = Command::new("reg")
            .args(["add", &drive, "/v", "Icon", "/d", &exe.display().to_string(), "/f"])
            .status();
        let _ = Command::new("reg")
            .args(["add", &drive, "/v", "AppliesTo", "/d", &applies, "/f"])
            .status();
        let _ = Command::new("reg")
            .args(["add", &drive, "/v", "ExplorerCommandHandler", "/d", &clsid, "/f"])
            .status();
        let _ = Command::new("reg")
            .args(["add", &format!("{drive}\\command"), "/ve", "/d", &command, "/f"])
            .status();
    }

    fn remove_explorer_verbs() {
        for class in [
            r"HKCU\Software\Classes\Directory\shell",
            r"HKCU\Software\Classes\Directory\Background\shell",
            r"HKCU\Software\Classes\Drive\shell",
        ] {
            let _ = Command::new("reg")
                .args(["delete", &format!("{class}\\{VERB}"), "/f"])
                .status();
        }
    }

    const SPARSE_CLSID: &str = "A91F3C8F-5E7B-4D12-9C6A-E1B4F0A82D73";
    const SPARSE_NAME: &str = "dev.xdrives.app.shell";

    fn register_win11_context_menu() {
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let Some(exe_dir) = exe.parent() else {
            return;
        };
        let dll = exe_dir.join("xdrives_explorer.dll");
        if !dll.exists() {
            return;
        }
        let Ok(data) = crate::security::crypto::data_dir() else {
            return;
        };
        let pkg = data.join("sparse-pkg");
        let assets = pkg.join("Assets");
        let _ = fs::create_dir_all(&assets);
        let logo = [
            exe_dir.join("icons").join("128x128.png"),
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("icons")
                .join("128x128.png"),
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("icons")
                .join("StoreLogo.png"),
        ]
        .into_iter()
        .find(|p| p.exists());
        if let Some(logo) = logo {
            let exe_assets = exe_dir.join("Assets");
            let _ = fs::create_dir_all(&exe_assets);
            for name in [
                "StoreLogo.png",
                "Square150x150Logo.png",
                "Square44x44Logo.png",
                "SplashScreen.png",
            ] {
                let _ = fs::copy(&logo, assets.join(name));
                let _ = fs::copy(&logo, exe_assets.join(name));
            }
        }
        let manifest = pkg.join("AppxManifest.xml");
        let xml = format!(
            r#"<?xml version="1.0" encoding="utf-8"?>
<Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10"
  xmlns:uap="http://schemas.microsoft.com/appx/manifest/uap/windows10"
  xmlns:uap10="http://schemas.microsoft.com/appx/manifest/uap/windows10/10"
  xmlns:rescap="http://schemas.microsoft.com/appx/manifest/foundation/windows10/restrictedcapabilities"
  xmlns:desktop4="http://schemas.microsoft.com/appx/manifest/desktop/windows10/4"
  xmlns:desktop5="http://schemas.microsoft.com/appx/manifest/desktop/windows10/5"
  xmlns:com="http://schemas.microsoft.com/appx/manifest/com/windows10"
  IgnorableNamespaces="uap uap10 rescap desktop4 desktop5 com">
  <Identity Name="{name}" ProcessorArchitecture="x64" Publisher="CN=xDrives" Version="1.0.1.0" />
  <Properties>
    <DisplayName>xDrives</DisplayName>
    <PublisherDisplayName>xDrives</PublisherDisplayName>
    <Logo>Assets\StoreLogo.png</Logo>
    <uap10:AllowExternalContent>true</uap10:AllowExternalContent>
  </Properties>
  <Resources>
    <Resource Language="en-us" />
  </Resources>
  <Dependencies>
    <TargetDeviceFamily Name="Windows.Desktop" MinVersion="10.0.19041.0" MaxVersionTested="10.0.26100.0" />
  </Dependencies>
  <Capabilities>
    <rescap:Capability Name="runFullTrust" />
    <rescap:Capability Name="unvirtualizedResources" />
  </Capabilities>
  <Applications>
    <Application Id="xdrives" Executable="xdrives.exe" uap10:TrustLevel="mediumIL" uap10:RuntimeBehavior="win32App">
      <uap:VisualElements AppListEntry="none" DisplayName="xDrives" Description="xDrives SSH" BackgroundColor="transparent" Square150x150Logo="Assets\Square150x150Logo.png" Square44x44Logo="Assets\Square44x44Logo.png">
        <uap:DefaultTile />
        <uap:SplashScreen Image="Assets\SplashScreen.png" />
      </uap:VisualElements>
      <Extensions>
        <com:Extension Category="windows.comServer">
          <com:ComServer>
            <com:SurrogateServer DisplayName="xDrives SSH">
              <com:Class Id="{clsid}" Path="xdrives_explorer.dll" ThreadingModel="STA" />
            </com:SurrogateServer>
          </com:ComServer>
        </com:Extension>
        <desktop4:Extension Category="windows.fileExplorerContextMenus">
          <desktop4:FileExplorerContextMenus>
            <desktop5:ItemType Type="Directory">
              <desktop5:Verb Id="XDrivesSsh" Clsid="{clsid}" />
            </desktop5:ItemType>
            <desktop5:ItemType Type="Directory\Background">
              <desktop5:Verb Id="XDrivesSshBg" Clsid="{clsid}" />
            </desktop5:ItemType>
          </desktop4:FileExplorerContextMenus>
        </desktop4:Extension>
      </Extensions>
    </Application>
  </Applications>
</Package>
"#,
            name = SPARSE_NAME,
            clsid = SPARSE_CLSID
        );
        let _ = fs::write(&manifest, xml);
        let script = data.join("register-shell.ps1");
        let log = data.join("register-shell.log");
        let ps = format!(
            r#"$ErrorActionPreference = 'Stop'
$log = {log}
function W([string]$m) {{ Add-Content -LiteralPath $log -Value $m }}
W "$(Get-Date -Format o) start"
$exeDir = {exe_dir}
$manifest = {manifest}
$assetsSrc = Join-Path {pkg} 'Assets'
$assetsDst = Join-Path $exeDir 'Assets'
New-Item -ItemType Directory -Force -Path $assetsDst | Out-Null
if (Test-Path -LiteralPath $assetsSrc) {{ Copy-Item -Path (Join-Path $assetsSrc '*') -Destination $assetsDst -Force }}
try {{
  Add-AppxPackage -Register $manifest -ExternalLocation $exeDir
  W 'register ok'
}} catch {{
  W "register failed: $_"
}}
Get-AppxPackage -Name {name} -ErrorAction SilentlyContinue | ForEach-Object {{ W ("pkg=" + $_.PackageFullName + " status=" + $_.Status) }}
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class XdShellNotify {{
  [DllImport("shell32.dll")] public static extern void SHChangeNotify(int wEventId, uint uFlags, IntPtr dwItem1, IntPtr dwItem2);
}}
'@
[XdShellNotify]::SHChangeNotify(0x8000000, 0, [IntPtr]::Zero, [IntPtr]::Zero)
W 'done'
"#,
            log = ps_quote(&log),
            exe_dir = ps_quote(exe_dir),
            pkg = ps_quote(&pkg),
            manifest = ps_quote(&manifest),
            name = ps_quote(Path::new(SPARSE_NAME)),
        );
        let _ = fs::write(&script, ps);
        let _ = Command::new("powershell")
            .args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
            ])
            .arg(&script)
            .status();
    }

    fn ps_quote(path: &Path) -> String {
        format!("'{}'", path.display().to_string().replace('\'', "''"))
    }

    fn ssh_path_from_raw_command_line() -> Option<String> {
        use windows::Win32::System::Environment::GetCommandLineW;
        let raw = unsafe { GetCommandLineW().to_string().ok()? };
        let marker = "--ssh-here";
        let idx = raw.find(marker)?;
        let mut rest = raw[idx + marker.len()..].trim();
        if rest.starts_with('"') {
            rest = &rest[1..];
            if let Some(end) = rest.find('"') {
                rest = &rest[..end];
            }
        } else {
            rest = rest.split_whitespace().next().unwrap_or("");
        }
        let rest = rest.trim().trim_end_matches('\\');
        if rest.is_empty() {
            None
        } else {
            Some(rest.to_string())
        }
    }

    fn start_ssh_session(cfg: &crate::models::ConnectionConfig, remote: &str) -> i32 {
        if cfg.protocol != Protocol::Sftp {
            return 2;
        }
        let secrets = crate::security::load_secrets(cfg.id).unwrap_or_default();
        let rt = match tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(err) => {
                crate::platform::ssh_console::write_error(&err.to_string());
                return 1;
            }
        };
        let started = std::time::Instant::now();
        match rt.block_on(crate::platform::ssh_console::run_session(cfg, &secrets, remote)) {
            Ok(()) => {
                if started.elapsed() < std::time::Duration::from_secs(2) {
                    crate::platform::ssh_console::write_error(
                        "Sesja SSH zamknęła się od razu. Serwer może zezwalać tylko na SFTP, bez powłoki.",
                    );
                    1
                } else {
                    0
                }
            }
            Err(err) => {
                crate::platform::ssh_console::write_error(&err.to_string());
                1
            }
        }
    }

    pub fn run_ssh_id(id: &str) -> i32 {
        write_exe_path();
        let Ok(uuid) = Uuid::parse_str(id.trim()) else {
            crate::platform::ssh_console::write_error("nieprawidłowe połączenie");
            return 1;
        };
        let cfg = match crate::security::ConfigStore::load() {
            Ok(store) => store.connection(uuid),
            Err(_) => None,
        };
        let Some(cfg) = cfg else {
            crate::platform::ssh_console::write_error("nie znaleziono połączenia SFTP");
            return 1;
        };
        start_ssh_session(&cfg, &cfg.remote_path)
    }

    pub fn run_ssh_here(cli_path: Option<&str>) -> i32 {
        write_exe_path();
        let mut candidates: Vec<String> = Vec::new();
        if let Some(p) = cli_path.filter(|s| !s.is_empty()) {
            candidates.push(normalize_windows_path(p));
        }
        if let Ok(cwd) = std::env::current_dir() {
            candidates.push(cwd.to_string_lossy().into_owned());
        }
        if let Some(raw) = ssh_path_from_raw_command_line() {
            candidates.insert(0, raw);
        }
        if let Ok(cmd) = std::env::var("CMDCMDLINE") {
            candidates.extend(paths_from_cmdline(&cmd));
        }
        if let Ok(cmd) = std::env::var("XDRIVES_CMDLINE") {
            candidates.extend(paths_from_cmdline(&cmd));
        }
        let Some((map, local)) = candidates.into_iter().find_map(|local| {
            find_map(&local).map(|map| (map, local))
        }) else {
            crate::platform::ssh_console::write_error(
                "To nie jest zamontowany dysk SFTP xDrives.",
            );
            return 2;
        };
        let remote = map_local_to_remote(&map, &local);
        let cfg = match crate::security::ConfigStore::load() {
            Ok(store) => store.connection(map.id),
            Err(_) => None,
        };
        let Some(cfg) = cfg else {
            crate::platform::ssh_console::write_error("nie znaleziono połączenia SFTP");
            return 1;
        };
        start_ssh_session(&cfg, &remote)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> ShellMap {
        ShellMap {
            id: Uuid::nil(),
            name: "SFTP".into(),
            host: "example.com".into(),
            port: 22,
            username: "seb".into(),
            remote_path: "/home/seb".into(),
            mount_point: "Z:".into(),
            root: r"C:\Users\seb\AppData\Roaming\xDrives\xDrives\data\mounts\abc".into(),
        }
    }

    #[test]
    fn drive_letter_maps_to_remote() {
        let m = sample();
        assert_eq!(map_local_to_remote(&m, r"Z:\"), "/home/seb");
        assert_eq!(map_local_to_remote(&m, r"Z:\var\www"), "/home/seb/var/www");
        assert_eq!(map_local_to_remote(&m, r"Z:/var/www"), "/home/seb/var/www");
        assert_eq!(map_local_to_remote(&m, r"Z:"), "/home/seb");
    }

    #[test]
    fn sync_root_path_maps_to_remote() {
        let m = sample();
        assert_eq!(
            map_local_to_remote(
                &m,
                r"C:\Users\seb\AppData\Roaming\xDrives\xDrives\data\mounts\abc\etc"
            ),
            "/home/seb/etc"
        );
    }

    #[test]
    fn extracts_path_from_explorer_cmd() {
        let v = paths_from_cmdline(r#"C:\Windows\system32\cmd.exe /s /k pushd "Z:\var\www""#);
        assert!(
            v.iter().any(|p| p.eq_ignore_ascii_case(r"Z:\var\www")),
            "{v:?}"
        );
    }
}
