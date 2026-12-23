use super::AppWorker;
use crate::rpc::DownloadStatus;
use crate::state::{archive_path, is_info_hash, manifest::Manifest, parse_torrent_info};
use anyhow::{ensure, Context, Result};
use std::collections::BTreeSet;
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::Path;
use std::time::Duration;

impl AppWorker {
    async fn live_handles(&self, hash: &str) -> Result<Vec<DownloadStatus>> {
        let client = &self.process_mgr.client;
        let (active, waiting) = tokio::try_join!(client.tell_active(), client.tell_waiting())?;
        Ok(active
            .into_iter()
            .chain(waiting)
            .filter(|item| item.torrent_key().as_deref() == Some(hash))
            .collect())
    }

    /// Removal can be asynchronous. Do not touch local data until aria2 has
    /// acknowledged removal and no active or waiting handles remain.
    pub(super) async fn detach_torrent(
        &mut self,
        hash: &str,
        manifest: Option<&Manifest>,
    ) -> Result<()> {
        let client = &self.process_mgr.client;
        let live = self.live_handles(hash).await?;
        if let Some(manifest) = manifest {
            for item in &live {
                let files = client.get_files(&item.gid).await?;
                ensure!(
                    files.len() == manifest.files.len()
                        && files
                            .iter()
                            .zip(&manifest.files)
                            .all(|(file, (path, len))| Path::new(&file.path) == path
                                && file.length == *len),
                    "aria2's files differ from the local archive. Use remove-only to keep files."
                );
            }
        }

        for item in &live {
            client
                .force_remove(&item.gid)
                .await
                .context("aria2 could not stop the download")?;
        }
        if !live.is_empty() {
            for attempt in 0..=20 {
                if self.live_handles(hash).await?.is_empty() {
                    break;
                }
                ensure!(
                    attempt < 20,
                    "aria2 still has this download open. Try again later."
                );
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        // A paused job can disappear outright. Only purge results that exist.
        for item in client.tell_stopped().await? {
            if item.torrent_key().as_deref() == Some(hash) {
                client.remove_download_result(&item.gid).await?;
            }
        }
        for item in live {
            self.pending_magnet_tags.remove(&item.gid);
        }
        self.pending_magnet_tags.remove(hash);
        Ok(())
    }

    pub(super) async fn delete_torrent(&mut self, hash: &str, delete_files: bool) -> Result<()> {
        let archive = if is_info_hash(hash) {
            Some(archive_path(&self.base_dir, hash)?)
        } else {
            None // unresolved magnet identified by GID
        };
        let mut manifest = None;
        if delete_files {
            let path = archive
                .as_ref()
                .context("No metadata yet. Choose remove-only.")?;
            let bytes = fs::read(path)
                .context("Cannot verify the file list. Choose remove-only to keep files.")?;
            let parsed = Manifest::parse(&self.base_dir, hash, &bytes)?;
            parsed.validate_files()?;
            manifest = Some(parsed);
        } else if let Some(path) = &archive {
            if path.try_exists()? {
                let bytes = fs::read(path)?;
                ensure!(
                    parse_torrent_info(&bytes).is_some_and(|(h, _)| h == hash),
                    "Refusing to remove mismatched metadata"
                );
            }
        }

        self.detach_torrent(hash, manifest.as_ref()).await?;
        if let Some(manifest) = manifest {
            manifest.remove_payload(hash)?;
        }

        // Retain the archive if persisting the removal fails, so the user can retry.
        let removed = self.state.torrents.remove(hash);
        let result = self.save_state_if_dirty().and_then(|()| {
            if let Some(path) = archive {
                remove_file(&path)?;
            }
            Ok(())
        });
        if let Err(e) = result {
            if let Some(meta) = removed {
                self.state.torrents.insert(hash.into(), meta);
                self.save_state_if_dirty()?;
            }
            return Err(e);
        }
        Ok(())
    }
}

impl Manifest {
    /// Validate the entire manifest before deleting the first file. Never
    /// traverse symlinks, junctions or other reparse points under the root.
    fn validate_files(&self) -> Result<()> {
        for (path, len) in &self.files {
            for entry in path.ancestors().take_while(|p| p.starts_with(&self.root)) {
                match fs::symlink_metadata(entry) {
                    Ok(meta) => {
                        #[cfg(windows)]
                        {
                            use std::os::windows::fs::MetadataExt;
                            ensure!(
                                meta.file_attributes() & 0x400 == 0,
                                "Refusing reparse point {entry:?}"
                            );
                        }
                        if entry == path {
                            ensure!(
                                meta.is_file() && meta.len() <= *len,
                                "Unexpected payload at {entry:?}"
                            );
                        } else {
                            ensure!(meta.is_dir(), "Unsafe payload directory {entry:?}");
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::NotFound => {}
                    Err(e) => return Err(e.into()),
                }
            }
        }
        Ok(())
    }

    fn remove_payload(&self, hash: &str) -> Result<()> {
        self.validate_files()?;
        let mut directories = BTreeSet::new();
        for (file, _) in &self.files {
            remove_file(file)?;
            directories.extend(
                file.ancestors()
                    .skip(1)
                    .take_while(|p| p.starts_with(&self.root)),
            );
        }
        // Children sort after their parents. Never recursively remove a directory.
        for dir in directories.into_iter().rev() {
            if let Err(e) = fs::remove_dir(dir) {
                if !matches!(e.kind(), ErrorKind::NotFound | ErrorKind::DirectoryNotEmpty) {
                    return Err(e).with_context(|| format!("Failed to remove {dir:?}"));
                }
            }
        }
        let mut control = self.root.as_os_str().to_owned();
        control.push(".aria2");
        let control = Path::new(&control);
        if control.symlink_metadata().is_ok_and(|m| m.is_file()) {
            // aria2 v1 control header: version, BitTorrent flag, 20-byte hash length and info hash.
            let mut header = [0; 30];
            if fs::File::open(control)?.read_exact(&mut header).is_ok()
                && header[..10] == [0, 1, 0, 0, 0, 1, 0, 0, 0, 20]
                && hex::encode(&header[10..]) == hash
            {
                remove_file(control)?;
            }
        }
        Ok(())
    }
}

fn remove_file(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        result => result.with_context(|| format!("Failed to remove {path:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn multi_file(root: &Path) -> (String, Manifest) {
        let raw = b"d4:infod5:filesld6:lengthi5e4:pathl3:oneeed6:lengthi5e4:pathl3:sub3:twoeee4:name4:packee";
        let (hash, _) = parse_torrent_info(raw).unwrap();
        let m = Manifest::parse(root, &hash, raw).unwrap();
        (hash, m)
    }

    #[test]
    fn remove_only_manifest_files_and_empty_directories() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let (hash, m) = multi_file(root);
        fs::create_dir_all(root.join("pack/sub")).unwrap();
        fs::write(root.join("pack/sub/two"), "part").unwrap();
        fs::write(root.join("pack/one"), "hello").unwrap();
        fs::write(root.join("pack/notes.txt"), "unrelated").unwrap();
        fs::write(root.join("pack.aria2"), "unrelated").unwrap();
        m.remove_payload(&hash).unwrap();
        assert!(!root.join("pack/one").exists());
        assert!(!root.join("pack/sub").exists());
        assert!(root.join("pack/notes.txt").exists());
        assert!(root.join("pack.aria2").exists());
    }

    #[cfg(unix)]
    #[test]
    fn symlink_in_second_path_aborts_before_first_removal() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let (hash, m) = multi_file(root);
        fs::create_dir(root.join("pack")).unwrap();
        fs::write(root.join("pack/one"), "hello").unwrap();
        fs::write(root.join("two"), "other").unwrap();
        std::os::unix::fs::symlink(root, root.join("pack/sub")).unwrap();
        assert!(m.remove_payload(&hash).is_err());
        assert!(root.join("pack/one").exists());
        assert!(root.join("two").exists());
    }
}
