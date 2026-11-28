//! Windows DPAPI (`CryptUnprotectData`) for the browser cookie import: Chromium-family
//! browsers protect the key of their cookie encryption with the user's Windows login, and only
//! this call (as the same user) gets it back.
//!
//! This is a separate crate because `swiftcloud-core` forbids unsafe code; this is its only unsafe
//! block. Off Windows `unprotect` just reports that DPAPI isn't there.

/// Decrypts a DPAPI blob made for the current user (no entropy, no prompt).
#[cfg(windows)]
pub fn unprotect(blob: &[u8]) -> Result<Vec<u8>, String> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{CryptUnprotectData, CRYPT_INTEGER_BLOB};

    let len = u32::try_from(blob.len()).map_err(|_| "the DPAPI blob is too large".to_string())?;
    let input = CRYPT_INTEGER_BLOB { cbData: len, pbData: blob.as_ptr().cast_mut() };
    let mut output = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
    // SAFETY: `input` points at `blob` for the length given and is only read; every optional
    // pointer is null, so no prompt, entropy or description is involved. On success the call
    // allocates `output.pbData` (`cbData` bytes) with LocalAlloc: it is copied out and freed
    // with LocalFree exactly once. On failure nothing is allocated.
    unsafe {
        if CryptUnprotectData(
            &input,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            &mut output,
        ) == 0
        {
            return Err("Windows couldn't unprotect the browser's cookie key for this user".to_string());
        }
        let plain = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData.cast());
        Ok(plain)
    }
}

#[cfg(not(windows))]
pub fn unprotect(_blob: &[u8]) -> Result<Vec<u8>, String> {
    Err("DPAPI is only available on Windows".to_string())
}

#[cfg(test)]
mod tests {
    #[cfg(not(windows))]
    #[test]
    fn off_windows_it_says_so() {
        assert!(super::unprotect(b"x").is_err());
    }
}
