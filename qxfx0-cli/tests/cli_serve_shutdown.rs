//! SIGTERM must stop `qxfx0 serve` cooperatively: finish in-flight work,
//! remove the unix socket, and exit successfully. This is the process-level
//! complement to `qxfx0-serve`'s `serve_until` unit contract.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

fn wait_for_exit(child: &mut Child, timeout: Duration) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait().expect("try_wait") {
            return Some(status);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    None
}

#[test]
fn sigterm_stops_the_daemon_and_removes_the_socket() {
    let dir = std::env::temp_dir().join(format!(
        "qxfx0-cli-serve-shutdown-{}-{}",
        std::process::id(),
        TEST_SEQ.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&dir).expect("create test dir");
    let socket = dir.join("qxfx0.sock");
    let db = dir.join("qxfx0.db");

    let mut child = Command::new(env!("CARGO_BIN_EXE_qxfx0"))
        .arg("--db")
        .arg(&db)
        .arg("serve")
        .arg("--socket")
        .arg(&socket)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn qxfx0 serve");

    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if socket.exists() && UnixStream::connect(&socket).is_ok() {
            break;
        }
        if let Some(status) = child.try_wait().expect("try_wait") {
            panic!("daemon exited before accepting connections: {status}");
        }
        assert!(
            Instant::now() < deadline,
            "daemon did not start listening in time"
        );
        std::thread::sleep(Duration::from_millis(25));
    }

    // Complete one turn so shutdown also covers a warm worker/database.
    let stream = UnixStream::connect(&socket).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("read timeout");
    let mut writer = stream.try_clone().expect("clone");
    let reader = BufReader::new(stream);
    writeln!(
        writer,
        "{}",
        serde_json::json!({"session_id": "shutdown", "text": "что такое свобода?"})
    )
    .expect("write request");
    writer.flush().expect("flush");
    let mut lines = reader.lines();
    let reply = lines
        .next()
        .expect("daemon closed without a reply")
        .expect("read reply");
    assert!(
        !reply.contains("\"error\""),
        "unexpected turn error: {reply}"
    );
    drop(writer);
    drop(lines);
    std::thread::sleep(Duration::from_millis(100));

    let signal = Command::new("kill")
        .arg("-TERM")
        .arg(child.id().to_string())
        .status()
        .expect("send SIGTERM");
    assert!(signal.success(), "kill -TERM failed: {signal}");

    let status = wait_for_exit(&mut child, Duration::from_secs(15)).unwrap_or_else(|| {
        let _ = child.kill();
        panic!("daemon did not exit after SIGTERM");
    });
    assert!(status.success(), "daemon exited with {status}");
    assert!(
        !socket.exists(),
        "daemon left the socket behind: {}",
        socket.display()
    );
    assert!(db.exists(), "daemon did not persist its database");

    let _ = std::fs::remove_dir_all(&dir);
}
