//! Transport hardening contracts for `qxfx0 serve`:
//! owner-only files, bounded request framing, idle timeouts, an admission
//! limit, and cooperative shutdown that removes the socket.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use qxfx0_serve::ServeConfig;

static DAEMON_SEQ: AtomicUsize = AtomicUsize::new(0);

fn unique_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "qxfx0-serve-harden-{tag}-{}-{}",
        std::process::id(),
        DAEMON_SEQ.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&dir).expect("create test dir");
    dir
}

fn test_config() -> ServeConfig {
    ServeConfig {
        max_request_bytes: 8 * 1024,
        max_connections: 8,
        read_timeout: Duration::from_secs(5),
        write_timeout: Duration::from_secs(5),
        shutdown_grace: Duration::from_secs(1),
    }
}

struct TestDaemon {
    socket: PathBuf,
    db: PathBuf,
    shutdown: Arc<AtomicBool>,
    handle: Option<JoinHandle<std::io::Result<()>>>,
}

impl TestDaemon {
    fn start(config: ServeConfig) -> Self {
        let dir = unique_dir("daemon");
        Self::start_at(dir, config)
    }

    fn start_at(dir: PathBuf, config: ServeConfig) -> Self {
        let socket = dir.join("qxfx0.sock");
        let db = dir.join("qxfx0.db");
        let listener = qxfx0_serve::bind(&socket).expect("bind test socket");
        let shutdown = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&shutdown);
        let db_path = db.display().to_string();
        let handle = std::thread::spawn(move || {
            qxfx0_serve::serve_until(listener, &db_path, &config, &flag)
        });
        for _ in 0..200 {
            if UnixStream::connect(&socket).is_ok() {
                // Let the readiness probe leave the admission count.
                std::thread::sleep(Duration::from_millis(50));
                return Self {
                    socket,
                    db,
                    shutdown,
                    handle: Some(handle),
                };
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("daemon never came up");
    }

    fn request(&self, session_id: &str, text: &str) -> String {
        let stream = UnixStream::connect(&self.socket).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .expect("read timeout");
        let mut writer = stream.try_clone().expect("clone");
        let reader = BufReader::new(stream);
        let payload = serde_json::json!({"session_id": session_id, "text": text});
        writeln!(writer, "{payload}").expect("write request");
        writer.flush().expect("flush");
        reader
            .lines()
            .next()
            .expect("daemon closed without a reply")
            .expect("read reply")
    }

    fn stop(mut self) -> std::io::Result<()> {
        self.shutdown.store(true, Ordering::SeqCst);
        self.handle
            .take()
            .expect("daemon handle")
            .join()
            .expect("daemon thread")
    }
}

impl Drop for TestDaemon {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        let _ = std::fs::remove_file(&self.socket);
        let _ = std::fs::remove_file(&self.db);
    }
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path)
        .expect("metadata")
        .permissions()
        .mode()
        & 0o777
}

#[test]
fn socket_new_parent_and_database_are_owner_only() {
    let base = unique_dir("permissions");
    // The final component does not exist yet, so `bind` owns its creation.
    let private = base.join("private");
    let daemon = TestDaemon::start_at(private.clone(), test_config());

    assert_eq!(mode(&daemon.socket), 0o600, "socket must be owner-only");
    assert_eq!(
        mode(&private),
        0o700,
        "a newly created socket directory must be owner-only"
    );

    let reply = daemon.request("permissions", "что такое свобода?");
    assert!(!reply.contains("\"error\""), "unexpected error: {reply}");
    assert_eq!(mode(&daemon.db), 0o600, "database must be owner-only");
    for suffix in ["-wal", "-shm"] {
        let sidecar = PathBuf::from(format!("{}{suffix}", daemon.db.display()));
        if sidecar.exists() {
            assert_eq!(
                mode(&sidecar),
                0o600,
                "SQLite sidecar must inherit owner-only access"
            );
        }
    }
}

#[test]
fn oversized_request_lines_are_rejected_without_stopping_the_daemon() {
    let mut config = test_config();
    config.max_request_bytes = 1024;
    let daemon = TestDaemon::start(config);

    let stream = UnixStream::connect(&daemon.socket).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("read timeout");
    let mut writer = stream.try_clone().expect("clone");
    let reader = BufReader::new(stream);
    let oversized = "я".repeat(2_000);
    let payload = serde_json::json!({"session_id": "oversized", "text": oversized});
    // The server may close after the reply while this write is still in
    // flight; the reply is the contract, not the client-side write result.
    let _ = writeln!(writer, "{payload}");
    let _ = writer.flush();

    let reply = reader
        .lines()
        .next()
        .expect("daemon closed without a reply")
        .expect("read reply");
    assert!(
        reply.contains("exceeds 1024 bytes"),
        "oversized line not rejected explicitly: {reply}"
    );

    let recovery = daemon.request("oversized-recovery", "что такое истина?");
    assert!(
        !recovery.contains("\"error\""),
        "daemon did not recover: {recovery}"
    );
}

#[test]
fn idle_connections_are_closed_by_the_read_timeout() {
    let mut config = test_config();
    config.read_timeout = Duration::from_millis(150);
    let daemon = TestDaemon::start(config);

    let mut stream = UnixStream::connect(&daemon.socket).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("read timeout");
    std::thread::sleep(Duration::from_millis(350));
    let mut byte = [0_u8; 1];
    match stream.read(&mut byte) {
        Ok(0) => {}
        Ok(read) => panic!("idle connection produced {read} bytes instead of EOF"),
        Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => {}
        Err(error) => panic!("unexpected idle-close error: {error}"),
    }

    let reply = daemon.request("idle-recovery", "что такое память?");
    assert!(!reply.contains("\"error\""), "unexpected error: {reply}");
}

#[test]
fn connections_above_the_limit_get_an_explicit_error() {
    let mut config = test_config();
    config.max_connections = 2;
    let daemon = TestDaemon::start(config);

    let first = UnixStream::connect(&daemon.socket).expect("first connect");
    std::thread::sleep(Duration::from_millis(100));
    let second = UnixStream::connect(&daemon.socket).expect("second connect");
    std::thread::sleep(Duration::from_millis(100));

    let third = UnixStream::connect(&daemon.socket).expect("third connect");
    third
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("read timeout");
    let reply = BufReader::new(third)
        .lines()
        .next()
        .expect("capacity reply")
        .expect("capacity line");
    assert!(
        reply.contains("connection limit (2)"),
        "capacity rejection was not explicit: {reply}"
    );

    drop(first);
    drop(second);
    std::thread::sleep(Duration::from_millis(100));
    let recovery = daemon.request("capacity-recovery", "что такое свобода?");
    assert!(
        !recovery.contains("\"error\""),
        "capacity slot was not released: {recovery}"
    );
}

#[test]
fn shutdown_drains_and_removes_the_socket() {
    let daemon = TestDaemon::start(test_config());
    let socket = daemon.socket.clone();
    let reply = daemon.request("shutdown-session", "что такое свобода?");
    assert!(!reply.contains("\"error\""), "unexpected error: {reply}");

    let started = Instant::now();
    daemon.stop().expect("graceful shutdown");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "shutdown exceeded its grace bound"
    );
    assert!(
        !socket.exists(),
        "shutdown left the unix socket behind: {}",
        socket.display()
    );
}
