//! Just enough of the zip format to unpack what Steam sends: manifests (and
//! some old chunks) are zip archives holding a single file.

use std::io::Read;

use crate::{Error, Result};

const LOCAL_HEADER: u32 = 0x0403_4b50;
const CENTRAL_HEADER: u32 = 0x0201_4b50;
const END_OF_CENTRAL_DIR: u32 = 0x0605_4b50;

/// Whether `data` starts like a zip archive.
pub fn is_zip(data: &[u8]) -> bool {
    data.starts_with(&LOCAL_HEADER.to_le_bytes())
}

/// Returns the contents of the first file in the archive.
///
/// Sizes and the compression method come from the central directory, which
/// is always filled in (local headers may defer them to a data descriptor).
pub fn first_entry(data: &[u8]) -> Result<Vec<u8>> {
    let bad = || Error::BadData("malformed zip");

    // The end record is 22 bytes plus a comment of up to 64 KiB.
    let search_from = data.len().saturating_sub(22 + u16::MAX as usize);
    let eocd = (search_from..=data.len().saturating_sub(22))
        .rev()
        .find(|&i| u32_at(data, i) == Some(END_OF_CENTRAL_DIR))
        .ok_or_else(bad)?;
    if u16_at(data, eocd + 10).ok_or_else(bad)? == 0 {
        return Err(Error::BadData("empty zip"));
    }
    let central = u32_at(data, eocd + 16).ok_or_else(bad)? as usize;
    if u32_at(data, central) != Some(CENTRAL_HEADER) {
        return Err(bad());
    }
    let method = u16_at(data, central + 10).ok_or_else(bad)?;
    let compressed = u32_at(data, central + 20).ok_or_else(bad)? as usize;
    let size = u32_at(data, central + 24).ok_or_else(bad)? as usize;
    let local = u32_at(data, central + 42).ok_or_else(bad)? as usize;

    if u32_at(data, local) != Some(LOCAL_HEADER) {
        return Err(bad());
    }
    let name_len = u16_at(data, local + 26).ok_or_else(bad)? as usize;
    let extra_len = u16_at(data, local + 28).ok_or_else(bad)? as usize;
    let start = local + 30 + name_len + extra_len;
    let body = data.get(start..start + compressed).ok_or_else(bad)?;

    let out = match method {
        0 => body.to_vec(),
        8 => {
            let mut out = Vec::with_capacity(size);
            // `take` guards against a body that inflates past its stated size.
            flate2::read::DeflateDecoder::new(body)
                .take(size as u64 + 1)
                .read_to_end(&mut out)
                .map_err(|_| Error::BadData("zip entry does not inflate"))?;
            out
        }
        _ => return Err(Error::BadData("unsupported zip compression method")),
    };
    if out.len() != size {
        return Err(Error::BadData("zip entry has the wrong size"));
    }
    Ok(out)
}

fn u16_at(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(data.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

/// Builds a one-file zip. Only tests need this.
#[cfg(test)]
pub(crate) fn build(contents: &[u8], deflate: bool) -> Vec<u8> {
    use std::io::Write;

    let body = if deflate {
        let mut enc = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        enc.write_all(contents).unwrap();
        enc.finish().unwrap()
    } else {
        contents.to_vec()
    };
    let method: u16 = if deflate { 8 } else { 0 };
    let name = b"z";
    let crc = {
        let mut h = flate2::Crc::new();
        h.update(contents);
        h.sum()
    };

    let mut out = Vec::new();
    // Local header. Sizes left as 0 with flag bit 3, as streaming writers do.
    out.extend_from_slice(&LOCAL_HEADER.to_le_bytes());
    out.extend_from_slice(&[20, 0, 8, 0]);
    out.extend_from_slice(&method.to_le_bytes());
    out.extend_from_slice(&[0; 4]); // time, date
    out.extend_from_slice(&[0; 12]); // crc, sizes
    out.extend_from_slice(&(name.len() as u16).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(name);
    out.extend_from_slice(&body);

    let central = out.len() as u32;
    out.extend_from_slice(&CENTRAL_HEADER.to_le_bytes());
    out.extend_from_slice(&[20, 0, 20, 0, 8, 0]);
    out.extend_from_slice(&method.to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&(contents.len() as u32).to_le_bytes());
    out.extend_from_slice(&(name.len() as u16).to_le_bytes());
    out.extend_from_slice(&[0; 12]); // extra, comment, disk, attrs
    out.extend_from_slice(&0u32.to_le_bytes()); // local header offset
    out.extend_from_slice(name);
    let central_len = out.len() as u32 - central;

    out.extend_from_slice(&END_OF_CENTRAL_DIR.to_le_bytes());
    out.extend_from_slice(&[0, 0, 0, 0, 1, 0, 1, 0]);
    out.extend_from_slice(&central_len.to_le_bytes());
    out.extend_from_slice(&central.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_and_deflated() {
        let text: Vec<u8> = b"manifest bytes ".repeat(100);
        for deflate in [false, true] {
            let zip = build(&text, deflate);
            assert!(is_zip(&zip));
            assert_eq!(first_entry(&zip).unwrap(), text);
        }
    }

    #[test]
    fn rejects_garbage() {
        assert!(!is_zip(b"VZa"));
        assert!(first_entry(b"PK\x03\x04 not really").is_err());
        let mut zip = build(b"abc", true);
        let len = zip.len();
        zip.truncate(len - 30);
        assert!(first_entry(&zip).is_err());
    }
}
