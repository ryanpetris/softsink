#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

use std::error::Error;

#[cfg(target_os = "windows")]
use windows::Win32::System::Console::{STD_ERROR_HANDLE, STD_HANDLE, STD_OUTPUT_HANDLE};
use winit::event_loop::EventLoop;

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args_os().skip(1);
    if let Some(arg) = args.next() {
        if arg == "--version" && args.next().is_none() {
            #[cfg(target_os = "windows")]
            attach_parent_console(STD_OUTPUT_HANDLE);
            let version = option_env!("SOFTSINK_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"));
            println!("softsink {version}");
            return Ok(());
        }
        #[cfg(target_os = "windows")]
        attach_parent_console(STD_ERROR_HANDLE);
        return Err("expected no arguments or --version".into());
    }

    softsink::run(EventLoop::with_user_event().build()?)
}

#[cfg(target_os = "windows")]
fn attach_parent_console(output: STD_HANDLE) {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{FILE_TYPE_UNKNOWN, GetFileType};
    use windows::Win32::System::Console::{
        ATTACH_PARENT_PROCESS, AttachConsole, CONSOLE_MODE, GetConsoleMode, GetStdHandle,
        STD_INPUT_HANDLE, SetStdHandle,
    };

    let handles = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE].map(|standard| {
        let handle = unsafe { GetStdHandle(standard) }
            .ok()
            .filter(|&handle| unsafe {
                GetFileType(handle) != FILE_TYPE_UNKNOWN
                    && GetConsoleMode(handle, &mut CONSOLE_MODE::default()).is_err()
            });
        (standard, handle)
    });
    if handles
        .iter()
        .any(|(standard, handle)| *standard == output && handle.is_some())
    {
        return;
    }

    // A null slot lets AttachConsole supply a handle even with inherited redirection.
    let _ = unsafe { SetStdHandle(output, HANDLE::default()) };
    let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    for (standard, handle) in handles {
        if let Some(handle) = handle {
            let _ = unsafe { SetStdHandle(standard, handle) };
        }
    }
}
