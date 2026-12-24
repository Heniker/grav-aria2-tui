use super::*;
use crate::app::TorrentStatus;
use crate::state::{archive_path, archive_torrent, parse_torrent_info, TorrentMetadata};
use serde_json::json;
use std::fs;
use std::path::Path;
use tokio::sync::mpsc;

// Private torrent for five bytes ("hello"), with only a loopback tracker.
const TORRENT: &[u8] = b"d8:announce24:http://127.0.0.1:1/testx4:infod6:lengthi5e4:name5:hello12:piece lengthi16384e6:pieces20:\xaa\xf4\xc6\x1d\xdc\xc5\xe8\xa2\xda\xbe\xde\x0f\x3b\x48\x2c\xd9\xae\xa9\x43\x4d7:privatei1eee";

async fn worker(dir: &Path) -> (AppWorker, Receiver<WorkerMessage>) {
    let (mgr, _) = crate::process::test_daemon(dir).await;
    let state = AppStateStorage::load(dir).unwrap();
    let (_, actions) = mpsc::channel(8);
    let (tx, rx) = mpsc::channel(8);
    (AppWorker::new(dir.into(), mgr, state, actions, tx), rx)
}

fn assert_no_loose_torrents(root: &Path) {
    for entry in fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        assert!(
            !path.is_file() || path.extension().is_none_or(|ext| ext != "torrent"),
            "Unexpected upload copy: {path:?}"
        );
    }
}

#[tokio::test]
async fn add_restart_recheck_and_remove_without_loose_metadata() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("download folder");
    fs::create_dir(&root).unwrap();
    let src = tmp.path().join("original.torrent");
    fs::write(&src, TORRENT).unwrap();
    let (hash, _) = parse_torrent_info(TORRENT).unwrap();
    let archive = archive_path(&root, &hash).unwrap();

    let (mut w, mut messages) = worker(&root).await;
    w.apply_global_limits_to_aria2().await.unwrap();
    let opts = w.process_mgr.client.get_global_option().await.unwrap();
    w.add_torrent_path(src.to_str().unwrap(), vec!["local".into()])
        .await
        .unwrap();
    assert!(
        matches!(messages.recv().await, Some(WorkerMessage::FilesLoaded { files, .. })
        if files.len() == 1 && files[0].selected && files[0].length == 5)
    );
    assert_eq!(fs::read(&archive).unwrap(), TORRENT);
    assert_no_loose_torrents(&root);
    let updated = w.process_mgr.client.get_global_option().await.unwrap();
    assert_eq!(
        opts["rpc-save-upload-metadata"],
        updated["rpc-save-upload-metadata"]
    );
    assert_eq!(updated["bt-save-metadata"], "true");

    // Another client added a paused HTTP job. It must never become a magnet row.
    let http = w
        .process_mgr
        .client
        .add_uri(
            vec!["http://127.0.0.1:1/example.txt".into()],
            json!({"pause":"true"}),
        )
        .await
        .unwrap();
    w.sync_aria2_and_state().await.unwrap();
    assert!(
        matches!(messages.recv().await, Some(WorkerMessage::SyncUpdate {items, rpc_connected: true, ..})
        if items.len() == 1 && items[0].status == TorrentStatus::SelectFiles)
    );
    assert_eq!(
        w.process_mgr
            .client
            .tell_status(&http)
            .await
            .unwrap()
            .status,
        "paused"
    );

    w.apply_file_selection(&hash, "1").await.unwrap();
    w.save_state_if_dirty().unwrap();
    w.process_mgr.shutdown().await;
    assert_no_loose_torrents(&root);

    let (mut w, _messages) = worker(&root).await;
    assert_eq!(w.state.torrents[&hash].tags, ["local"]);
    assert_eq!(w.state.torrents[&hash].selected_files, "1");
    w.batch_start(vec![hash.clone()]).await.unwrap();
    assert_no_loose_torrents(&root);
    w.verify_recheck(&hash).await.unwrap();
    assert_no_loose_torrents(&root);
    w.delete_torrent(&hash, true).await.unwrap();
    assert!(AppStateStorage::load(&root).unwrap().torrents.is_empty());
    assert!(!archive.exists());
    assert!(!root.join("hello").exists());
    assert!(!root.join("hello.aria2").exists());
    assert_eq!(fs::read(src).unwrap(), TORRENT);
    w.process_mgr.shutdown().await;
}

#[tokio::test]
async fn disconnected_daemon_prevents_local_deletion() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let (mut w, _messages) = worker(root).await;
    let (hash, name) = parse_torrent_info(TORRENT).unwrap();
    let entry = TorrentMetadata::new(&hash, &name, vec![], &w.state.global_limits);
    archive_torrent(TORRENT, root, &hash).unwrap();
    w.state.torrents.insert(hash.clone(), entry);
    w.save_state_if_dirty().unwrap();
    fs::write(root.join(&name), b"hello").unwrap();
    w.process_mgr.shutdown().await;

    for delete_files in [true, false] {
        assert!(w.delete_torrent(&hash, delete_files).await.is_err());
        assert_eq!(fs::read(root.join(&name)).unwrap(), b"hello");
        assert_eq!(
            fs::read(archive_path(root, &hash).unwrap()).unwrap(),
            TORRENT
        );
        assert!(w.state.torrents.contains_key(&hash));
        assert_eq!(AppStateStorage::load(root).unwrap(), w.state);
    }
}

#[tokio::test]
async fn cached_magnet_waits_for_selection_without_an_upload_copy() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let (mut w, mut messages) = worker(root).await;
    let (hash, _) = parse_torrent_info(TORRENT).unwrap();
    fs::write(root.join(format!("{hash}.torrent")), TORRENT).unwrap();
    let uri = format!("magnet:?xt=urn:btih:{hash}");
    w.add_torrent_magnet(&uri, vec!["cached".into()])
        .await
        .unwrap();
    assert!(
        matches!(messages.recv().await, Some(WorkerMessage::FilesLoaded { info_hash, .. }) if info_hash == hash)
    );
    assert_eq!(
        w.find_live_download(&hash).await.unwrap().unwrap().status,
        "paused"
    );
    assert_eq!(w.state.torrents[&hash].tags, ["cached"]);
    assert_no_loose_torrents(root);
    assert_eq!(
        fs::read(archive_path(root, &hash).unwrap()).unwrap(),
        TORRENT
    );
    w.delete_torrent(&hash, false).await.unwrap();
    assert!(!archive_path(root, &hash).unwrap().exists());
    w.process_mgr.shutdown().await;
}

#[tokio::test]
async fn failed_save_is_visible_and_retried_on_shutdown() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let (mut w, mut messages) = worker(root).await;
    let (tx, rx) = mpsc::channel(4);
    w.action_rx = rx;
    let archive = AppStateStorage::torrent_meta_dir(root);
    let offline = root.join("offline");
    fs::rename(&archive, &offline).unwrap();
    w.state.global_limits.default_seed_ratio = "3.0".into();
    let task = tokio::spawn(w.run());
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let WorkerMessage::ShowMessage {
                message, is_error, ..
            } = messages.recv().await.unwrap()
            {
                assert!(is_error && message.contains("state.json"), "{message}");
                break;
            }
        }
    })
    .await
    .unwrap();
    fs::rename(offline, archive).unwrap();
    drop(tx);
    task.await.unwrap().unwrap();
    assert_eq!(
        AppStateStorage::load(root)
            .unwrap()
            .global_limits
            .default_seed_ratio,
        "3.0"
    );
}
