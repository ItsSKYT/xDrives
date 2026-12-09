use crate::Error;

pub const OK: u32 = 0;
pub const PENDING: u32 = 0x103;
pub const NOTIFY_CLEANUP: u32 = 0x10B;
pub const NOTIFY_ENUM_DIR: u32 = 0x10C;
pub const BUFFER_OVERFLOW: u32 = 0x8000_0005;
pub const NO_MORE_FILES: u32 = 0x8000_0006;
pub const INVALID_INFO_CLASS: u32 = 0xC000_0003;
pub const INFO_LENGTH_MISMATCH: u32 = 0xC000_0004;
pub const INVALID_PARAMETER: u32 = 0xC000_000D;
pub const NO_SUCH_FILE: u32 = 0xC000_000F;
pub const INVALID_DEVICE_REQUEST: u32 = 0xC000_0010;
pub const END_OF_FILE: u32 = 0xC000_0011;
pub const MORE_PROCESSING: u32 = 0xC000_0016;
pub const ACCESS_DENIED: u32 = 0xC000_0022;
pub const BUFFER_TOO_SMALL: u32 = 0xC000_0023;
pub const NAME_INVALID: u32 = 0xC000_0033;
pub const NAME_NOT_FOUND: u32 = 0xC000_0034;
pub const NAME_COLLISION: u32 = 0xC000_0035;
pub const PATH_NOT_FOUND: u32 = 0xC000_003A;
pub const SHARING_VIOLATION: u32 = 0xC000_0043;
pub const FILE_LOCK_CONFLICT: u32 = 0xC000_0054;
pub const LOCK_NOT_GRANTED: u32 = 0xC000_0055;
pub const DELETE_PENDING: u32 = 0xC000_0056;
pub const LOGON_FAILURE: u32 = 0xC000_006D;
pub const RANGE_NOT_LOCKED: u32 = 0xC000_007E;
pub const DISK_FULL: u32 = 0xC000_007F;
pub const WRITE_PROTECTED: u32 = 0xC000_00A2;
pub const IO_TIMEOUT: u32 = 0xC000_00B5;
pub const FILE_IS_A_DIRECTORY: u32 = 0xC000_00BA;
pub const NOT_SUPPORTED: u32 = 0xC000_00BB;
pub const NETWORK_NAME_DELETED: u32 = 0xC000_00C9;
pub const BAD_NETWORK_NAME: u32 = 0xC000_00CC;
pub const UNEXPECTED_IO_ERROR: u32 = 0xC000_00E9;
pub const DIRECTORY_NOT_EMPTY: u32 = 0xC000_0101;
pub const NOT_A_DIRECTORY: u32 = 0xC000_0103;
pub const CANCELLED: u32 = 0xC000_0120;
pub const CANNOT_DELETE: u32 = 0xC000_0121;
pub const FILE_CLOSED: u32 = 0xC000_0128;
pub const FS_DRIVER_REQUIRED: u32 = 0xC000_019C;
pub const USER_SESSION_DELETED: u32 = 0xC000_0203;
pub const CONNECTION_LOST: u32 = 0xC000_020D;

pub fn of(e: &Error) -> u32 {
    match e {
        Error::NotFound(_) => NAME_NOT_FOUND,
        Error::PathNotFound(_) => PATH_NOT_FOUND,
        Error::Exists(_) => NAME_COLLISION,
        Error::Denied(_) | Error::Auth(_) | Error::HostKey(_) => ACCESS_DENIED,
        Error::NotEmpty => DIRECTORY_NOT_EMPTY,
        Error::NotDir => NOT_A_DIRECTORY,
        Error::IsDir => FILE_IS_A_DIRECTORY,
        Error::NoSpace => DISK_FULL,
        Error::Unsupported => NOT_SUPPORTED,
        // Kod, który programy rozumieją jako problem z siecią, a nie uszkodzenie pliku.
        Error::Net(_) => IO_TIMEOUT,
        Error::Other(_) => UNEXPECTED_IO_ERROR,
    }
}
