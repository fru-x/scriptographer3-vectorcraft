//! The Recycle Bin: Move to Trash of the Scriptographer panel moves a file or folder there, so it can
//! be restored.

#![allow(unsafe_code)]

use windows::Win32::UI::Shell::{FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, SHFILEOPSTRUCTW, SHFileOperationW};
use windows::core::PCWSTR;

/// Moves `path` to the Recycle Bin.
pub(crate) fn move_to_trash(path: &str) -> Result<(), String> {
    // The shell takes a list of paths, each ended by a NUL, the list by another.
    let from: Vec<u16> = path.replace('/', "\\").encode_utf16().chain([0, 0]).collect();
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT).0 as u16,
        ..Default::default()
    };
    // SAFETY: `op` points at `from`, a double-NUL-ended UTF-16 list that outlives the call; the shell
    // reads it and writes only `op`'s own fields.
    let result = unsafe { SHFileOperationW(&mut op) };
    if result == 0 && !op.fAnyOperationsAborted.as_bool() { Ok(()) } else { Err(format!("can't move {path} to the Recycle Bin ({result})")) }
}
