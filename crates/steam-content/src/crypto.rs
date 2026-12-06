//! Steam's "symmetric" AES scheme, used for chunks and encrypted file names.
//!
//! The first 16 bytes are the IV, itself encrypted with AES-256-ECB. The rest
//! is AES-256-CBC with PKCS#7 padding.

use aes::Aes256;
use aes::cipher::block_padding::Pkcs7;
use aes::cipher::{Block, BlockCipherDecrypt, BlockModeDecrypt, KeyInit, KeyIvInit};

use crate::{Error, Result};

/// A depot's 32-byte AES key.
pub type DepotKey = [u8; 32];

const BLOCK: usize = 16;

/// Decrypts `data` with `key`.
pub fn symmetric_decrypt(key: &DepotKey, data: &[u8]) -> Result<Vec<u8>> {
    if data.len() < 2 * BLOCK || !data.len().is_multiple_of(BLOCK) {
        return Err(Error::BadData("encrypted data has a bad length"));
    }
    let (iv, body) = data.split_at(BLOCK);
    let mut iv = Block::<Aes256>::try_from(iv).expect("16 bytes");
    Aes256::new(key.into()).decrypt_block(&mut iv);
    cbc::Decryptor::<Aes256>::new(key.into(), &iv)
        .decrypt_padded_vec::<Pkcs7>(body)
        .map_err(|_| Error::BadData("decryption failed (wrong key?)"))
}

/// Encrypts the way Steam does, with a fixed IV. Only tests need this.
#[cfg(test)]
pub(crate) fn symmetric_encrypt(key: &DepotKey, iv: [u8; 16], data: &[u8]) -> Vec<u8> {
    use aes::cipher::{BlockCipherEncrypt, BlockModeEncrypt};

    let mut out = Vec::with_capacity(BLOCK + data.len() + BLOCK);
    let mut encrypted_iv = Block::<Aes256>::from(iv);
    Aes256::new(key.into()).encrypt_block(&mut encrypted_iv);
    out.extend_from_slice(&encrypted_iv);
    out.extend(cbc::Encryptor::<Aes256>::new(key.into(), &iv.into()).encrypt_padded_vec::<Pkcs7>(data));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: DepotKey = *b"0123456789abcdef0123456789abcdef";

    /// Made with OpenSSL, independent of this crate:
    /// `printf 'hello steam' | openssl enc -aes-256-cbc -K <KEY hex> -iv 000102…0f`,
    /// prefixed with that IV encrypted by `openssl enc -aes-256-ecb -nopad -K <KEY hex>`.
    #[test]
    fn decrypts_openssl_vector() {
        let data = hex("535ddcf596cf3664013c874d8589bb2128349df914a18b52fed5a7e3478d7e9b");
        assert_eq!(symmetric_decrypt(&KEY, &data).unwrap(), b"hello steam");
        assert!(symmetric_decrypt(&KEY, &data[..16]).is_err());
        assert!(symmetric_decrypt(&KEY, &[0; 33]).is_err());
    }

    #[test]
    fn round_trip() {
        let iv = [7; 16];
        for len in [0, 1, 15, 16, 17, 1000] {
            let plain: Vec<u8> = (0..len).map(|i| i as u8).collect();
            let enc = symmetric_encrypt(&KEY, iv, &plain);
            assert_eq!(enc.len() % 16, 0);
            assert_eq!(symmetric_decrypt(&KEY, &enc).unwrap(), plain);
        }
    }

    #[test]
    fn wrong_key_fails() {
        let enc = symmetric_encrypt(&KEY, [1; 16], b"some file name");
        let mut other = KEY;
        other[0] ^= 1;
        // Bad padding almost always; never the original text.
        assert_ne!(
            symmetric_decrypt(&other, &enc).ok().as_deref(),
            Some(&b"some file name"[..])
        );
    }

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }
}
