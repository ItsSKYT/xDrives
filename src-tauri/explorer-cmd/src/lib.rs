#![cfg(windows)]

use std::fs;
use std::path::PathBuf;

use windows::core::{implement, w, Error, IUnknown, Interface, Ref, Result, GUID, HRESULT, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, CloseHandle, E_NOTIMPL, S_FALSE, S_OK,
};
use windows::Win32::System::Com::{IBindCtx, IClassFactory, IClassFactory_Impl};
use windows::Win32::System::Threading::{
    CreateProcessW, CREATE_NEW_CONSOLE, PROCESS_INFORMATION, STARTUPINFOW,
};
use windows::Win32::UI::Shell::{
    IEnumExplorerCommand, IExplorerCommand, IExplorerCommand_Impl, IShellItemArray,
    SHStrDupW, ECF_DEFAULT, ECS_ENABLED, ECS_HIDDEN, SIGDN_DESKTOPABSOLUTEPARSING,
    SIGDN_FILESYSPATH,
};
use windows_core::BOOL;

pub const CLSID_SSH: GUID = GUID::from_u128(0xA91F3C8F_5E7B_4D12_9C6A_E1B4F0A82D73);

#[implement(IExplorerCommand)]
struct SshCommand;

impl IExplorerCommand_Impl for SshCommand_Impl {
    fn GetTitle(&self, _items: Ref<'_, IShellItemArray>) -> Result<PWSTR> {
        unsafe { SHStrDupW(w!("xDrives SSH")) }
    }

    fn GetIcon(&self, _items: Ref<'_, IShellItemArray>) -> Result<PWSTR> {
        let icon = exe_path()
            .map(|p| format!("{},0", p.display()))
            .unwrap_or_else(|| String::from("imageres.dll,15"));
        unsafe { SHStrDupW(PCWSTR::from_raw(to_wide(&icon).as_ptr())) }
    }

    fn GetToolTip(&self, _items: Ref<'_, IShellItemArray>) -> Result<PWSTR> {
        Err(Error::from(E_NOTIMPL))
    }

    fn GetCanonicalName(&self) -> Result<GUID> {
        Ok(CLSID_SSH)
    }

    fn GetState(&self, items: Ref<'_, IShellItemArray>, _slow: BOOL) -> Result<u32> {
        match first_path(items) {
            Some(p) if is_xdrives_path(&p) => Ok(ECS_ENABLED.0 as u32),
            Some(_) => Ok(ECS_HIDDEN.0 as u32),
            None => Ok(ECS_ENABLED.0 as u32),
        }
    }

    fn Invoke(&self, items: Ref<'_, IShellItemArray>, _ctx: Ref<'_, IBindCtx>) -> Result<()> {
        let Some(path) = first_path(items) else {
            return Ok(());
        };
        if !is_xdrives_path(&path) {
            return Ok(());
        }
        launch_ssh(&path);
        Ok(())
    }

    fn GetFlags(&self) -> Result<u32> {
        Ok(ECF_DEFAULT.0 as u32)
    }

    fn EnumSubCommands(&self) -> Result<IEnumExplorerCommand> {
        Err(Error::from(E_NOTIMPL))
    }
}

#[implement(IClassFactory)]
struct Factory;

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(
        &self,
        outer: Ref<'_, IUnknown>,
        iid: *const GUID,
        object: *mut *mut core::ffi::c_void,
    ) -> Result<()> {
        if outer.ok().is_ok() {
            return Err(Error::from(CLASS_E_NOAGGREGATION));
        }
        let cmd: IExplorerCommand = SshCommand.into();
        unsafe { cmd.query(iid, object).ok() }
    }

    fn LockServer(&self, _lock: BOOL) -> Result<()> {
        Ok(())
    }
}

fn first_path(items: Ref<'_, IShellItemArray>) -> Option<String> {
    let arr = items.ok().ok()?;
    let item = unsafe { arr.GetItemAt(0) }.ok()?;
    for sigdn in [SIGDN_FILESYSPATH, SIGDN_DESKTOPABSOLUTEPARSING] {
        if let Ok(name) = unsafe { item.GetDisplayName(sigdn) } {
            if let Ok(s) = unsafe { name.to_string() } {
                let s = s.trim();
                if !s.is_empty() {
                    return Some(s.to_string());
                }
            }
        }
    }
    None
}

fn launch_ssh(folder: &str) {
    let Some(exe) = exe_path() else {
        return;
    };
    let arg = folder.replace('\\', "/").trim_end_matches('/').to_string();
    let mut cmdline = to_wide(&format!("\"{}\" --ssh-here \"{}\"", exe.display(), arg));
    let mut cwd = folder.replace('/', "\\");
    if cwd.len() == 2 && cwd.ends_with(':') {
        cwd.push('\\');
    }
    let cwd_w = to_wide(&cwd);
    let exe_w = to_wide(&exe.to_string_lossy());
    let si = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut pi = PROCESS_INFORMATION::default();
    let ok = unsafe {
        CreateProcessW(
            PCWSTR(exe_w.as_ptr()),
            Some(PWSTR(cmdline.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_NEW_CONSOLE,
            None,
            PCWSTR(cwd_w.as_ptr()),
            &si,
            &mut pi,
        )
    };
    let ok = if ok.is_ok() {
        ok
    } else {
        unsafe {
            CreateProcessW(
                PCWSTR(exe_w.as_ptr()),
                Some(PWSTR(cmdline.as_mut_ptr())),
                None,
                None,
                false,
                CREATE_NEW_CONSOLE,
                None,
                PCWSTR::null(),
                &si,
                &mut pi,
            )
        }
    };
    if ok.is_ok() {
        unsafe {
            let _ = CloseHandle(pi.hThread);
            let _ = CloseHandle(pi.hProcess);
        }
    }
}

fn is_xdrives_path(path: &str) -> bool {
    let lower = path.replace('/', "\\").to_ascii_lowercase();
    if lower.contains("\\xdrives\\xdrives\\data\\mounts\\") {
        return true;
    }
    let Some(ch) = path.chars().next() else {
        return false;
    };
    let letter = ch.to_ascii_uppercase();
    if !letter.is_ascii_alphabetic() {
        return false;
    }
    let Some(appdata) = std::env::var("APPDATA").ok() else {
        return false;
    };
    PathBuf::from(appdata)
        .join(r"xDrives\xDrives\data\shell-hook\maps")
        .join(format!("{letter}.json"))
        .exists()
}

fn exe_path() -> Option<PathBuf> {
    let appdata = std::env::var("APPDATA").ok()?;
    let file = PathBuf::from(appdata).join(r"xDrives\xDrives\data\shell-hook\exe.path");
    let text = fs::read_to_string(file).ok()?;
    let path = PathBuf::from(text.trim());
    path.exists().then_some(path)
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[no_mangle]
pub unsafe extern "system" fn DllGetClassObject(
    clsid: *const GUID,
    iid: *const GUID,
    out: *mut *mut core::ffi::c_void,
) -> HRESULT {
    if clsid.is_null() || (*clsid) != CLSID_SSH {
        return CLASS_E_CLASSNOTAVAILABLE;
    }
    let factory: IClassFactory = Factory.into();
    factory.query(iid, out)
}

#[no_mangle]
pub unsafe extern "system" fn DllCanUnloadNow() -> HRESULT {
    S_FALSE
}

#[no_mangle]
pub unsafe extern "system" fn DllRegisterServer() -> HRESULT {
    S_OK
}

#[no_mangle]
pub unsafe extern "system" fn DllUnregisterServer() -> HRESULT {
    S_OK
}
