//! End-to-end tests: a real server on a real socket, driven by the real client.
//!
//! These are the tests that would catch a protocol change breaking backup or
//! restore, which unit tests on either side cannot.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use easybackup_core::Error;
use easybackup_core::agent::{self, ClientFiles, Log, State};
use easybackup_core::backup::{self, BackupOptions};
use easybackup_core::chunker::ChunkConfig;
use easybackup_core::client::{Client, Trust};
use easybackup_core::config::{BackupJob, ClientConfig};
use easybackup_core::pattern::PatternSet;
use easybackup_core::protocol::{
    FailureReport, Health, History, IdentityKind, NewClientResponse, RegisterRequest,
};
use easybackup_core::restore::{self, RestoreOptions};
use easybackup_server::alerts::Alerts;
use easybackup_server::api::{self, AppState};
use easybackup_server::auth::Auth;
use easybackup_server::mail::Mailer;
use easybackup_server::serve::serve;
use easybackup_server::store::Store;
use easybackup_server::tls::ServerTls;

const TOKEN: &str = "test-token";

/// A running server, torn down when the test ends.
struct TestServer {
    address: SocketAddr,
    tls: Option<ServerTls>,
    auth: Arc<Auth>,
    store: Arc<Store>,
    mail: Arc<Mailer>,
    data: tempfile::TempDir,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl TestServer {
    fn start() -> Self {
        Self::start_with(true, false)
    }

    fn start_with(serve_web: bool, secure: bool) -> Self {
        Self::start_with_tokens(serve_web, secure, &[TOKEN])
    }

    fn start_with_tokens(serve_web: bool, secure: bool, tokens: &[&str]) -> Self {
        let data = tempfile::tempdir().expect("temp dir");
        let tls = secure.then(|| ServerTls::load_or_generate(data.path()).expect("certificate"));
        let auth = Arc::new(Auth::new(data.path(), tokens.iter().map(ToString::to_string), false));
        let store = Arc::new(Store::open(data.path()).expect("open store"));
        let mail = Arc::new(Mailer::new(data.path()));
        let state = AppState {
            store: store.clone(),
            auth: auth.clone(),
            mail: mail.clone(),
            max_chunk_bytes: 8 * 1024 * 1024,
            serve_web,
            secure,
            fingerprint: tls.as_ref().map(|tls| tls.fingerprint.to_string()),
        };

        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("local addr");

        let server_tls = tls.clone();
        let thread = std::thread::spawn(move || {
            let runtime =
                tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("runtime");
            let shutdown = async {
                let _ = shutdown_rx.await;
            };
            runtime
                .block_on(serve(listener, api::router(state), server_tls.as_ref(), shutdown))
                .expect("serve");
        });

        Self {
            address,
            tls,
            auth,
            store,
            mail,
            data,
            shutdown: Some(shutdown_tx),
            thread: Some(thread),
        }
    }

    fn https_client(&self, trust: Trust) -> Client {
        Client::with_trust(&format!("https://{}", self.address), Some(TOKEN.into()), trust)
            .expect("client")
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
fn a_damaged_file_is_found_and_the_next_backup_repairs_it() {
    let server = TestServer::start();
    let client = server.client();
    let source = tempfile::tempdir().unwrap();
    std::fs::write(source.path().join("a.txt"), b"the only file").unwrap();
    let back_up = || backup::backup(&client, &options("laptop", source.path()), &mut |_| {});
    let id = back_up().unwrap().summary.id;
    let snapshot = client.snapshot("laptop", &id).unwrap();
    let hash = snapshot.chunk_hashes().next().unwrap().to_string();

    let object = server.data.path().join("objects").join(&hash[..2]).join(&hash);
    std::fs::write(&object, b"the only filf").unwrap();
    assert_eq!(backup::verify(&client, &snapshot).unwrap(), std::slice::from_ref(&hash));

    back_up().unwrap();
    assert!(backup::verify(&client, &snapshot).unwrap().is_empty(), "the old one works again too");
    let target = tempfile::tempdir().unwrap();
    let restored =
        restore::restore(&client, &RestoreOptions::new("laptop", &id, target.path()), &mut |_| {})
            .unwrap();
    assert!(restored.warnings.is_empty());
    assert_eq!(std::fs::read(target.path().join("a.txt")).unwrap(), b"the only file");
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
fn a_restore_that_fails_leaves_the_existing_file_alone() {
    let server = TestServer::start();
    let client = server.client();
    let source = tempfile::tempdir().unwrap();
    // Longer names leave no room for a temporary one made from them.
    let long = "n".repeat(250);
    std::fs::write(source.path().join("a.txt"), b"stored").unwrap();
    std::fs::write(source.path().join(&long), b"another").unwrap();
    let id =
        backup::backup(&client, &options("laptop", source.path()), &mut |_| {}).unwrap().summary.id;
    let hash = blake3::hash(b"stored").to_hex().to_string();
    std::fs::remove_file(server.data.path().join("objects").join(&hash[..2]).join(&hash)).unwrap();

    let target = tempfile::tempdir().unwrap();
    std::fs::write(target.path().join("a.txt"), b"what I have").unwrap();
    let mut restore_options = RestoreOptions::new("laptop", &id, target.path());
    restore_options.overwrite = true;
    let restored = restore::restore(&client, &restore_options, &mut |_| {}).unwrap();

    assert_eq!((restored.files, restored.failed), (1, 1), "{:?}", restored.warnings);
    assert_eq!(std::fs::read(target.path().join("a.txt")).unwrap(), b"what I have");
    assert_eq!(std::fs::read(target.path().join(&long)).unwrap(), b"another");
    assert_eq!(std::fs::read_dir(target.path()).unwrap().count(), 2, "and nothing half done");
}

#[cfg(unix)]
#[test]
fn a_restore_does_not_follow_links_out_of_its_target() {
    let server = TestServer::start();
    let client = server.client();
    let source = tempfile::tempdir().unwrap();
    std::fs::create_dir(source.path().join("sub")).unwrap();
    std::fs::write(source.path().join("sub/file"), b"contents").unwrap();
    let id =
        backup::backup(&client, &options("laptop", source.path()), &mut |_| {}).unwrap().summary.id;
    let snapshot = client.snapshot("laptop", &id).unwrap();
    let outside = tempfile::tempdir().unwrap();

    // One that is in the target already.
    let target = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(outside.path(), target.path().join("sub")).unwrap();
    let mut restore_options = RestoreOptions::new("laptop", &id, target.path());
    restore_options.overwrite = true;
    let _ = restore::restore_manifest(&client, &snapshot, &restore_options, &mut |_| {});
    assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);

    // One that a hostile snapshot brings along.
    let mut hostile = snapshot.clone();
    let folder = hostile.entries.iter_mut().find(|entry| entry.path == "sub").unwrap();
    folder.kind = easybackup_core::manifest::EntryKind::Symlink;
    folder.target = Some(outside.path().display().to_string());
    let target = tempfile::tempdir().unwrap();
    restore_options.target = target.path().to_path_buf();
    let _ = restore::restore_manifest(&client, &hostile, &restore_options, &mut |_| {});
    assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
}

#[test]
fn naming_a_folder_restores_what_is_in_it() {
    let server = TestServer::start();
    let client = server.client();
    let source = make_source();
    let target = tempfile::tempdir().unwrap();
    let outcome = backup::backup(&client, &options("laptop", source.path()), &mut |_| {}).unwrap();

    let mut restore_options = RestoreOptions::new("laptop", &outcome.summary.id, target.path());
    restore_options.include = PatternSet::new(["nested"]);
    restore::restore(&client, &restore_options, &mut |_| {}).unwrap();
    assert!(target.path().join("nested/deeper/empty.txt").exists());
    assert!(!target.path().join("hello.txt").exists());

    restore_options.include = PatternSet::new(["nowhere"]);
    let error = restore::restore(&client, &restore_options, &mut |_| {}).unwrap_err();
    assert!(error.to_string().contains("matches"), "{error}");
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
    assert_eq!(outcome.summary.file.as_deref(), Some("hello.txt"));
    assert!(outcome.summary.source().ends_with("hello.txt"));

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
    assert_eq!(server.raw("/charts.js", None).status(), 200);
    assert_eq!(server.raw("/styles.css", None).status(), 200);
}

#[test]
fn the_web_interface_can_be_turned_off() {
    let server = TestServer::start_with(false, false);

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

// ---- the secure connection --------------------------------------------------

#[test]
fn a_pinned_certificate_carries_a_whole_backup_and_restore() {
    let server = TestServer::start_with(true, true);
    let fingerprint = server.tls.as_ref().unwrap().fingerprint;
    let client = server.https_client(Trust { fingerprint: Some(fingerprint), ..Trust::default() });
    let source = make_source();
    let target = tempfile::tempdir().unwrap();

    let outcome =
        backup::backup(&client, &options("laptop", source.path()), &mut |_| {}).expect("backup");
    let restore_options = RestoreOptions::new("laptop", &outcome.summary.id, target.path());
    restore::restore(&client, &restore_options, &mut |_| {}).expect("restore");

    let mut expected = describe_tree(source.path());
    expected.remove("scratch.tmp");
    assert_eq!(describe_tree(target.path()), expected);
}

#[test]
fn a_certificate_nobody_vouched_for_is_refused() {
    let server = TestServer::start_with(true, true);
    let presented = server.tls.as_ref().unwrap().fingerprint;

    // Not pinned, and not signed by a public authority.
    match server.https_client(Trust::default()).info() {
        Err(Error::UntrustedServer { fingerprint, pinned: None, .. }) => {
            assert_eq!(fingerprint, presented, "the error names what to compare");
        }
        other => panic!("expected the server to be refused, got {other:?}"),
    }

    // Pinned to a different server's certificate.
    let elsewhere = tempfile::tempdir().unwrap();
    let other = ServerTls::load_or_generate(elsewhere.path()).unwrap().fingerprint;
    let client = server.https_client(Trust { fingerprint: Some(other), ..Trust::default() });
    match client.info() {
        Err(Error::UntrustedServer { pinned: Some(pinned), .. }) => assert_eq!(pinned, other),
        result => panic!("expected the server to be refused, got {result:?}"),
    }
}

// ---- scheduled jobs ---------------------------------------------------------

/// A client machine: a config file pointing at `server`, and nothing else.
fn client_machine(server: &TestServer, jobs: Vec<BackupJob>) -> (tempfile::TempDir, ClientFiles) {
    let home = tempfile::tempdir().unwrap();
    let files = ClientFiles::new(home.path().join("config.json"));
    let config = ClientConfig {
        server: Some(format!("https://{}", server.address)),
        token: Some(TOKEN.into()),
        fingerprint: server.tls.as_ref().map(|tls| tls.fingerprint.to_string()),
        repo: Some("laptop".into()),
        excludes: vec!["*.tmp".into()],
        jobs,
        ..ClientConfig::default()
    };
    config.save_to(&files.config).unwrap();
    (home, files)
}

#[test]
fn the_agent_runs_each_due_job_once() {
    let server = TestServer::start_with(true, true);
    let source = make_source();
    let daily = "daily 02:00".parse().unwrap();
    let mut nested = BackupJob::new("nested", source.path().join("nested"), daily);
    nested.repo = Some("elsewhere".into());
    let jobs = vec![BackupJob::new("everything", source.path(), "hourly".parse().unwrap()), nested];
    let (_home, files) = client_machine(&server, jobs);
    let mut log = Log::File(files.log());

    assert!(agent::run_due(&files, &mut log).unwrap(), "the first job");
    assert!(agent::run_due(&files, &mut log).unwrap(), "the second job");
    assert!(!agent::run_due(&files, &mut log).unwrap(), "nothing is due any more");

    let config = ClientConfig::stored_at(&files.config).unwrap();
    let client = config.client().unwrap();
    let laptop = client.snapshots(Some("laptop")).unwrap();
    assert_eq!(laptop.len(), 1);
    assert_eq!(laptop[0].tags, ["everything"]);
    assert_eq!(laptop[0].stats.files, 5, "machine-wide excludes apply to jobs");

    // The second job's files were all part of the first, so none were sent.
    let elsewhere = client.snapshots(Some("elsewhere")).unwrap();
    assert_eq!(elsewhere.len(), 1);
    assert!(elsewhere[0].stats.total_bytes > 0);
    assert_eq!(elsewhere[0].stats.uploaded_bytes, 0);
}

#[test]
fn a_failed_job_is_recorded_and_does_not_stop_the_others() {
    let server = TestServer::start_with(true, true);
    let source = make_source();
    let hourly = || "hourly".parse().unwrap();
    let jobs = vec![
        BackupJob::new("unplugged", source.path().join("no-such-disk"), hourly()),
        BackupJob::new("fine", source.path(), hourly()),
    ];
    let (_home, files) = client_machine(&server, jobs);
    let mut log = Log::File(files.log());
    while agent::run_due(&files, &mut log).unwrap() {}

    let config = ClientConfig::stored_at(&files.config).unwrap();
    let state = State::load(&files);
    let unplugged = state.status(&config.jobs[0]);
    assert_eq!(unplugged.failures, 1);
    assert!(unplugged.last_error.unwrap().contains("no-such-disk"));
    let fine = state.status(&config.jobs[1]);
    assert_eq!(fine.failures, 0);
    assert!(fine.last_snapshot.is_some());

    let log = std::fs::read_to_string(files.log()).unwrap();
    assert!(log.contains("unplugged: FAILED") && log.contains("fine: stored"), "{log}");
    assert!(!log.contains(TOKEN), "the log must not leak the token");
}

/// `:` and `\\` are fine in Unix file names, and one of them must not cost the
/// rest of the restore.
#[cfg(unix)]
#[test]
fn names_that_are_only_awkward_elsewhere_are_restored() {
    let server = TestServer::start();
    let client = server.client();
    let source = tempfile::tempdir().unwrap();
    std::fs::write(source.path().join("Meeting 10:30.txt"), b"notes").unwrap();
    std::fs::write(source.path().join("back\\slash.txt"), b"slash").unwrap();
    std::fs::write(source.path().join("plain.txt"), b"plain").unwrap();
    let target = tempfile::tempdir().unwrap();

    let outcome =
        backup::backup(&client, &options("laptop", source.path()), &mut |_| {}).expect("backup");
    let restore_options = RestoreOptions::new("laptop", &outcome.summary.id, target.path());
    restore::restore(&client, &restore_options, &mut |_| {}).expect("restore");
    assert_eq!(describe_tree(target.path()), describe_tree(source.path()));
}

// ---- who may do what --------------------------------------------------------

/// Sends requests as they are, and hands back refusals like any other answer.
///
/// Each one gets a connection of its own: the server may close the one it
/// refused a request on, and reusing it just then fails, mostly on Windows. The
/// client tries again when that happens; these tests do not.
fn browser() -> ureq::Agent {
    ureq::Agent::config_builder().http_status_as_error(false).max_idle_connections(0).build().into()
}

fn status_of<T: std::fmt::Debug>(result: easybackup_core::Result<T>) -> u16 {
    match result {
        Err(Error::Server { status, .. }) => status,
        other => panic!("expected the server to refuse, got {other:?}"),
    }
}

#[test]
fn a_client_can_back_up_and_restore_but_not_delete() {
    let server = TestServer::start();
    let (_, token) = server.auth.credentials.add_client("laptop", "laptop", None).unwrap();
    let client = server.client_with_token(Some(&token));
    let source = make_source();
    let target = tempfile::tempdir().unwrap();

    let who = client.whoami().unwrap();
    assert_eq!((who.kind, who.admin), (IdentityKind::Client, false));
    client.check_access("laptop").unwrap();
    assert!(client.check_access("other").is_err());

    let id = backup::backup(&client, &options("laptop", source.path()), &mut |_| {})
        .expect("backup")
        .summary
        .id;
    restore::restore(&client, &RestoreOptions::new("laptop", &id, target.path()), &mut |_| {})
        .expect("restore");

    // What ransomware on that machine would try next.
    assert_eq!(status_of(client.delete_snapshot("laptop", &id)), 403);
    assert_eq!(status_of(client.collect_garbage()), 403);
    assert_eq!(status_of(client.stats()), 403);
    assert_eq!(server.client().snapshots(Some("laptop")).unwrap().len(), 1);
}

#[test]
fn a_client_sees_nothing_of_other_repositories() {
    let server = TestServer::start();
    let source = make_source();
    let id = backup::backup(&server.client(), &options("payroll", source.path()), &mut |_| {})
        .expect("backup")
        .summary
        .id;

    let (_, token) = server.auth.credentials.add_client("laptop", "laptop", None).unwrap();
    let client = server.client_with_token(Some(&token));
    assert!(client.repos().unwrap().is_empty());
    assert!(client.snapshots(None).unwrap().is_empty());
    assert_eq!(status_of(client.snapshots(Some("payroll"))), 403);
    assert_eq!(status_of(client.snapshot("payroll", &id)), 403);
    assert_eq!(status_of(client.download_file("payroll", &id, "hello.txt")), 403);
    assert_eq!(status_of(client.missing_chunks("payroll", &["a".repeat(64)])), 403);
    let intruding = backup::backup(&client, &options("payroll", source.path()), &mut |_| {});
    assert_eq!(status_of(intruding), 403);
    // Encoding the name differently is still the same name.
    assert_eq!(server.raw("/v1/repos/%70ayroll/snapshots", Some(&token)).status(), 403);
    assert_eq!(server.raw("/v1/clients", Some(&token)).status(), 403);

    server.auth.credentials.remove_client("laptop").unwrap();
    assert_eq!(status_of(client.whoami()), 401, "revoking works at once");
}

#[test]
fn a_person_signs_in_and_manages_clients() {
    let server = TestServer::start();
    server.auth.credentials.add_user("yariv", "correct horse battery", true).unwrap();
    let url = |path: &str| format!("http://{}{path}", server.address);
    let agent = browser();
    let sign_in = |password: &str| {
        agent
            .post(url("/v1/session"))
            .send_json(serde_json::json!({ "username": "yariv", "password": password }))
            .unwrap()
    };

    let refused = sign_in("wrong horse battery");
    assert_eq!(refused.status(), 401);
    assert!(refused.headers().get("set-cookie").is_none());

    let accepted = sign_in("correct horse battery");
    assert_eq!(accepted.status(), 200);
    let set_cookie = accepted.headers()["set-cookie"].to_str().unwrap().to_string();
    assert!(set_cookie.contains("HttpOnly") && set_cookie.contains("SameSite=Strict"));
    let cookie = set_cookie.split(';').next().unwrap();

    let new_client = serde_json::json!({ "name": "web1" });
    // Another site can make the browser send the cookie, but not the header.
    let forged =
        agent.post(url("/v1/clients")).header("Cookie", cookie).send_json(&new_client).unwrap();
    assert_eq!(forged.status(), 403);

    let mut created = agent
        .post(url("/v1/clients"))
        .header("Cookie", cookie)
        .header("X-EasyBackup", "web")
        .send_json(&new_client)
        .unwrap();
    assert_eq!(created.status(), 201);
    assert_eq!(created.headers()["cache-control"], "no-store");
    let created: NewClientResponse = created.body_mut().read_json().unwrap();
    assert_eq!(created.client.repo, "web1");
    assert_eq!(
        server.client_with_token(Some(&created.token)).whoami().unwrap().kind,
        IdentityKind::Client
    );

    let signed_out = agent.delete(url("/v1/session")).header("Cookie", cookie).call().unwrap();
    assert_eq!(signed_out.status(), 204);
    let after = agent.get(url("/v1/clients")).header("Cookie", cookie).call().unwrap();
    assert_eq!(after.status(), 401, "the session is gone on the server, not just the cookie");
}

#[test]
fn the_administrator_adds_people_who_cannot_delete() {
    const FIRST: &str = "correct horse battery";
    const CHANGED: &str = "a different long password";
    let server = TestServer::start();
    server.auth.credentials.add_user("admin", FIRST, true).unwrap();
    let source = make_source();
    let id = backup::backup(&server.client(), &options("laptop", source.path()), &mut |_| {})
        .expect("backup")
        .summary
        .id;
    let agent = browser();
    let send = |method: &str, path: &str, credentials: (&str, &str), body: serde_json::Value| {
        let request = ureq::http::Request::builder()
            .method(method)
            .uri(format!("http://{}{path}", server.address))
            .header(credentials.0, credentials.1)
            .header("X-EasyBackup", "web")
            .header("Content-Type", "application/json")
            .body(body.to_string())
            .unwrap();
        agent.run(request).unwrap()
    };
    let none = serde_json::Value::Null;
    let cookie_of = |response: &ureq::http::Response<ureq::Body>| {
        let cookie = response.headers()["set-cookie"].to_str().unwrap();
        cookie.split(';').next().unwrap().to_string()
    };
    let sign_in = |name: &str, password: &str| {
        let body = serde_json::json!({ "username": name, "password": password });
        let response = send("POST", "/v1/session", ("X-Nothing", ""), body);
        assert_eq!(response.status(), 200, "{name} should be able to sign in");
        cookie_of(&response)
    };

    let admin = sign_in("admin", FIRST);
    let dana = serde_json::json!({ "name": "dana", "password": FIRST });
    // A token can do a lot, but not leave an account behind.
    let bearer = format!("Bearer {TOKEN}");
    let by_token = send("POST", "/v1/users", ("Authorization", &bearer), dana.clone());
    assert_eq!(by_token.status(), 403);
    assert_eq!(send("POST", "/v1/users", ("Cookie", &admin), dana).status(), 201);

    let user = sign_in("dana", FIRST);
    let snapshot = format!("/v1/repos/laptop/snapshots/{id}");
    // The machine is not dana's until an administrator says so.
    assert_eq!(send("GET", &snapshot, ("Cookie", &user), none.clone()).status(), 403);
    let to_dana = serde_json::json!({ "owner": "dana" });
    let owner = "/v1/repos/laptop/owner";
    assert_eq!(send("PUT", owner, ("Cookie", &user), to_dana.clone()).status(), 403);
    assert_eq!(send("PUT", owner, ("Authorization", &bearer), to_dana.clone()).status(), 403);
    assert_eq!(send("PUT", owner, ("Cookie", &admin), to_dana.clone()).status(), 204);
    let nowhere = send("PUT", "/v1/repos/nowhere/owner", ("Cookie", &admin), to_dana);
    assert_eq!(nowhere.status(), 404);
    for path in ["/v1/repos", "/v1/snapshots", "/v1/clients", &snapshot] {
        assert_eq!(send("GET", path, ("Cookie", &user), none.clone()).status(), 200, "{path}");
    }
    let mallory = serde_json::json!({ "name": "mallory", "password": FIRST, "admin": true });
    let reset = serde_json::json!({ "password": CHANGED });
    for (method, path, body) in [
        ("DELETE", snapshot.as_str(), &none),
        ("POST", "/v1/maintenance/gc", &none),
        ("GET", "/v1/stats", &none),
        ("GET", "/v1/users", &none),
        ("POST", "/v1/users", &mallory),
        ("DELETE", "/v1/users/admin", &none),
        ("PUT", "/v1/users/admin/password", &reset),
    ] {
        let response = send(method, path, ("Cookie", &user), body.clone());
        assert_eq!(response.status(), 403, "{method} {path}");
    }

    // Changing one's own password takes the old one, and ends other sessions.
    let elsewhere = sign_in("dana", FIRST);
    let change = |current: &str| {
        let body = serde_json::json!({ "current": current, "password": CHANGED });
        send("POST", "/v1/session/password", ("Cookie", &user), body)
    };
    assert_eq!(change("not my password").status(), 403);
    let changed = change(FIRST);
    assert_eq!(changed.status(), 200);
    let user = cookie_of(&changed);
    assert_eq!(send("GET", "/v1/repos", ("Cookie", &user), none.clone()).status(), 200);
    assert_eq!(send("GET", "/v1/repos", ("Cookie", &elsewhere), none.clone()).status(), 401);

    let own = send("PUT", "/v1/users/admin/password", ("Cookie", &admin), reset);
    assert_eq!(own.status(), 400, "an unattended session must not be enough");
    let last = send("DELETE", "/v1/users/admin", ("Cookie", &admin), none.clone());
    assert_eq!(last.status(), 400, "somebody has to be able to manage the server");
    let removed = send("DELETE", "/v1/users/dana", ("Cookie", &admin), none.clone());
    assert_eq!(removed.status(), 204);
    assert_eq!(send("GET", "/v1/repos", ("Cookie", &user), none).status(), 401);
}

/// Asks to create the first account, as the page of a new server does.
fn set_up(server: &TestServer, name: &str, password: &str) -> ureq::http::Response<ureq::Body> {
    ureq::post(format!("http://{}/v1/setup", server.address))
        .config()
        .http_status_as_error(false)
        .build()
        .send_json(serde_json::json!({ "username": name, "password": password }))
        .unwrap()
}

#[test]
fn the_first_visitor_of_a_new_server_creates_the_administrator() {
    const PASSWORD: &str = "correct horse battery";
    let server = TestServer::start_with_tokens(true, false, &[]);
    let info = || server.client_with_token(None).info().unwrap();
    assert!(info().needs_setup);
    assert_eq!(server.raw("/v1/repos", None).status(), 401, "nothing else is open");

    assert_eq!(set_up(&server, "admin", "short").status(), 400);
    assert!(info().needs_setup);

    let created = set_up(&server, "admin", PASSWORD);
    assert_eq!(created.status(), 200);
    let cookie = created.headers()["set-cookie"].to_str().unwrap().split(';').next().unwrap();
    let users = ureq::get(format!("http://{}/v1/users", server.address))
        .header("Cookie", cookie)
        .call()
        .unwrap();
    assert_eq!(users.status(), 200, "signed in, as an administrator");

    assert!(!info().needs_setup);
    assert_eq!(set_up(&server, "mallory", PASSWORD).status(), 409);
    assert_eq!(server.auth.credentials.current().unwrap().users.len(), 1);
}

#[test]
fn a_server_in_use_is_not_there_for_the_taking() {
    const PASSWORD: &str = "correct horse battery";
    let with_token = TestServer::start();
    let with_client = TestServer::start_with_tokens(true, false, &[]);
    with_client.auth.credentials.add_client("laptop", "laptop", None).unwrap();
    let damaged = TestServer::start_with_tokens(true, false, &[]);
    std::fs::create_dir_all(damaged.auth.credentials.dir()).unwrap();
    std::fs::write(damaged.auth.credentials.dir().join("credentials.json"), b"{").unwrap();
    for server in [&with_token, &with_client, &damaged] {
        assert!(!server.client_with_token(None).info().unwrap().needs_setup);
        assert_eq!(set_up(server, "mallory", PASSWORD).status(), 409);
    }

    // Its accounts were lost, but not the backups.
    let lost = TestServer::start_with_tokens(true, false, &[]);
    std::fs::create_dir_all(lost.data.path().join("repos/laptop/snapshots")).unwrap();
    assert!(!lost.client_with_token(None).info().unwrap().needs_setup);
    assert_eq!(set_up(&lost, "mallory", PASSWORD).status(), 409);

    let without_web = TestServer::start_with_tokens(false, false, &[]);
    assert!(!without_web.client_with_token(None).info().unwrap().needs_setup);
    assert_eq!(set_up(&without_web, "mallory", PASSWORD).status(), 404);
}

#[test]
fn a_machine_registers_with_a_password_and_keeps_a_token() {
    const PASSWORD: &str = "correct horse battery";
    let server = TestServer::start_with_tokens(true, true, &[]);
    let home = tempfile::tempdir().unwrap();
    let files = ClientFiles::new(home.path().join("etc/config.json"));
    let mut config = ClientConfig {
        server: Some(format!("https://{}", server.address)),
        fingerprint: server.tls.as_ref().map(|tls| tls.fingerprint.to_string()),
        ..ClientConfig::default()
    };
    let client = config.client().unwrap();
    let request = |username: &str, password: &str, name: &str| RegisterRequest {
        username: username.into(),
        password: password.into(),
        name: name.into(),
        repo: None,
    };
    // Only the part without the token can be printed when a test fails.
    let attempt = |username: &str, password: &str, name: &str| {
        client.register(&request(username, password, name)).map(|registered| registered.client)
    };

    let nobody = attempt("admin", PASSWORD, "laptop").unwrap_err();
    assert!(nobody.to_string().contains("no accounts yet"), "{nobody}");

    server.auth.credentials.add_user("admin", PASSWORD, true).unwrap();
    assert_eq!(status_of(attempt("admin", "not the password", "laptop")), 401);
    assert_eq!(status_of(attempt("admin", PASSWORD, "not a name")), 400);
    assert!(server.auth.credentials.current().unwrap().clients.is_empty());

    let registered = client.register(&request("admin", PASSWORD, "laptop")).unwrap();
    assert_eq!(status_of(attempt("admin", PASSWORD, "laptop")), 409);

    // What was handed out is all the machine needs, by hand and on schedule.
    let source = make_source();
    config.use_registration(&registered);
    config.add_job(BackupJob::new("by-hand", source.path(), "manual".parse().unwrap())).unwrap();
    config.add_job(BackupJob::new("hourly", source.path(), "hourly".parse().unwrap())).unwrap();
    config.save_to(&files.config).unwrap();
    assert!(!std::fs::read_to_string(&files.config).unwrap().contains(PASSWORD));

    let machine = config.client().unwrap();
    assert!(machine.snapshots(Some("laptop")).unwrap().is_empty(), "nothing yet is no error");
    let mut log = Log::File(files.log());
    while agent::run_due(&files, &mut log).unwrap() {}
    let tags = || -> Vec<_> {
        machine.snapshots(Some("laptop")).unwrap().into_iter().flat_map(|s| s.tags).collect()
    };
    assert_eq!(tags(), ["hourly"], "the agent leaves manual jobs alone");
    agent::run_job(&files, "by-hand", &mut |_| {}).unwrap();
    assert_eq!(tags().len(), 2);
    assert_eq!(machine.whoami().unwrap().kind, IdentityKind::Client);
    let id = &machine.snapshots(Some("laptop")).unwrap()[0].id;
    assert_eq!(status_of(machine.delete_snapshot("laptop", id)), 403);
}

#[test]
fn the_server_hears_of_failed_jobs() {
    let server = TestServer::start();
    let source = make_source();
    let disk = source.path().join("usb-disk");
    let manual = || "manual".parse().unwrap();
    let mut unplugged = BackupJob::new("unplugged", &disk, manual());
    unplugged.repo = Some("elsewhere".into());
    let jobs = vec![unplugged, BackupJob::new("fine", source.path(), manual())];
    let (_home, files) = client_machine(&server, jobs);
    let move_server = |address: String| {
        let mut config = ClientConfig::stored_at(&files.config).unwrap();
        config.server = Some(address);
        config.save_to(&files.config).unwrap();
    };
    move_server(format!("http://{}", server.address));
    let run = |job: &str| agent::run_job(&files, job, &mut |_| {});
    let history = || -> History {
        server.raw("/v1/history?days=2", Some(TOKEN)).body_mut().read_json().unwrap()
    };

    run("unplugged").unwrap_err();
    run("unplugged").unwrap_err();
    run("fine").unwrap();
    let History { days, failures } = history();
    assert_eq!((days.len(), failures.len()), (2, 1));
    assert_eq!((failures[0].repo.as_str(), failures[0].times), ("elsewhere", 2));
    assert!(failures[0].error.contains("usb-disk"), "{}", failures[0].error);
    assert_eq!((days[1].repos["laptop"].backups, days[1].repos["elsewhere"].failed), (1, 1));
    assert!(days[1].repos["laptop"].uploaded_bytes > 0);

    // The server is away, so the machine keeps it for later, and only once.
    move_server("http://127.0.0.1:1".into());
    run("unplugged").unwrap_err();
    assert_eq!(history().failures[0].times, 2);
    move_server(format!("http://{}", server.address));
    run("fine").unwrap();
    run("fine").unwrap();
    assert_eq!(history().failures[0].times, 3);

    for days in ["0", "367", "-1", "many"] {
        assert_eq!(server.raw(&format!("/v1/history?days={days}"), Some(TOKEN)).status(), 400);
    }
    assert_eq!(server.raw("/v1/history", None).status(), 401);
}

#[test]
fn people_register_machines_and_see_only_their_own() {
    const PASSWORD: &str = "correct horse battery";
    let server = TestServer::start();
    for (name, admin) in [("admin", true), ("anna", false), ("bob", false)] {
        server.auth.credentials.add_user(name, PASSWORD, admin).unwrap();
    }
    let source = make_source();
    // From before there were owners.
    backup::backup(&server.client(), &options("old", source.path()), &mut |_| {}).unwrap();

    let register = |username: &str, name: &str, repo: Option<&str>| {
        server.client_with_token(None).register(&RegisterRequest {
            username: username.into(),
            password: PASSWORD.into(),
            name: name.into(),
            repo: repo.map(str::to_string),
        })
    };
    let refused = |username: &str, name: &str, repo: Option<&str>| {
        status_of(register(username, name, repo).map(|registered| registered.client))
    };
    let mut ids = BTreeMap::new();
    for (person, machine) in [("anna", "annas"), ("bob", "bobs"), ("admin", "web1")] {
        let registered = register(person, machine, None).unwrap();
        assert_eq!(registered.client.owner.as_deref(), Some(person));
        let client = server.client_with_token(Some(&registered.token));
        let outcome = backup::backup(&client, &options(machine, source.path()), &mut |_| {});
        ids.insert(machine, outcome.unwrap().summary.id);
    }
    // A machine of one's own must not be a way into somebody else's backups.
    for repo in ["annas", "ANNAS", "web1", "old", "Old"] {
        // Where case matters, `Old` is another repository, and free.
        if repo == "Old" && !server.data.path().join("repos/Old").exists() {
            continue;
        }
        assert_eq!(refused("bob", "sneaky", Some(repo)), 409, "{repo}");
    }

    let agent = browser();
    let sign_in = |name: &str| {
        let body = serde_json::json!({ "username": name, "password": PASSWORD });
        let url = format!("http://{}/v1/session", server.address);
        let response = agent.post(url).send_json(body).unwrap();
        let cookie = response.headers()["set-cookie"].to_str().unwrap();
        cookie.split(';').next().unwrap().to_string()
    };
    let send = |method: &str, path: &str, cookie: &str| {
        let request = ureq::http::Request::builder()
            .method(method)
            .uri(format!("http://{}{path}", server.address))
            .header("Cookie", cookie)
            .header("X-EasyBackup", "web")
            .body(())
            .unwrap();
        agent.run(request).unwrap()
    };
    let names = |path: &str, key: &str, cookie: &str| -> Vec<String> {
        let list: serde_json::Value = send("GET", path, cookie).body_mut().read_json().unwrap();
        let mut names: Vec<_> = list.as_array().unwrap().iter().map(|e| e[key].as_str()).collect();
        names.sort();
        names.into_iter().flatten().map(str::to_string).collect()
    };

    let (admin, anna, bob) = (sign_in("admin"), sign_in("anna"), sign_in("bob"));
    for (cookie, machines, repos) in [
        (&admin, vec!["annas", "bobs", "web1"], vec!["annas", "bobs", "old", "web1"]),
        (&anna, vec!["annas"], vec!["annas"]),
        (&bob, vec!["bobs"], vec!["bobs"]),
    ] {
        assert_eq!(names("/v1/clients", "name", cookie), machines);
        assert_eq!(names("/v1/repos", "name", cookie), repos);
        assert_eq!(names("/v1/snapshots", "repo", cookie), repos);
    }

    // Nor do the graphs tell what others do.
    let report = FailureReport { job: "docs".into(), error: "secret".into(), seconds_ago: 0 };
    server.client().report_failure("annas", &report).unwrap();
    server
        .auth
        .credentials
        .add_client("spare", "spare", Some("bob"))
        .map(|(_, token)| {
            let spare = server.client_with_token(Some(&token));
            assert_eq!(status_of(spare.report_failure("annas", &report)), 403);
            spare.report_failure("spare", &report).unwrap();
        })
        .unwrap();
    for (cookie, repos, failures) in [
        (&admin, vec!["annas", "bobs", "old", "spare", "web1"], 2),
        (&anna, vec!["annas"], 1),
        (&bob, vec!["bobs", "spare"], 1),
    ] {
        let history: History =
            send("GET", "/v1/history?days=1", cookie).body_mut().read_json().unwrap();
        assert_eq!(history.days[0].repos.keys().collect::<Vec<_>>(), repos);
        assert_eq!(history.failures.len(), failures);
    }
    server.auth.credentials.remove_client("spare").unwrap();

    // Knowing the exact address does not help either.
    let snapshot = format!("/v1/repos/annas/snapshots/{}", ids["annas"]);
    let file = format!("{snapshot}/file?path=hello.txt");
    for (method, path) in [
        ("GET", "/v1/repos/annas/snapshots"),
        ("GET", &snapshot),
        ("GET", &file),
        ("DELETE", &snapshot),
        ("GET", "/v1/repos/ANNAS/snapshots"),
    ] {
        assert_eq!(send(method, path, &bob).status(), 403, "{method} {path}");
    }
    assert_eq!(send("DELETE", "/v1/clients/annas", &bob).status(), 404);
    assert_eq!(send("GET", &snapshot, &anna).status(), 200);
    assert_eq!(send("DELETE", &snapshot, &anna).status(), 403, "only administrators delete");

    // Anna gets a new laptop: she revokes the old one, and keeps its backups.
    assert_eq!(refused("anna", "annas", None), 409);
    assert_eq!(send("DELETE", "/v1/clients/annas", &anna).status(), 204);
    assert_eq!(refused("bob", "annas", None), 409, "her backups are still there");
    assert_eq!(names("/v1/snapshots", "repo", &anna), ["annas"]);
    assert!(register("anna", "annas", None).is_ok());
}

#[test]
fn only_administrators_decide_which_old_backups_are_deleted() {
    let server = TestServer::start();
    let source = make_source();
    let client = server.client();
    backup::backup(&client, &options("laptop", source.path()), &mut |_| {}).expect("backup");
    let machine = server.auth.credentials.add_client("laptop", "laptop", None).expect("client").1;

    let url = |path: &str| format!("http://{}{path}", server.address);
    let rules = r#"{"default":{"daily":7,"weekly":4,"monthly":6},"repos":{"archive":null}}"#;
    let put = |token: &str, body: &str| {
        browser()
            .put(url("/v1/retention"))
            .header("Authorization", format!("Bearer {token}"))
            .content_type("application/json")
            .send(body)
            .expect("send")
            .status()
            .as_u16()
    };
    assert_eq!(put(&machine, rules), 403);
    assert_eq!(put(TOKEN, r#"{"default":{"daily":0,"weekly":0,"monthly":0},"repos":{}}"#), 400);
    assert_eq!(put(TOKEN, r#"{"default":null,"repos":{"../x":null}}"#), 400);
    assert_eq!(put(TOKEN, rules), 204);

    let get = |token: &str, path: &str| {
        browser()
            .get(url(path))
            .header("Authorization", format!("Bearer {token}"))
            .call()
            .expect("send")
    };
    assert_eq!(get(&machine, "/v1/retention").status(), 403);
    assert_eq!(get(TOKEN, "/v1/retention").body_mut().read_to_string().expect("body"), rules);
    // A machine may know what is kept of its own.
    let repos = get(&machine, "/v1/repos").body_mut().read_to_string().expect("body");
    assert!(repos.contains(r#""retention":{"daily":7"#), "{repos}");
}

#[test]
fn only_administrators_choose_the_compression_and_restores_do_not_depend_on_it() {
    let server = TestServer::start();
    let machine = server.auth.credentials.add_client("laptop", "laptop", None).expect("client").1;
    let url = format!("http://{}/v1/settings", server.address);
    let put = |token: &str, body: &str| {
        browser()
            .put(&url)
            .header("Authorization", format!("Bearer {token}"))
            .content_type("application/json")
            .send(body)
            .expect("send")
            .status()
            .as_u16()
    };
    let get = |token: &str| {
        browser().get(&url).header("Authorization", format!("Bearer {token}")).call().expect("send")
    };
    assert_eq!(put(&machine, r#"{"compression":"size"}"#), 403);
    assert_eq!(get(&machine).status(), 403);
    assert!((400..500).contains(&put(TOKEN, r#"{"compression":"most"}"#)));
    assert_eq!(
        get(TOKEN).body_mut().read_to_string().expect("body"),
        r#"{"compression":"balanced"}"#
    );

    // Each backup adds a file, so the last one has data stored in every way.
    let source = tempfile::tempdir().expect("tempdir");
    let client = server.client();
    let mut contents = Vec::new();
    for compression in ["speed", "balanced", "size"] {
        assert_eq!(put(TOKEN, &format!(r#"{{"compression":"{compression}"}}"#)), 204);
        let text = format!("a line written for {compression}\n").repeat(5000);
        std::fs::write(source.path().join(compression), &text).expect("write");
        contents.push((compression, text));
        backup::backup(&client, &options("laptop", source.path()), &mut |_| {}).expect("backup");
    }
    let stored = client.stats().expect("stats").object_bytes;
    assert!(stored < 5000, "{stored} bytes");
    let latest = client.snapshots(Some("laptop")).expect("list")[0].id.clone();
    for (name, text) in contents {
        let file = browser()
            .get(format!(
                "http://{}/v1/repos/laptop/snapshots/{latest}/file?path={name}",
                server.address
            ))
            .header("Authorization", format!("Bearer {machine}"))
            .call()
            .expect("send")
            .body_mut()
            .read_to_string()
            .expect("body");
        assert_eq!(file, text);
    }
}

#[test]
fn machines_that_stop_backing_up_are_shown_as_late() {
    let server = TestServer::start();
    let source = make_source();
    let token = server.auth.credentials.add_client("laptop", "laptop", None).expect("client").1;
    let url = |path: &str| format!("http://{}{path}", server.address);
    let laptop = || -> serde_json::Value {
        let mut answer = browser()
            .get(url("/v1/clients"))
            .header("Authorization", format!("Bearer {TOKEN}"))
            .call()
            .expect("send");
        let clients: serde_json::Value = answer.body_mut().read_json().expect("json");
        clients[0].clone()
    };
    let set = |token: &str, name: &str, days: u32| {
        browser()
            .put(url(&format!("/v1/clients/{name}/late-after")))
            .header("Authorization", format!("Bearer {token}"))
            .send_json(serde_json::json!({ "days": days }))
            .expect("send")
            .status()
            .as_u16()
    };

    assert_eq!(laptop()["late"], false, "it was only just added");
    assert_eq!(laptop()["late_after_days"], 2);
    backup::backup(&server.client(), &options("laptop", source.path()), &mut |_| {})
        .expect("backup");
    assert!(laptop()["last_backup"].is_string());

    // As if both had happened long ago. The manifest still claims a recent time,
    // as from a machine with a wrong clock.
    let snapshots = server.data.path().join("repos/laptop/snapshots");
    let made = std::fs::read_dir(&snapshots).expect("list").next().expect("one").expect("one");
    std::fs::rename(made.path(), snapshots.join("20260101T000000Z-0123456789.json")).expect("mv");
    let file = server.data.path().join("auth/credentials.json");
    let mut credentials: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&file).expect("read")).expect("json");
    let client = credentials["clients"][0].as_object_mut().expect("client");
    client.insert("created_at".into(), "2025-12-31T00:00:00Z".into());
    // From before 0.1.3.
    client.remove("late_after_days").expect("was there");
    std::fs::write(&file, credentials.to_string()).expect("write");
    assert_eq!(laptop()["late"], true);
    assert_eq!(laptop()["last_backup"], "2026-01-01T00:00:00Z");

    assert_eq!(set(&token, "laptop", 0), 403, "a machine cannot silence it");
    assert_eq!(set(TOKEN, "laptop", 5000), 400);
    assert_eq!(set(TOKEN, "desktop", 3), 404);
    assert_eq!(laptop()["late"], true);
    assert_eq!(set(TOKEN, "laptop", 0), 204);
    assert_eq!(laptop()["late"], false);
    assert_eq!(set(TOKEN, "laptop", 8), 204);
    assert_eq!(laptop()["late"], true);
}

/// Refusing before reading it all closes the connection on a client that is
/// still sending, which then sees a broken connection instead of the reason.
#[test]
fn a_client_that_is_still_sending_learns_why_it_is_refused() {
    use std::io::{BufRead, BufReader, Write};

    let server = TestServer::start();
    let machine = server.auth.credentials.add_client("laptop", "laptop", None).expect("client").1;
    let chunk = format!("/v1/chunks/{}", "0".repeat(64));
    let pause = || std::thread::sleep(std::time::Duration::from_millis(100));

    for (method, path, token, length, status) in [
        ("PUT", chunk.as_str(), "revoked", 4 * 1024 * 1024, 401),
        ("POST", "/v1/repos/other/chunks/missing", machine.as_str(), 4 * 1024 * 1024, 403),
        ("PUT", "/v1/retention", machine.as_str(), 200, 403),
        ("POST", "/v1/users", machine.as_str(), 200, 403),
        ("POST", "/v1/nothing", TOKEN, 200, 404),
    ] {
        let what = format!("{method} {path}");
        let mut connection = std::net::TcpStream::connect(server.address).expect("connect");
        connection.set_read_timeout(Some(std::time::Duration::from_secs(20))).unwrap();
        let head = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {token}\r\n\
             Content-Type: application/json\r\nContent-Length: {length}\r\n\r\n",
            server.address
        );
        connection.write_all(head.as_bytes()).expect("head");
        for half in vec![b' '; length].chunks(length / 2) {
            pause();
            connection.write_all(half).unwrap_or_else(|e| panic!("{what}: cut off: {e}"));
        }
        pause();
        let mut line = String::new();
        BufReader::new(connection)
            .read_line(&mut line)
            .unwrap_or_else(|e| panic!("{what}: no answer: {e}"));
        assert!(line.starts_with(&format!("HTTP/1.1 {status} ")), "{what}: {line:?}");
    }
}

/// A mail server that takes everything, does not know TLS, and hands over what
/// it was told until each connection ended.
fn mail_server() -> (u16, std::sync::mpsc::Receiver<String>) {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let mut told = String::new();
            let mut in_message = false;
            let mut answer = "220 test";
            loop {
                if !answer.is_empty() && write!(stream, "{answer}\r\n").is_err() {
                    break;
                }
                let Some(Ok(line)) = lines.next() else { break };
                told.push_str(&line);
                told.push('\n');
                let word = line.split(' ').next().unwrap_or_default();
                answer = match word {
                    "." if in_message => {
                        in_message = false;
                        "250 ok"
                    }
                    _ if in_message => "",
                    "EHLO" => "250-test\r\n250 AUTH PLAIN",
                    "AUTH" => "235 ok",
                    "DATA" => {
                        in_message = true;
                        "354 go on"
                    }
                    "QUIT" => "221 bye",
                    _ => "250 ok",
                };
            }
            if sender.send(told).is_err() {
                return;
            }
        }
    });
    (port, receiver)
}

#[test]
fn administrators_hear_about_problems_by_email() {
    const PASSWORD: &str = "correct horse battery";
    let server = TestServer::start();
    let credentials = &server.auth.credentials;
    credentials.add_user("admin", PASSWORD, true).unwrap();
    credentials.add_user("dana", PASSWORD, false).unwrap();
    let agent = browser();
    let send = |method: &str, path: &str, credentials: (&str, &str), body: serde_json::Value| {
        let request = ureq::http::Request::builder()
            .method(method)
            .uri(format!("http://{}{path}", server.address))
            .header(credentials.0, credentials.1)
            .header("X-EasyBackup", "web")
            .header("Content-Type", "application/json")
            .body(body.to_string())
            .unwrap();
        agent.run(request).unwrap()
    };
    let none = serde_json::Value::Null;
    let sign_in = |name: &str| {
        let body = serde_json::json!({ "username": name, "password": PASSWORD });
        let response = send("POST", "/v1/session", ("X-Nothing", ""), body);
        let cookie = response.headers()["set-cookie"].to_str().unwrap();
        cookie.split(';').next().unwrap().to_string()
    };
    let (admin, dana) = (sign_in("admin"), sign_in("dana"));
    let (port, inbox) = mail_server();
    let next = || inbox.recv_timeout(std::time::Duration::from_secs(20)).unwrap();
    let settings = |security: &str| {
        serde_json::json!({
            "host": "127.0.0.1", "port": port, "security": security,
            "username": "backup", "password": "mail secret",
            "from": "backup@example.com", "to": ["admin@example.com"],
        })
    };

    // Whoever may choose the mail server gets to see what it is sent.
    let bearer = format!("Bearer {TOKEN}");
    for (method, path) in [
        ("GET", "/v1/mail"),
        ("PUT", "/v1/mail"),
        ("DELETE", "/v1/mail"),
        ("POST", "/v1/mail/test"),
    ] {
        for who in [("Cookie", dana.as_str()), ("Authorization", bearer.as_str())] {
            let response = send(method, path, who, settings("none"));
            assert_eq!(response.status(), 403, "{method} {path}");
        }
    }
    let admin = ("Cookie", admin.as_str());
    let mut alerts = Alerts::new(server.store.clone(), server.auth.clone(), server.mail.clone());
    let now = jiff::Timestamp::now();
    let long = std::time::Duration::from_secs(24 * 60 * 60);
    assert_eq!(send("POST", "/v1/mail/test", admin, none.clone()).status(), 404);

    // This mail server has no TLS, so it does not get the password.
    assert_eq!(send("PUT", "/v1/mail", admin, settings("starttls")).status(), 204);
    let mut failed = send("POST", "/v1/mail/test", admin, none.clone());
    assert_eq!(failed.status(), 502);
    let failed = failed.body_mut().read_to_string().unwrap();
    assert!(failed.contains("STARTTLS"), "{failed}");
    let told = next();
    assert!(!told.contains("AUTH") && !told.contains("MAIL"), "{told}");

    assert_eq!(send("PUT", "/v1/mail", admin, settings("none")).status(), 204);
    assert_eq!(send("POST", "/v1/mail/test", admin, none.clone()).status(), 204);
    let told = next();
    assert!(told.contains("AUTH PLAIN") && told.contains("Subject: EasyBackup: test"), "{told}");
    assert!(told.contains("RCPT TO:<admin@example.com>"), "{told}");
    let info = send("GET", "/v1/mail", admin, none.clone()).body_mut().read_to_string().unwrap();
    assert!(info.contains("last_sent_at") && !info.contains("mail secret"), "{info}");

    // Nothing is wrong yet, unless this disk is full.
    let low = server.store.disk_space().is_some_and(|space| space.low);
    alerts.look(now, long);
    if low {
        next();
    }
    assert!(inbox.try_recv().is_err());

    // Damage, a job that failed three times, and a machine from long ago.
    let source = make_source();
    backup::backup(&server.client(), &options("photos", source.path()), &mut |_| {}).unwrap();
    let hash = blake3::hash(b"hello easybackup").to_hex().to_string();
    std::fs::write(server.data.path().join("objects").join(&hash[..2]).join(&hash), b"?").unwrap();
    assert!(server.store.get_chunk(&hash).is_err());
    server.store.measure().unwrap();
    let report =
        FailureReport { job: "docs".into(), error: "no such folder".into(), seconds_ago: 0 };
    for _ in 0..3 {
        server.client().report_failure("desk", &report).unwrap();
    }
    server.client().report_failure("once", &report).unwrap();
    server.auth.credentials.add_client("laptop", "laptop", None).unwrap();
    let path = server.data.path().join("auth/credentials.json");
    let mut stored: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    stored["clients"][0]["created_at"] = "2026-01-01T00:00:00Z".into();
    std::fs::write(&path, stored.to_string()).unwrap();

    alerts.look(now, std::time::Duration::ZERO);
    // Quoted-printable breaks long lines.
    let told = next().replace("=\n", "");
    assert!(told.contains("Subject: EasyBackup: 2 problems"), "{told}");
    assert!(told.contains("hello.txt") && told.contains("no such folder"), "{told}");
    assert!(!told.contains("laptop") && !told.contains("once"), "{told}");
    alerts.look(now, long);
    let told = next().replace("=\n", "");
    assert!(told.contains("Subject: EasyBackup: laptop has stopped backing up"), "{told}");

    // Said once, also after a restart.
    alerts.look(now, long);
    Alerts::new(server.store.clone(), server.auth.clone(), server.mail.clone()).look(now, long);
    assert!(inbox.try_recv().is_err());

    // On the web page, people only see what is theirs.
    let health = |who| -> Health {
        send("GET", "/v1/health", who, none.clone()).body_mut().read_json().unwrap()
    };
    let seen = health(admin);
    assert_eq!(seen.damaged.unwrap()[0].example.as_deref(), Some("hello.txt"));
    assert!(seen.disk.is_some());
    let seen = health(("Cookie", dana.as_str()));
    assert!(seen.damaged.unwrap().is_empty() && seen.disk.is_none());

    assert_eq!(send("DELETE", "/v1/mail", admin, none.clone()).status(), 204);
    assert_eq!(
        send("GET", "/v1/mail", admin, none.clone()).body_mut().read_to_string().unwrap(),
        "null"
    );
}
