//! End-to-end tests: a real server on a real socket, driven by the real client.
//!
//! These are the tests that would catch a protocol change breaking backup or
//! restore, which unit tests on either side cannot.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use easybackup_core::backup::{self, BackupOptions};
use easybackup_core::chunker::ChunkConfig;
use easybackup_core::client::Client;
use easybackup_core::pattern::PatternSet;
use easybackup_core::restore::{self, RestoreOptions};
use easybackup_server::api::{self, AppState};
use easybackup_server::auth::Auth;
use easybackup_server::store::Store;

const TOKEN: &str = "test-token";

/// A running server, torn down when the test ends.
struct TestServer {
    address: SocketAddr,
    _data: tempfile::TempDir,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl TestServer {
    fn start() -> Self {
        Self::start_with_web(true)
    }

    fn start_with_web(serve_web: bool) -> Self {
        let data = tempfile::tempdir().expect("temp dir");
        let store = Store::open(data.path()).expect("open store");
        let state = AppState {
            store: Arc::new(store),
            auth: Arc::new(Auth::new([TOKEN.to_string()])),
            max_chunk_bytes: 8 * 1024 * 1024,
            serve_web,
        };

        let (address_tx, address_rx) = std::sync::mpsc::channel();
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();

        let thread = std::thread::spawn(move || {
            let runtime =
                tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("runtime");
            runtime.block_on(async move {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
                address_tx.send(listener.local_addr().expect("local addr")).expect("send address");
                axum::serve(listener, api::router(state))
                    .with_graceful_shutdown(async {
                        let _ = shutdown_rx.await;
                    })
                    .await
                    .expect("serve");
            });
        });

        let address = address_rx.recv().expect("server address");
        Self { address, _data: data, shutdown: Some(shutdown_tx), thread: Some(thread) }
    }

    fn client(&self) -> Client {
        Client::new(&format!("http://{}", self.address), Some(TOKEN.to_string())).expect("client")
    }

    fn client_with_token(&self, token: Option<&str>) -> Client {
        Client::new(&format!("http://{}", self.address), token.map(str::to_string)).expect("client")
    }

    /// A raw request, for checking status codes and headers the typed client hides.
    fn raw(&self, path: &str, token: Option<&str>) -> ureq::http::Response<ureq::Body> {
        let mut request = ureq::get(format!("http://{}{path}", self.address))
            .config()
            .http_status_as_error(false)
            .build();
        if let Some(token) = token {
            request = request.header("Authorization", format!("Bearer {token}"));
        }
        request.call().expect("request")
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// A source tree with a bit of everything: nested directories, a file large
/// enough to span several chunks, repeated content that must deduplicate, and
/// something the excludes should drop.
fn make_source() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("temp dir");
    let root = dir.path();

    std::fs::create_dir_all(root.join("nested/deeper")).unwrap();
    std::fs::write(root.join("hello.txt"), b"hello easybackup").unwrap();
    std::fs::write(root.join("nested/note.md"), b"# notes\n").unwrap();
    std::fs::write(root.join("nested/deeper/empty.txt"), b"").unwrap();
    std::fs::write(root.join("scratch.tmp"), b"should not be stored").unwrap();

    let block = b"repeating block of bytes; ".repeat(4096);
    std::fs::write(root.join("big.bin"), &block).unwrap();
    // Same contents under a different name: must cost nothing extra to store.
    std::fs::write(root.join("nested/copy.bin"), &block).unwrap();

    #[cfg(unix)]
    std::os::unix::fs::symlink("hello.txt", root.join("link.txt")).unwrap();

    dir
}

fn options(repo: &str, source: &Path) -> BackupOptions {
    BackupOptions {
        repo: repo.to_string(),
        source: source.to_path_buf(),
        tags: vec!["test".into()],
        excludes: PatternSet::new(["*.tmp"]),
        follow_symlinks: false,
        // Small chunks so a modest test file still exercises chunk boundaries.
        chunking: ChunkConfig::new(1024, 4096, 16 * 1024),
        dry_run: false,
    }
}

/// Every path in a tree with what is at it, for comparing source and restore.
fn describe_tree(root: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut queue = vec![root.to_path_buf()];
    while let Some(dir) = queue.pop() {
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            let relative = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            let metadata = std::fs::symlink_metadata(&path).unwrap();

            if metadata.file_type().is_symlink() {
                let target = std::fs::read_link(&path).unwrap();
                out.insert(relative, format!("symlink -> {}", target.display()));
            } else if metadata.is_dir() {
                out.insert(relative, "dir".to_string());
                queue.push(path);
            } else {
                let contents = std::fs::read(&path).unwrap();
                out.insert(relative, format!("file {}", blake3::hash(&contents).to_hex()));
            }
        }
    }
    out
}

#[test]
fn backup_then_restore_reproduces_the_tree() {
    let server = TestServer::start();
    let client = server.client();
    let source = make_source();
    let target = tempfile::tempdir().unwrap();

    let outcome =
        backup::backup(&client, &options("laptop", source.path()), &mut |_| {}).expect("backup");
    assert!(outcome.warnings.is_empty(), "unexpected warnings: {:?}", outcome.warnings);

    let stats = &outcome.summary.stats;
    assert_eq!(stats.files, 5, "four regular files plus the empty one");
    assert_eq!(stats.dirs, 2);
    assert!(stats.chunks > stats.unique_chunks, "the duplicated file should share chunks");
    #[cfg(unix)]
    assert_eq!(stats.symlinks, 1);

    let restore_options = RestoreOptions::new("laptop", &outcome.summary.id, target.path());
    let restored = restore::restore(&client, &restore_options, &mut |_| {}).expect("restore");
    assert!(restored.warnings.is_empty(), "unexpected warnings: {:?}", restored.warnings);

    let mut expected = describe_tree(source.path());
    expected.remove("scratch.tmp").expect("the excluded file exists in the source");
    assert_eq!(describe_tree(target.path()), expected);
}

#[test]
fn a_second_backup_uploads_nothing_new() {
    let server = TestServer::start();
    let client = server.client();
    let source = make_source();

    let first = backup::backup(&client, &options("laptop", source.path()), &mut |_| {}).unwrap();
    assert!(first.summary.stats.uploaded_bytes > 0);

    let second = backup::backup(&client, &options("laptop", source.path()), &mut |_| {}).unwrap();
    assert_eq!(
        second.summary.stats.uploaded_bytes, 0,
        "unchanged files should not be uploaded twice"
    );
    assert_eq!(second.summary.stats.total_bytes, first.summary.stats.total_bytes);

    let snapshots = client.snapshots(Some("laptop")).unwrap();
    assert_eq!(snapshots.len(), 2);
    assert_eq!(snapshots[0].id, second.summary.id, "newest first");
}

#[test]
fn an_edited_file_reuses_the_chunks_that_did_not_change() {
    let server = TestServer::start();
    let client = server.client();
    let source = tempfile::tempdir().unwrap();
    let path = source.path().join("data.bin");

    let mut contents: Vec<u8> = (0..200_000u32).flat_map(|n| n.to_le_bytes()).collect();
    std::fs::write(&path, &contents).unwrap();
    let first = backup::backup(&client, &options("laptop", source.path()), &mut |_| {}).unwrap();

    // Change a few bytes near the front; content-defined chunking should keep
    // the rest of the file deduplicated against the first snapshot.
    contents.splice(64..64, *b"an inserted run of bytes");
    std::fs::write(&path, &contents).unwrap();
    let second = backup::backup(&client, &options("laptop", source.path()), &mut |_| {}).unwrap();

    assert!(
        second.summary.stats.uploaded_bytes < first.summary.stats.uploaded_bytes / 4,
        "expected a small delta, uploaded {} of {}",
        second.summary.stats.uploaded_bytes,
        first.summary.stats.uploaded_bytes
    );
}

#[test]
fn restore_leaves_existing_files_alone_unless_told_otherwise() {
    let server = TestServer::start();
    let client = server.client();
    let source = make_source();
    let target = tempfile::tempdir().unwrap();

    let outcome = backup::backup(&client, &options("laptop", source.path()), &mut |_| {}).unwrap();

    let mut restore_options = RestoreOptions::new("laptop", &outcome.summary.id, target.path());
    restore::restore(&client, &restore_options, &mut |_| {}).unwrap();

    std::fs::write(target.path().join("hello.txt"), b"edited since the restore").unwrap();

    let again = restore::restore(&client, &restore_options, &mut |_| {}).unwrap();
    assert!(again.skipped > 0);
    assert_eq!(
        std::fs::read(target.path().join("hello.txt")).unwrap(),
        b"edited since the restore",
        "an existing file must not be clobbered by default"
    );

    restore_options.overwrite = true;
    restore::restore(&client, &restore_options, &mut |_| {}).unwrap();
    assert_eq!(
        std::fs::read(target.path().join("hello.txt")).unwrap(),
        b"hello easybackup",
        "--force should restore the stored contents"
    );
}

#[test]
fn only_matching_paths_are_restored_when_a_filter_is_given() {
    let server = TestServer::start();
    let client = server.client();
    let source = make_source();
    let target = tempfile::tempdir().unwrap();

    let outcome = backup::backup(&client, &options("laptop", source.path()), &mut |_| {}).unwrap();
    let mut restore_options = RestoreOptions::new("laptop", &outcome.summary.id, target.path());
    restore_options.include = PatternSet::new(["*.md"]);

    let restored = restore::restore(&client, &restore_options, &mut |_| {}).unwrap();
    assert_eq!(restored.files, 1);
    assert!(target.path().join("nested/note.md").exists());
    assert!(!target.path().join("hello.txt").exists());
}

#[test]
fn a_verified_snapshot_reports_no_missing_chunks() {
    let server = TestServer::start();
    let client = server.client();
    let source = make_source();

    let outcome = backup::backup(&client, &options("laptop", source.path()), &mut |_| {}).unwrap();
    let snapshot = client.snapshot("laptop", &outcome.summary.id).unwrap();
    assert!(backup::verify(&client, &snapshot).unwrap().is_empty());
}

#[test]
fn forgetting_a_snapshot_removes_it() {
    let server = TestServer::start();
    let client = server.client();
    let source = make_source();

    let outcome = backup::backup(&client, &options("laptop", source.path()), &mut |_| {}).unwrap();
    client.delete_snapshot("laptop", &outcome.summary.id).unwrap();

    assert!(client.snapshots(Some("laptop")).unwrap().is_empty());
    assert!(client.snapshot("laptop", &outcome.summary.id).is_err());
}

#[test]
fn requests_without_a_valid_token_are_refused() {
    let server = TestServer::start();

    for token in [None, Some("wrong-token")] {
        let client = server.client_with_token(token);
        let error = client.snapshots(None).expect_err("should be rejected");
        assert!(
            matches!(error, easybackup_core::Error::Server { status: 401, .. }),
            "unexpected error for {token:?}: {error}"
        );
    }

    // The info endpoint stays open so health checks work without a token.
    let info = server.client_with_token(None).info().expect("info is public");
    assert!(info.auth_required);
}

#[test]
fn a_chunk_uploaded_under_the_wrong_address_is_rejected() {
    let server = TestServer::start();
    let client = server.client();

    let hash = blake3::hash(b"the real contents").to_hex().to_string();
    let error = client.put_chunk(&hash, b"different contents").expect_err("should be rejected");
    assert!(
        matches!(error, easybackup_core::Error::Server { status: 400, .. }),
        "unexpected error: {error}"
    );
}

#[test]
fn a_manifest_cannot_write_outside_the_restore_target() {
    let server = TestServer::start();
    let client = server.client();
    let source = make_source();
    let target = tempfile::tempdir().unwrap();

    let outcome = backup::backup(&client, &options("laptop", source.path()), &mut |_| {}).unwrap();
    let mut snapshot = client.snapshot("laptop", &outcome.summary.id).unwrap();

    // Pretend the server handed back a manifest that tries to escape.
    snapshot.entries[0].path = "../escaped.txt".into();
    let restore_options = RestoreOptions::new("laptop", &snapshot.id, target.path());
    let result = restore::restore_manifest(&client, &snapshot, &restore_options, &mut |_| {});

    assert!(result.is_err(), "a traversing manifest must be refused");
    let escaped: PathBuf = target.path().parent().unwrap().join("escaped.txt");
    assert!(!escaped.exists(), "nothing may be written outside the target");
}

#[test]
fn a_dry_run_stores_nothing() {
    let server = TestServer::start();
    let client = server.client();
    let source = make_source();

    let mut dry = options("laptop", source.path());
    dry.dry_run = true;
    let outcome = backup::backup(&client, &dry, &mut |_| {}).unwrap();

    assert_eq!(outcome.summary.id, "dry-run");
    assert_eq!(outcome.summary.stats.uploaded_bytes, 0);
    assert!(outcome.summary.stats.total_bytes > 0, "it still measures the tree");
    assert!(client.repos().unwrap().is_empty(), "no repository should have been created");
    assert_eq!(client.stats().unwrap().objects, 0);
}

#[test]
fn a_skipped_file_keeps_its_own_metadata() {
    let server = TestServer::start();
    let client = server.client();
    let source = make_source();
    let target = tempfile::tempdir().unwrap();

    let outcome = backup::backup(&client, &options("laptop", source.path()), &mut |_| {}).unwrap();
    let restore_options = RestoreOptions::new("laptop", &outcome.summary.id, target.path());
    restore::restore(&client, &restore_options, &mut |_| {}).unwrap();

    // Pretend the file has been in use since the restore.
    let path = target.path().join("hello.txt");
    let marker = filetime::FileTime::from_unix_time(1_000_000_000, 0);
    filetime::set_file_mtime(&path, marker).unwrap();

    restore::restore(&client, &restore_options, &mut |_| {}).unwrap();

    let after = filetime::FileTime::from_last_modification_time(&std::fs::metadata(&path).unwrap());
    assert_eq!(
        after, marker,
        "a file the restore declined to overwrite must not have its timestamps rewritten"
    );
}

#[test]
fn a_single_file_can_be_backed_up_on_its_own() {
    let server = TestServer::start();
    let client = server.client();
    let source = make_source();
    let target = tempfile::tempdir().unwrap();

    let outcome =
        backup::backup(&client, &options("laptop", &source.path().join("hello.txt")), &mut |_| {})
            .unwrap();
    assert_eq!(outcome.summary.stats.files, 1);
    assert_eq!(outcome.summary.stats.dirs, 0);

    let restore_options = RestoreOptions::new("laptop", &outcome.summary.id, target.path());
    restore::restore(&client, &restore_options, &mut |_| {}).unwrap();
    assert_eq!(std::fs::read(target.path().join("hello.txt")).unwrap(), b"hello easybackup");
}

#[cfg(unix)]
#[test]
fn following_symlinks_stores_what_they_point_at() {
    let server = TestServer::start();
    let client = server.client();
    let source = make_source();
    let target = tempfile::tempdir().unwrap();

    let mut options = options("laptop", source.path());
    options.follow_symlinks = true;
    let outcome = backup::backup(&client, &options, &mut |_| {}).unwrap();
    assert_eq!(outcome.summary.stats.symlinks, 0, "the link should have been resolved");

    let restore_options = RestoreOptions::new("laptop", &outcome.summary.id, target.path());
    restore::restore(&client, &restore_options, &mut |_| {}).unwrap();

    let link = target.path().join("link.txt");
    assert!(!std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
    assert_eq!(std::fs::read(&link).unwrap(), b"hello easybackup");
}

#[test]
fn the_web_interface_is_served_from_the_binary() {
    let server = TestServer::start();

    let mut page = server.raw("/", None);
    assert_eq!(page.status(), 200);
    assert!(
        page.headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .starts_with("text/html"),
        "the page should be served as HTML"
    );
    let body = page.body_mut().read_to_string().unwrap();
    assert!(body.contains("EasyBackup"), "the page should name the product");
    assert!(body.contains("/app.js"), "the page should load its script");

    assert_eq!(server.raw("/app.js", None).status(), 200);
    assert_eq!(server.raw("/styles.css", None).status(), 200);
}

#[test]
fn the_web_interface_can_be_turned_off() {
    let server = TestServer::start_with_web(false);

    let mut page = server.raw("/", None);
    assert_eq!(page.status(), 200);
    let body = page.body_mut().read_to_string().unwrap();
    assert!(body.contains("disabled"), "it should say the interface is off: {body}");
    assert!(!body.contains("<html"), "no page should be served");

    // Turning the interface off must not touch the API.
    assert_eq!(server.raw("/v1/info", None).status(), 200);
}

#[test]
fn a_file_can_be_downloaded_from_a_snapshot() {
    let server = TestServer::start();
    let client = server.client();
    let source = make_source();

    let outcome = backup::backup(&client, &options("laptop", source.path()), &mut |_| {}).unwrap();

    // A small file, and one that spans several chunks.
    let small = client.download_file("laptop", &outcome.summary.id, "hello.txt").unwrap();
    assert_eq!(small, b"hello easybackup");

    let big = client.download_file("laptop", &outcome.summary.id, "big.bin").unwrap();
    assert_eq!(big, std::fs::read(source.path().join("big.bin")).unwrap());
}

#[test]
fn downloads_name_the_file_and_refuse_anything_that_is_not_one() {
    let server = TestServer::start();
    let client = server.client();
    let source = make_source();
    let outcome = backup::backup(&client, &options("laptop", source.path()), &mut |_| {}).unwrap();

    let path = format!("/v1/repos/laptop/snapshots/{}/file?path=", outcome.summary.id);
    let response = server.raw(&format!("{path}nested%2Fnote.md"), Some(TOKEN));
    assert_eq!(response.status(), 200);
    let disposition = response
        .headers()
        .get("content-disposition")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    assert!(disposition.contains("note.md"), "unexpected disposition: {disposition}");
    assert_eq!(
        response.headers().get("content-length").and_then(|v| v.to_str().ok()),
        Some("8"),
        "the length should be known up front"
    );

    // Directories and paths that are not in the manifest are not downloads.
    assert_eq!(server.raw(&format!("{path}nested"), Some(TOKEN)).status(), 400);
    assert_eq!(server.raw(&format!("{path}..%2Fetc%2Fpasswd"), Some(TOKEN)).status(), 404);
    assert_eq!(server.raw(&format!("{path}scratch.tmp"), Some(TOKEN)).status(), 404);

    // And the endpoint is behind the token like everything else.
    assert_eq!(server.raw(&format!("{path}hello.txt"), None).status(), 401);
}
