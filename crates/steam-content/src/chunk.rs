//! Turns a chunk as the CDN serves it into the file bytes it stands for:
//! decrypt, decompress, then check the length and checksum from the manifest.

use std::io::Read;

use crate::crypto::{DepotKey, symmetric_decrypt};
use crate::manifest::Chunk;
use crate::{Error, Result, zip};

/// Valve's LZMA wrapper: `VZa`, a 4-byte stamp, 5 bytes of LZMA properties,
/// the stream, then CRC32, size and `zv`.
const VZIP_MAGIC: &[u8] = b"VZa";
const VZIP_HEADER: usize = 7;
const VZIP_FOOTER: usize = 10;
/// Valve's zstd wrapper: `VSZa`, a short header, one zstd frame, then a
/// footer ending in `zsv`. The frame is found by its own magic number, so
/// the exact header size doesn't matter, and decoding stops at the frame's end.
const VZSTD_MAGIC: &[u8] = b"VSZa";
const ZSTD_FRAME_MAGIC: [u8; 4] = 0xFD2F_B528u32.to_le_bytes();

/// Decodes the downloaded bytes of `chunk`.
pub fn decode(raw: &[u8], key: &DepotKey, chunk: &Chunk) -> Result<Vec<u8>> {
    let packed = symmetric_decrypt(key, raw)?;
    let data = decompress(&packed, chunk.size as usize)?;
    if data.len() != chunk.size as usize {
        return Err(Error::BadData("chunk has the wrong size"));
    }
    if adler32(&data) != chunk.crc {
        return Err(Error::BadData("chunk checksum does not match"));
    }
    Ok(data)
}

fn decompress(packed: &[u8], size: usize) -> Result<Vec<u8>> {
    tracing::trace!(magic = ?String::from_utf8_lossy(&packed[..packed.len().min(4)]), size, "chunk");
    if packed.starts_with(VZSTD_MAGIC) {
        let start = packed[..packed.len().min(32)]
            .windows(4)
            .position(|w| w == ZSTD_FRAME_MAGIC)
            .ok_or(Error::BadData("bad zstd chunk"))?;
        let frame = &packed[start..];
        let decoder = zstd::stream::read::Decoder::with_buffer(frame)
            .map_err(|_| Error::BadData("bad zstd chunk"))?
            .single_frame();
        read_limited(decoder, size).map_err(|_| Error::BadData("bad zstd chunk"))
    } else if packed.starts_with(VZIP_MAGIC) {
        if packed.len() < VZIP_HEADER + 5 + VZIP_FOOTER || !packed.ends_with(b"zv") {
            return Err(Error::BadData("bad LZMA chunk"));
        }
        // Properties then stream; the size comes from the manifest.
        let mut stream = &packed[VZIP_HEADER..packed.len() - VZIP_FOOTER];
        let mut out = Vec::with_capacity(size);
        let options = lzma_rs::decompress::Options {
            unpacked_size: lzma_rs::decompress::UnpackedSize::UseProvided(Some(size as u64)),
            ..Default::default()
        };
        lzma_rs::lzma_decompress_with_options(&mut stream, &mut out, &options)
            .map_err(|_| Error::BadData("bad LZMA chunk"))?;
        Ok(out)
    } else if zip::is_zip(packed) {
        zip::first_entry(packed)
    } else {
        Err(Error::BadData("chunk has an unknown compression"))
    }
}

/// Reads at most one byte more than `size`, so a bad stream can't balloon.
fn read_limited(reader: impl Read, size: usize) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(size);
    reader.take(size as u64 + 1).read_to_end(&mut out)?;
    Ok(out)
}

/// Adler-32 as Steam computes it: both sums start at 0, not 1.
pub fn adler32(data: &[u8]) -> u32 {
    const MOD: u32 = 65521;
    // Largest run that can't overflow `b` before taking the modulo.
    const RUN: usize = 5552;
    let (mut a, mut b) = (0u32, 0u32);
    for run in data.chunks(RUN) {
        for &byte in run {
            a += byte as u32;
            b += a;
        }
        a %= MOD;
        b %= MOD;
    }
    (b << 16) | a
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::symmetric_encrypt;

    const KEY: DepotKey = [9; 32];

    fn sample() -> Vec<u8> {
        (0..70_000u32).map(|i| (i * 7 % 251) as u8).collect()
    }

    fn chunk_for(data: &[u8]) -> Chunk {
        Chunk {
            id: [0; 20],
            crc: adler32(data),
            offset: 0,
            size: data.len() as u32,
            compressed: 0,
        }
    }

    fn vzip(data: &[u8]) -> Vec<u8> {
        let mut lzma = Vec::new();
        lzma_rs::lzma_compress(&mut &data[..], &mut lzma).unwrap();
        // lzma-rs writes the .lzma header: 5 property bytes, then an 8-byte size.
        let mut out = b"VZa".to_vec();
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&lzma[..5]);
        out.extend_from_slice(&lzma[13..]);
        out.extend_from_slice(&[0; 4]); // CRC32, not checked
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(b"zv");
        out
    }

    fn vzstd(data: &[u8]) -> Vec<u8> {
        let mut out = b"VSZa".to_vec();
        out.extend_from_slice(&[0; 4]);
        out.extend(zstd::encode_all(data, 3).unwrap());
        out.extend_from_slice(&[0; 12]);
        out.extend_from_slice(b"zsv");
        out
    }

    #[test]
    fn adler32_with_zero_seed() {
        assert_eq!(adler32(b""), 0);
        // Standard Adler-32 of "Wikipedia" is 0x11E60398; a seed of 0 instead
        // of 1 lowers `a` by 1 and `b` by the length (9).
        assert_eq!(adler32(b"Wikipedia"), 0x11E6_0398 - (9 << 16) - 1);
        // The deferred modulo gives the same result as reducing every byte.
        let data = vec![0xFF; 20_000];
        let (mut a, mut b) = (0u32, 0u32);
        for &x in &data {
            a = (a + x as u32) % 65521;
            b = (b + a) % 65521;
        }
        assert_eq!(adler32(&data), (b << 16) | a);
    }

    #[test]
    fn decodes_every_format() {
        let data = sample();
        let chunk = chunk_for(&data);
        for packed in [vzip(&data), vzstd(&data), zip::build(&data, true)] {
            let raw = symmetric_encrypt(&KEY, [3; 16], &packed);
            assert_eq!(decode(&raw, &KEY, &chunk).unwrap(), data);
        }
    }

    #[test]
    fn rejects_bad_chunks() {
        let data = sample();
        let mut chunk = chunk_for(&data);
        let raw = symmetric_encrypt(&KEY, [3; 16], &vzstd(&data));

        chunk.crc ^= 1;
        assert!(decode(&raw, &KEY, &chunk).is_err());
        chunk.crc ^= 1;
        chunk.size -= 1;
        assert!(decode(&raw, &KEY, &chunk).is_err());

        let unknown = symmetric_encrypt(&KEY, [3; 16], b"plain bytes");
        assert!(decode(&unknown, &KEY, &chunk_for(b"plain bytes")).is_err());
    }
}
