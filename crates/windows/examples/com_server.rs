//! A COM server that registers no class, only which file it is: its path and
//! size, in `HKCU\Software\OuttoTest_<its name>`. For `tests/failed_update.rs`.

#![cfg(windows)]

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;

use outto_windows::actions::registry;
use windows_sys::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleFileNameW, GetModuleHandleExW,
};
use windows_sys::Win32::System::Registry::REG_SZ;

const S_OK: i32 = 0;
const E_FAIL: i32 = 0x80004005_u32 as i32;

#[unsafe(no_mangle)]
extern "system" fn DllRegisterServer() -> i32 {
    let path = path();
    let size = std::fs::metadata(&path).map_or(0, |m| m.len());
    let data = format!("{} {size}\0", path.display())
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    let value = registry::Value { kind: REG_SZ, data };
    match registry::restore_value("HKCU", &key(), "", Some(&value)) {
        Ok(()) => S_OK,
        Err(_) => E_FAIL,
    }
}

#[unsafe(no_mangle)]
extern "system" fn DllUnregisterServer() -> i32 {
    match registry::delete_key("HKCU", &key()) {
        Ok(()) => S_OK,
        Err(_) => E_FAIL,
    }
}

fn key() -> String {
    let path = path();
    let name = path.file_stem().unwrap_or_default();
    format!(r"Software\OuttoTest_{}", name.display())
}

/// Where this DLL is.
fn path() -> PathBuf {
    let mut module = std::ptr::null_mut();
    let mut path = [0u16; 1024];
    let len = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            DllRegisterServer as *const u16,
            &mut module,
        );
        GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32)
    };
    OsString::from_wide(&path[..len as usize]).into()
}
