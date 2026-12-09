//! Pliki lokalne cache: odczyt i zapis pod offsetem, pliki rzadkie.
use std::fs::File;
use std::io::Result;

#[cfg(windows)]
fn r(f: &File, b: &mut [u8], o: u64) -> Result<usize> {
    std::os::windows::fs::FileExt::seek_read(f, b, o)
}
#[cfg(windows)]
fn w(f: &File, b: &[u8], o: u64) -> Result<usize> {
    std::os::windows::fs::FileExt::seek_write(f, b, o)
}
#[cfg(unix)]
fn r(f: &File, b: &mut [u8], o: u64) -> Result<usize> {
    std::os::unix::fs::FileExt::read_at(f, b, o)
}
#[cfg(unix)]
fn w(f: &File, b: &[u8], o: u64) -> Result<usize> {
    std::os::unix::fs::FileExt::write_at(f, b, o)
}

pub fn read_at(f: &File, b: &mut [u8], off: u64) -> Result<usize> {
    let mut n = 0;
    while n < b.len() {
        let k = r(f, &mut b[n..], off + n as u64)?;
        if k == 0 {
            break;
        }
        n += k;
    }
    Ok(n)
}
pub fn write_at(f: &File, b: &[u8], off: u64) -> Result<()> {
    let mut n = 0;
    while n < b.len() {
        let k = w(f, &b[n..], off + n as u64)?;
        if k == 0 {
            return Err(std::io::ErrorKind::WriteZero.into());
        }
        n += k;
    }
    Ok(())
}

/// Utrwala plik na dysku. Na macOS `sync_all` z Rusta opróżnia też pamięć samego dysku, co trwa
/// wielokrotnie dłużej; programy zwykle tego nie robią, więc i my używamy zwykłego `fsync`.
pub fn sync(f: &File) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd;
        if unsafe { libc::fsync(f.as_raw_fd()) } == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }
    #[cfg(not(target_os = "macos"))]
    f.sync_all()
}

pub fn open_sparse(p: &std::path::Path) -> Result<File> {
    let f = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(p)?;
    #[cfg(windows)]
    unsafe {
        use std::os::windows::io::AsRawHandle;
        let mut n = 0;
        windows_sys::Win32::System::IO::DeviceIoControl(
            f.as_raw_handle(), windows_sys::Win32::System::Ioctl::FSCTL_SET_SPARSE,
            std::ptr::null(), 0, std::ptr::null_mut(), 0, &mut n, std::ptr::null_mut(),
        );
    }
    Ok(f)
}

/// Zwalnia miejsce zajęte przez fragment pliku rzadkiego.
pub fn punch(f: &File, a: u64, b: u64) -> bool {
    #[cfg(windows)]
    unsafe {
        use std::os::windows::io::AsRawHandle;
        let z = [a as i64, b as i64];
        let mut n = 0;
        return windows_sys::Win32::System::IO::DeviceIoControl(
            f.as_raw_handle(), windows_sys::Win32::System::Ioctl::FSCTL_SET_ZERO_DATA,
            z.as_ptr().cast(), 16, std::ptr::null_mut(), 0, &mut n, std::ptr::null_mut(),
        ) != 0;
    }
    #[cfg(not(windows))]
    {
        let _ = (f, a, b);
        false
    }
}
