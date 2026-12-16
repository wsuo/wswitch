//! Windows Credential Manager (advapi32) FFI 读写。
//! 复刻 Antigravity-Manager 已验证实现，直接读写原始 UTF-8 JSON，无需引入额外 crate。

use anyhow::{bail, Result};
use std::os::windows::ffi::OsStrExt;
use std::ptr;

const CRED_TYPE_GENERIC: u32 = 1;
const CRED_PERSIST_LOCAL_MACHINE: u32 = 2;

#[repr(C)]
struct FILETIME {
    dw_low_date_time: u32,
    dw_high_date_time: u32,
}

#[repr(C)]
struct CREDENTIALW {
    flags: u32,
    cred_type: u32,
    target_name: *const u16,
    comment: *const u16,
    last_written: FILETIME,
    credential_blob_size: u32,
    credential_blob: *mut u8,
    persist: u32,
    attribute_count: u32,
    attributes: *const std::ffi::c_void,
    target_alias: *const u16,
    user_name: *const u16,
}

#[link(name = "advapi32")]
extern "system" {
    fn CredWriteW(credential: *const CREDENTIALW, flags: u32) -> i32;
    fn CredDeleteW(target_name: *const u16, type_: u32, flags: u32) -> i32;
    fn CredReadW(
        target_name: *const u16,
        type_: u32,
        flags: u32,
        credential: *mut *mut CREDENTIALW,
    ) -> i32;
    fn CredFree(buffer: *mut std::ffi::c_void);
}

fn to_wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

pub fn write_generic(target: &str, user: &str, secret: &[u8]) -> Result<()> {
    let target_wide = to_wide(target);
    let user_wide = to_wide(user);
    let cred = CREDENTIALW {
        flags: 0,
        cred_type: CRED_TYPE_GENERIC,
        target_name: target_wide.as_ptr(),
        comment: ptr::null(),
        last_written: FILETIME {
            dw_low_date_time: 0,
            dw_high_date_time: 0,
        },
        credential_blob_size: secret.len() as u32,
        credential_blob: secret.as_ptr() as *mut u8,
        persist: CRED_PERSIST_LOCAL_MACHINE,
        attribute_count: 0,
        attributes: ptr::null(),
        target_alias: ptr::null(),
        user_name: user_wide.as_ptr(),
    };

    unsafe {
        let _ = CredDeleteW(target_wide.as_ptr(), CRED_TYPE_GENERIC, 0);
        if CredWriteW(&cred, 0) == 0 {
            let err = std::io::Error::last_os_error();
            bail!("写入 Windows 凭据管理器失败 ({target}): {err}");
        }
    }
    Ok(())
}

pub fn read_generic(target: &str) -> Option<Vec<u8>> {
    let target_wide = to_wide(target);
    let mut cred_ptr: *mut CREDENTIALW = ptr::null_mut();
    unsafe {
        let res = CredReadW(target_wide.as_ptr(), CRED_TYPE_GENERIC, 0, &mut cred_ptr);
        if res == 0 || cred_ptr.is_null() {
            return None;
        }
        let cred = &*cred_ptr;
        let out = if cred.credential_blob.is_null() || cred.credential_blob_size == 0 {
            Vec::new()
        } else {
            std::slice::from_raw_parts(cred.credential_blob, cred.credential_blob_size as usize)
                .to_vec()
        };
        CredFree(cred_ptr as *mut std::ffi::c_void);
        Some(out)
    }
}
