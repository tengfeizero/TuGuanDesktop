//! DPAPI（Windows 数据保护 API）本机凭据。
//!
//! 想解决的问题：每次打开都要输主密码，日常体验很烦；而把密码明文存在配置里
//! 等于没有加密。
//!
//! 做法：解锁成功后，用 `CryptProtectData` 把 32 字节 DEK **再包一份**存到
//! `local-key.bin`。这层密文绑定「这台机器的这个 Windows 用户」——
//! 硬盘拆走、文件拷到别的机器、换个账户，都解不开。
//!
//! 代价说清楚：**同一台机器、同一个登录用户在登录状态下可以直接打开图库**。
//! 它挡的是「离线搬走数据」，挡不住「人已经坐在你的桌面会话里」。
//! 所以默认关闭，由用户在解锁页显式勾选，且随时可以撤销。

use zeroize::Zeroizing;

/// 文件头，用来识别这是我们写的本机凭据。
const MAGIC: &[u8; 4] = b"TGK1";
/// DPAPI 的附加熵：让这份密文只对「图管的 DEK」有意义，别的程序拿同一把
/// 用户密钥也解不出来。
const ENTROPY: &[u8] = b"TuGuanDesktop/v1/dek";

/// 把 DEK 封成可以落盘的字节块（`MAGIC || DPAPI 密文`）。
pub fn seal(dek: &[u8]) -> std::io::Result<Vec<u8>> {
    let blob = protect(dek)?;
    let mut out = Vec::with_capacity(MAGIC.len() + blob.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&blob);
    Ok(out)
}

/// 解开 `seal` 产出的字节块。返回的密钥用 `Zeroizing` 包着，用完自动清零。
pub fn unseal(raw: &[u8]) -> std::io::Result<Zeroizing<Vec<u8>>> {
    let body = raw
        .strip_prefix(MAGIC.as_slice())
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "本机凭据格式不认识"))?;
    Ok(Zeroizing::new(unprotect(body)?))
}

#[cfg(windows)]
fn protect(plain: &[u8]) -> std::io::Result<Vec<u8>> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    let entropy = ENTROPY.to_vec();
    let input = CRYPT_INTEGER_BLOB {
        cbData: plain.len() as u32,
        pbData: plain.as_ptr() as *mut u8,
    };
    let ent = CRYPT_INTEGER_BLOB {
        cbData: entropy.len() as u32,
        pbData: entropy.as_ptr() as *mut u8,
    };
    let mut out = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    let ok = unsafe {
        CryptProtectData(
            &input,
            std::ptr::null(),
            &ent,
            std::ptr::null(),
            std::ptr::null(),
            // 禁止弹任何 UI：这个调用发生在后台线程
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let bytes = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec() };
    unsafe {
        LocalFree(out.pbData as *mut core::ffi::c_void);
    }
    Ok(bytes)
}

#[cfg(windows)]
fn unprotect(blob: &[u8]) -> std::io::Result<Vec<u8>> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    let entropy = ENTROPY.to_vec();
    let input = CRYPT_INTEGER_BLOB {
        cbData: blob.len() as u32,
        pbData: blob.as_ptr() as *mut u8,
    };
    let ent = CRYPT_INTEGER_BLOB {
        cbData: entropy.len() as u32,
        pbData: entropy.as_ptr() as *mut u8,
    };
    let mut out = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    let ok = unsafe {
        CryptUnprotectData(
            &input,
            std::ptr::null_mut(),
            &ent,
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let bytes = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec() };
    unsafe {
        LocalFree(out.pbData as *mut core::ffi::c_void);
    }
    Ok(bytes)
}

#[cfg(not(windows))]
fn protect(_plain: &[u8]) -> std::io::Result<Vec<u8>> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "本机免密目前只实现了 Windows",
    ))
}

#[cfg(not(windows))]
fn unprotect(_blob: &[u8]) -> std::io::Result<Vec<u8>> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "本机免密目前只实现了 Windows",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn seal_unseal_roundtrip() {
        let dek = [42u8; 32];
        let blob = seal(&dek).unwrap();
        assert_eq!(&blob[..4], MAGIC);
        assert_ne!(&blob[4..], &dek[..], "落盘内容不能是明文密钥");
        let back = unseal(&blob).unwrap();
        assert_eq!(&back[..], &dek[..]);
    }

    #[test]
    fn unseal_rejects_foreign_format() {
        assert!(unseal(b"not-a-tuguan-blob").is_err());
    }
}
