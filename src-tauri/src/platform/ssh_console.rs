#![cfg(windows)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use russh::client::Msg;
use russh::{Channel, ChannelMsg, Pty};
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
use windows::Win32::System::Console::{
    AllocConsole, AttachConsole, GetConsoleMode, GetConsoleScreenBufferInfo, GetConsoleWindow,
    SetConsoleCP, SetConsoleMode, SetConsoleOutputCP, SetConsoleTitleW, SetStdHandle, CONSOLE_MODE,
    CONSOLE_SCREEN_BUFFER_INFO, ENABLE_EXTENDED_FLAGS, ENABLE_PROCESSED_OUTPUT,
    ENABLE_VIRTUAL_TERMINAL_INPUT, ENABLE_VIRTUAL_TERMINAL_PROCESSING, ENABLE_WINDOW_INPUT,
    ENABLE_WRAP_AT_EOL_OUTPUT, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, ATTACH_PARENT_PROCESS,
};

use crate::error::{AppError, Result};
use crate::models::{ConnectionConfig, SecretBundle};
use crate::protocols::sftp;

struct ConsoleGuard {
    input: HANDLE,
    output: HANDLE,
    in_mode: CONSOLE_MODE,
    out_mode: CONSOLE_MODE,
}

impl ConsoleGuard {
    fn setup() -> Result<Self> {
        unsafe {
            if GetConsoleWindow().is_invalid() {
                if AttachConsole(ATTACH_PARENT_PROCESS).is_err() {
                    AllocConsole().map_err(|e| AppError::Message(e.to_string()))?;
                }
            }
            let _ = SetConsoleOutputCP(65001);
            let _ = SetConsoleCP(65001);
            let input = CreateFileW(
                w!("CONIN$"),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
            .map_err(|e| AppError::Message(e.to_string()))?;
            let output = CreateFileW(
                w!("CONOUT$"),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
            .map_err(|e| AppError::Message(e.to_string()))?;
            if input.is_invalid() || output.is_invalid() || input == INVALID_HANDLE_VALUE {
                return Err(AppError::Message("no console attached".into()));
            }
            let _ = SetStdHandle(STD_INPUT_HANDLE, input);
            let _ = SetStdHandle(STD_OUTPUT_HANDLE, output);
            let mut in_mode = CONSOLE_MODE::default();
            let mut out_mode = CONSOLE_MODE::default();
            GetConsoleMode(input, &mut in_mode).map_err(|e| AppError::Message(e.to_string()))?;
            GetConsoleMode(output, &mut out_mode).map_err(|e| AppError::Message(e.to_string()))?;
            let new_in = ENABLE_VIRTUAL_TERMINAL_INPUT | ENABLE_WINDOW_INPUT | ENABLE_EXTENDED_FLAGS;
            let new_out = out_mode
                | ENABLE_VIRTUAL_TERMINAL_PROCESSING
                | ENABLE_PROCESSED_OUTPUT
                | ENABLE_WRAP_AT_EOL_OUTPUT;
            let _ = SetConsoleMode(input, new_in);
            let _ = SetConsoleMode(output, new_out);
            Ok(Self {
                input,
                output,
                in_mode,
                out_mode,
            })
        }
    }

    fn size(&self) -> (u32, u32) {
        unsafe {
            let mut info = CONSOLE_SCREEN_BUFFER_INFO::default();
            if GetConsoleScreenBufferInfo(self.output, &mut info).is_ok() {
                let cols = (info.srWindow.Right - info.srWindow.Left + 1).max(1) as u32;
                let rows = (info.srWindow.Bottom - info.srWindow.Top + 1).max(1) as u32;
                return (cols, rows);
            }
        }
        (120, 30)
    }

    fn set_title(&self, title: &str) {
        let mut wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let _ = SetConsoleTitleW(PCWSTR(wide.as_mut_ptr()));
        }
    }

    fn write_all(&self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        unsafe {
            let mut written = 0u32;
            let _ = WriteFile(self.output, Some(bytes), Some(&mut written), None);
        }
    }

    fn wait_key(&self) {
        unsafe {
            let mut buf = [0u8; 1];
            let mut n = 0u32;
            let _ = ReadFile(self.input, Some(&mut buf), Some(&mut n), None);
        }
    }
}

impl Drop for ConsoleGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = SetConsoleMode(self.input, self.in_mode);
            let _ = SetConsoleMode(self.output, self.out_mode);
        }
    }
}

fn sh_quote(path: &str) -> String {
    format!("'{}'", path.replace('\'', "'\"'\"'"))
}

pub async fn run_session(
    cfg: &ConnectionConfig,
    secrets: &SecretBundle,
    remote_path: &str,
) -> Result<()> {
    let console = ConsoleGuard::setup()?;
    let host = cfg.host.clone().unwrap_or_default();
    let port = cfg.port.unwrap_or(22);
    let user = cfg.username.clone().unwrap_or_default();
    console.set_title(&format!("{user}@{host}:{remote_path}"));
    console.write_all(
        format!("Łączenie z {user}@{host}:{port}  →  {remote_path}\r\n").as_bytes(),
    );

    let handle = sftp::open_handle(cfg, secrets, None).await?;
    let channel: Channel<Msg> = handle
        .channel_open_session()
        .await
        .map_err(|e| AppError::Connection(e.to_string()))?;
    let (cols, rows) = console.size();
    let modes = [
        (Pty::ECHO, 1),
        (Pty::ICANON, 1),
        (Pty::ISIG, 1),
        (Pty::IUTF8, 1),
        (Pty::OPOST, 1),
        (Pty::ONLCR, 1),
        (Pty::TTY_OP_ISPEED, 38400),
        (Pty::TTY_OP_OSPEED, 38400),
    ];
    channel
        .request_pty(true, "xterm-256color", cols, rows, 0, 0, &modes)
        .await
        .map_err(|e| AppError::Connection(e.to_string()))?;
    let shell_cmd = format!(
        "cd {path} 2>/dev/null; exec ${{SHELL:-/bin/bash}} -i",
        path = sh_quote(remote_path),
    );
    if channel.exec(true, shell_cmd).await.is_err() {
        channel
            .request_shell(true)
            .await
            .map_err(|e| AppError::Connection(e.to_string()))?;
    }

    let (tx, mut rx) = mpsc::channel::<Vec<u8>>(64);
    let running = Arc::new(AtomicBool::new(true));
    let run_flag = running.clone();
    let stdin_raw = console.input.0 as usize;
    std::thread::spawn(move || {
        let stdin_handle = HANDLE(stdin_raw as *mut core::ffi::c_void);
        let mut buf = [0u8; 1024];
        while run_flag.load(Ordering::Relaxed) {
            let mut n = 0u32;
            let ok = unsafe { ReadFile(stdin_handle, Some(&mut buf), Some(&mut n), None) };
            if ok.is_err() || n == 0 {
                break;
            }
            if tx.blocking_send(buf[..n as usize].to_vec()).is_err() {
                break;
            }
        }
    });

    let (mut reader, writer) = channel.split();
    let mut writer = writer.make_writer();
    let mut stdin_alive = true;
    loop {
        tokio::select! {
            msg = reader.wait() => {
                match msg {
                    Some(ChannelMsg::Data { ref data }) | Some(ChannelMsg::ExtendedData { ref data, .. }) => {
                        console.write_all(data);
                    }
                    Some(ChannelMsg::ExitStatus { .. })
                    | Some(ChannelMsg::Eof)
                    | Some(ChannelMsg::Close)
                    | None => break,
                    _ => {}
                }
            }
            chunk = rx.recv(), if stdin_alive => {
                match chunk {
                    Some(buf) => {
                        if writer.write_all(&buf).await.is_err() {
                            break;
                        }
                    }
                    None => stdin_alive = false,
                }
            }
        }
    }
    running.store(false, Ordering::Relaxed);
    Ok(())
}

pub fn write_error(msg: &str) {
    if let Ok(console) = ConsoleGuard::setup() {
        console.write_all(format!("xDrives: {msg}\r\nNaciśnij dowolny klawisz...\r\n").as_bytes());
        console.wait_key();
    }
}
