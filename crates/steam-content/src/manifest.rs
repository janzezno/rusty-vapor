//! Depot manifests: the list of files in one depot version, and the chunks
//! each file is made of.
//!
//! On the wire a manifest is a zip holding sections of `u32 magic, u32 length,
//! protobuf`. File names may be encrypted with the depot key.
//! [`Manifest::to_bytes`] writes the same section format with names in the
//! clear, which is how manifests are kept on disk to diff later updates against.

use base64::Engine;
use prost::Message;
use steam_proto::content_manifest_payload::FileMapping;
use steam_proto::content_manifest_payload::file_mapping::ChunkData;
use steam_proto::{ContentManifestMetadata, ContentManifestPayload};

use crate::crypto::{DepotKey, symmetric_decrypt};
use crate::{Error, Result, zip};

const PAYLOAD_MAGIC: u32 = 0x71F6_17D0;
const METADATA_MAGIC: u32 = 0x1F48_12BE;
const SIGNATURE_MAGIC: u32 = 0x1B81_B817;
const END_MAGIC: u32 = 0x32C4_15AB;

/// Bits of [`FileEntry::flags`] (`EDepotFileFlag`).
pub mod flags {
    pub const EXECUTABLE: u32 = 32;
    pub const DIRECTORY: u32 = 64;
    pub const SYMLINK: u32 = 512;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub depot_id: u32,
    /// The manifest id ("gid").
    pub gid: u64,
    pub creation_time: u32,
    pub files: Vec<FileEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEntry {
    /// Path inside the install folder, as Steam gives it (may use `\`).
    pub name: String,
    pub size: u64,
    pub flags: u32,
    /// SHA-1 of the whole file.
    pub sha: Vec<u8>,
    /// Sorted by offset.
    pub chunks: Vec<Chunk>,
    /// Target of a symlink, if this is one.
    pub link_target: Option<String>,
}

impl FileEntry {
    pub fn is_dir(&self) -> bool {
        self.flags & flags::DIRECTORY != 0
    }

    pub fn is_symlink(&self) -> bool {
        self.flags & flags::SYMLINK != 0 || self.link_target.is_some()
    }

    pub fn is_executable(&self) -> bool {
        self.flags & flags::EXECUTABLE != 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Chunk {
    /// SHA-1 of the chunk's data; also its name on the CDN.
    pub id: [u8; 20],
    /// Steam's Adler-32 of the data (see [`crate::chunk::adler32`]).
    pub crc: u32,
    /// Where the data goes in the file.
    pub offset: u64,
    /// Size of the data.
    pub size: u32,
    /// Size as downloaded.
    pub compressed: u32,
}

impl Chunk {
    pub fn id_hex(&self) -> String {
        self.id.iter().map(|b| format!("{b:02x}")).collect()
    }
}

impl Manifest {
    /// Parses a manifest as the CDN serves it (zipped or not).
    ///
    /// `key` is needed when the file names are encrypted.
    pub fn parse(data: &[u8], key: Option<&DepotKey>) -> Result<Manifest> {
        let unzipped;
        let mut rest = if zip::is_zip(data) {
            unzipped = zip::first_entry(data)?;
            &unzipped[..]
        } else {
            data
        };

        let mut payload = None;
        let mut metadata = None;
        while rest.len() >= 4 {
            let magic = u32::from_le_bytes(rest[..4].try_into().unwrap());
            if magic == END_MAGIC {
                break;
            }
            let len = rest
                .get(4..8)
                .map(|b| u32::from_le_bytes(b.try_into().unwrap()) as usize)
                .ok_or(Error::BadData("truncated manifest"))?;
            let body = rest.get(8..8 + len).ok_or(Error::BadData("truncated manifest"))?;
            match magic {
                PAYLOAD_MAGIC => payload = Some(ContentManifestPayload::decode(body)?),
                METADATA_MAGIC => metadata = Some(ContentManifestMetadata::decode(body)?),
                SIGNATURE_MAGIC => {}
                _ => return Err(Error::BadData("unknown manifest section (old format?)")),
            }
            rest = &rest[8 + len..];
        }
        let payload = payload.ok_or(Error::BadData("manifest has no file list"))?;
        let metadata = metadata.ok_or(Error::BadData("manifest has no metadata"))?;

        let encrypted = metadata.filenames_encrypted();
        let key = match (encrypted, key) {
            (true, None) => return Err(Error::BadData("manifest file names are encrypted and no key was given")),
            (true, Some(key)) => Some(key),
            (false, _) => None,
        };
        let files = payload
            .mappings
            .into_iter()
            .map(|m| file_entry(m, key))
            .collect::<Result<Vec<_>>>()?;

        Ok(Manifest {
            depot_id: metadata.depot_id(),
            gid: metadata.gid_manifest(),
            creation_time: metadata.creation_time(),
            files,
        })
    }

    /// Writes the manifest in Steam's section format, names unencrypted.
    pub fn to_bytes(&self) -> Vec<u8> {
        let payload = ContentManifestPayload {
            mappings: self
                .files
                .iter()
                .map(|f| FileMapping {
                    filename: Some(f.name.clone()),
                    size: Some(f.size),
                    flags: Some(f.flags),
                    sha_filename: None,
                    sha_content: Some(f.sha.clone()),
                    chunks: f
                        .chunks
                        .iter()
                        .map(|c| ChunkData {
                            sha: Some(c.id.to_vec()),
                            crc: Some(c.crc),
                            offset: Some(c.offset),
                            cb_original: Some(c.size),
                            cb_compressed: Some(c.compressed),
                        })
                        .collect(),
                    linktarget: f.link_target.clone(),
                })
                .collect(),
        };
        let metadata = ContentManifestMetadata {
            depot_id: Some(self.depot_id),
            gid_manifest: Some(self.gid),
            creation_time: Some(self.creation_time),
            filenames_encrypted: Some(false),
            ..Default::default()
        };
        let mut out = Vec::new();
        for (magic, body) in [
            (PAYLOAD_MAGIC, payload.encode_to_vec()),
            (METADATA_MAGIC, metadata.encode_to_vec()),
        ] {
            out.extend_from_slice(&magic.to_le_bytes());
            out.extend_from_slice(&(body.len() as u32).to_le_bytes());
            out.extend_from_slice(&body);
        }
        out.extend_from_slice(&END_MAGIC.to_le_bytes());
        out
    }

    /// Total size of all files.
    pub fn total_size(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }
}

fn file_entry(m: FileMapping, key: Option<&DepotKey>) -> Result<FileEntry> {
    let mut name = m.filename.unwrap_or_default();
    let mut link_target = m.linktarget.filter(|t| !t.is_empty());
    if let Some(key) = key {
        name = decrypt_name(&name, key)?;
        // Link targets are encrypted along with names in current manifests.
        // Keep the text as is if it doesn't decrypt, rather than failing.
        link_target = link_target.map(|t| decrypt_name(&t, key).unwrap_or(t));
    }
    let mut chunks = m
        .chunks
        .into_iter()
        .map(|c| {
            let id = c
                .sha
                .as_deref()
                .and_then(|s| <[u8; 20]>::try_from(s).ok())
                .ok_or(Error::BadData("chunk without a valid id"))?;
            Ok(Chunk {
                id,
                crc: c.crc(),
                offset: c.offset(),
                size: c.cb_original(),
                compressed: c.cb_compressed(),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    chunks.sort_by_key(|c| c.offset);
    Ok(FileEntry {
        name,
        size: m.size.unwrap_or_default(),
        flags: m.flags.unwrap_or_default(),
        sha: m.sha_content.unwrap_or_default(),
        chunks,
        link_target,
    })
}

fn decrypt_name(text: &str, key: &DepotKey) -> Result<String> {
    let cleaned: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(cleaned)
        .map_err(|_| Error::BadData("encrypted file name is not base64"))?;
    let plain = symmetric_decrypt(key, &bytes)?;
    let plain = String::from_utf8(plain).map_err(|_| Error::BadData("file name is not UTF-8"))?;
    Ok(plain.trim_end_matches('\0').to_owned())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::crypto::symmetric_encrypt;

    pub(crate) fn chunk(n: u8, offset: u64, size: u32) -> Chunk {
        Chunk {
            id: [n; 20],
            crc: n as u32,
            offset,
            size,
            compressed: size,
        }
    }

    pub(crate) fn file(name: &str, sha: u8, chunks: Vec<Chunk>) -> FileEntry {
        FileEntry {
            name: name.into(),
            size: chunks.iter().map(|c| c.size as u64).sum(),
            flags: 0,
            sha: vec![sha; 20],
            chunks,
            link_target: None,
        }
    }

    fn sample() -> Manifest {
        Manifest {
            depot_id: 1006,
            gid: 123_456_789,
            creation_time: 1_700_000_000,
            files: vec![
                file("bin\\game.exe", 1, vec![chunk(1, 0, 100), chunk(2, 100, 50)]),
                FileEntry {
                    flags: flags::DIRECTORY,
                    ..file("data", 0, vec![])
                },
                FileEntry {
                    flags: flags::SYMLINK,
                    link_target: Some("bin/game.exe".into()),
                    ..file("game", 0, vec![])
                },
            ],
        }
    }

    #[test]
    fn round_trip_through_bytes() {
        let m = sample();
        assert_eq!(Manifest::parse(&m.to_bytes(), None).unwrap(), m);
        // Zipped, as the CDN serves it.
        let zipped = zip::build(&m.to_bytes(), true);
        assert_eq!(Manifest::parse(&zipped, None).unwrap(), m);
        assert_eq!(m.total_size(), 150);
    }

    #[test]
    fn decrypts_file_names() {
        let key = [5; 32];
        let m = sample();
        let encrypt = |s: &str| {
            let mut padded = s.as_bytes().to_vec();
            padded.push(0); // Steam's names carry a trailing NUL
            base64::engine::general_purpose::STANDARD.encode(symmetric_encrypt(&key, [8; 16], &padded))
        };

        // Build the wire form by hand: encrypted names, flag set.
        let payload = ContentManifestPayload {
            mappings: m
                .files
                .iter()
                .map(|f| FileMapping {
                    filename: Some(encrypt(&f.name)),
                    size: Some(f.size),
                    flags: Some(f.flags),
                    sha_content: Some(f.sha.clone()),
                    chunks: f
                        .chunks
                        .iter()
                        .rev() // out of order on purpose
                        .map(|c| ChunkData {
                            sha: Some(c.id.to_vec()),
                            crc: Some(c.crc),
                            offset: Some(c.offset),
                            cb_original: Some(c.size),
                            cb_compressed: Some(c.compressed),
                        })
                        .collect(),
                    linktarget: f.link_target.as_deref().map(encrypt),
                    ..Default::default()
                })
                .collect(),
        };
        let metadata = ContentManifestMetadata {
            depot_id: Some(m.depot_id),
            gid_manifest: Some(m.gid),
            creation_time: Some(m.creation_time),
            filenames_encrypted: Some(true),
            ..Default::default()
        };
        let mut wire = Vec::new();
        for (magic, body) in [
            (PAYLOAD_MAGIC, payload.encode_to_vec()),
            (METADATA_MAGIC, metadata.encode_to_vec()),
            (SIGNATURE_MAGIC, vec![1, 2, 3]),
        ] {
            wire.extend_from_slice(&magic.to_le_bytes());
            wire.extend_from_slice(&(body.len() as u32).to_le_bytes());
            wire.extend_from_slice(&body);
        }
        wire.extend_from_slice(&END_MAGIC.to_le_bytes());

        assert_eq!(Manifest::parse(&wire, Some(&key)).unwrap(), m);
        assert!(Manifest::parse(&wire, None).is_err());
        assert!(Manifest::parse(&wire, Some(&[6; 32])).is_err());
    }

    #[test]
    fn rejects_truncated() {
        let bytes = sample().to_bytes();
        assert!(Manifest::parse(&bytes[..bytes.len() / 2], None).is_err());
        assert!(Manifest::parse(&[0xAB, 0xCD, 0xEF, 0x01, 0, 0, 0, 0], None).is_err());
    }
}
