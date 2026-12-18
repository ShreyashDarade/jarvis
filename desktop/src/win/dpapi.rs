//! Windows DPAPI: data readable only by the same Windows user on the same PC.
use anyhow::{anyhow, Result};
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPT_INTEGER_BLOB};

fn run(input: &[u8], protect: bool) -> Result<Vec<u8>> {
    unsafe {
        let blob_in = CRYPT_INTEGER_BLOB { cbData: input.len() as u32, pbData: input.as_ptr() as *mut u8 };
        let mut out = CRYPT_INTEGER_BLOB::default();
        let r = if protect {
            CryptProtectData(&blob_in, windows::core::w!("Jarvis keys"), None, None, None, 0, &mut out)
        } else {
            CryptUnprotectData(&blob_in, None, None, None, None, 0, &mut out)
        };
        r.map_err(|e| anyhow!("DPAPI: {e}"))?;
        let data = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(out.pbData as _)));
        Ok(data)
    }
}

pub fn protect(b: &[u8]) -> Result<Vec<u8>> {
    run(b, true)
}
pub fn unprotect(b: &[u8]) -> Result<Vec<u8>> {
    run(b, false)
}
