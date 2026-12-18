//! The title's crash handler (Breakpad) writes a minidump of the process
//! with the host's `dbghelp.dll` (`MiniDumpWriteDump`, looked up by name)
//! into its temp folder (`data\<title>\temp`), then asks to send it with the
//! crash context to the publisher's crash service. The send never leaves
//! the PC (`modules::net` refuses it), but the dump stays: some 70 MB a
//! crash, of this process on this PC, the host's modules, threads and
//! memory, the user's folder paths and name among them.
//!
//! By default the dump is not written: the call fails as dbghelp's does
//! when it cannot write, and the handler goes on (its `.crash.log`, the
//! title's own text, is still written). `LARP_TITLE_MINIDUMP=1` writes it.
#![allow(non_snake_case)]

use std::ffi::c_void;
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::SetLastError;

use crate::modules::files::host;
use crate::{HleModule, hle_export};

const ERROR_NOT_SUPPORTED: u32 = 50;

/// `LARP_TITLE_MINIDUMP=1` (read once): the title's minidumps are written.
fn written() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LARP_TITLE_MINIDUMP").is_some_and(|v| v == "1"))
}

pub extern "system" fn MiniDumpWriteDump(
    process: *mut c_void,
    process_id: u32,
    file: *mut c_void,
    dump_type: u32,
    exception: *const c_void,
    user_stream: *const c_void,
    callback: *const c_void,
) -> i32 {
    if written() {
        return host!("dbghelp.dll", "MiniDumpWriteDump": extern "system" fn(*mut c_void, u32, *mut c_void, u32, *const c_void, *const c_void, *const c_void) -> i32)(
            process, process_id, file, dump_type, exception, user_stream, callback,
        );
    }
    tracing::info!(
        dump_type = format_args!("{dump_type:#x}"),
        "title crash handler: its minidump of the process is not written (LARP_TITLE_MINIDUMP=1 writes it)"
    );
    // SAFETY: sets this thread's last error, as dbghelp does on a failure.
    unsafe { SetLastError(ERROR_NOT_SUPPORTED) };
    0
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "crashdump",
        dlls: &["dbghelp.dll"],
        exports: vec![hle_export!(MiniDumpWriteDump)],
    }
}
