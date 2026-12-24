//! Payload paths for stopped torrents must come from their archived metadata.
//! Display names and RPC responses alone do not establish file ownership.
use super::{info_dictionary, safe_payload_path, BencodeParser};
use anyhow::{ensure, Context, Result};
use sha1::{Digest, Sha1};
use std::path::{Path, PathBuf};

pub struct Manifest {
    pub root: PathBuf,
    pub files: Vec<(PathBuf, u64)>,
}

impl Manifest {
    pub fn parse(base: &Path, hash: &str, bytes: &[u8]) -> Result<Self> {
        let raw = info_dictionary(bytes).context("Missing info dictionary")?;
        ensure!(
            hex::encode(Sha1::digest(raw)) == hash,
            "Archive info hash mismatch"
        );
        let info = BencodeParser::new(raw)
            .dictionary()
            .context("Invalid info dictionary")?;
        let name = info
            .get(b"name.utf-8".as_slice())
            .or_else(|| info.get(b"name".as_slice()))
            .context("Missing payload name")?;
        let root = component(base, &mut BencodeParser::new(name))?;
        let mut files = Vec::new();
        match (
            info.get(b"length".as_slice()),
            info.get(b"files".as_slice()),
        ) {
            (Some(len), None) => files.push((root.clone(), length(len)?)),
            (None, Some(list)) => {
                let mut list = BencodeParser::new(list);
                ensure!(list.advance() == Some(b'l'), "Invalid file list");
                while list.peek() != Some(b'e') {
                    let entry = list.dictionary().context("Invalid file entry")?;
                    let path = entry
                        .get(b"path.utf-8".as_slice())
                        .or_else(|| entry.get(b"path".as_slice()))
                        .context("Missing file path")?;
                    let mut parts = BencodeParser::new(path);
                    ensure!(parts.advance() == Some(b'l'), "Invalid file path");
                    let mut path = component(&root, &mut parts)?;
                    while parts.peek() != Some(b'e') {
                        path = component(&path, &mut parts)?;
                    }
                    let len = length(
                        entry
                            .get(b"length".as_slice())
                            .context("Missing file length")?,
                    )?;
                    files.push((path, len));
                }
                ensure!(!files.is_empty(), "Empty file list");
            }
            _ => anyhow::bail!("Ambiguous or missing torrent file list"),
        }
        Ok(Self { root, files })
    }
}

fn component(parent: &Path, parser: &mut BencodeParser<'_>) -> Result<PathBuf> {
    let name = std::str::from_utf8(
        parser
            .read_byte_string()
            .context("Missing path component")?,
    )?;
    safe_payload_path(parent, name).context("Unsafe torrent path component")
}

fn length(bytes: &[u8]) -> Result<u64> {
    let digits = bytes
        .strip_prefix(b"i")
        .and_then(|v| v.strip_suffix(b"e"))
        .context("Invalid file length")?;
    Ok(std::str::from_utf8(digits)?.parse()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::parse_torrent_info;

    #[test]
    fn refuse_mismatched_and_unsafe_manifests() {
        for raw in [
            &b"d4:infod6:lengthi1e4:name8:.torrentee"[..],
            b"d4:infod5:filesld6:lengthi1e4:pathl2:..1:xeee4:name3:diree",
            b"d4:infod5:filesld6:lengthi1e4:pathl3:a/beee4:name3:diree",
            b"d4:infod5:filesle4:name3:diree",
            b"d4:infod4:name3:diree",
        ] {
            let (hash, _) = parse_torrent_info(raw).unwrap();
            assert!(Manifest::parse(Path::new("base"), &hash, raw).is_err());
        }
        let single = b"d4:infod6:lengthi1e4:name3:fooee";
        let (hash, _) = parse_torrent_info(single).unwrap();
        assert!(Manifest::parse(Path::new("base"), "mismatch", single).is_err());
        let manifest = Manifest::parse(Path::new("base"), &hash, single).unwrap();
        assert_eq!(manifest.files, vec![(Path::new("base").join("foo"), 1)]);
    }
}
