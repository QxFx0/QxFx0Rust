//! `qxfx0 serve` — the canonical long-lived process (ADR-0043 U1).
//!
//! A synchronous unix-socket server speaking one JSON object per line:
//! a request `{"session_id":"…","text":"…"}` is answered with
//! `{"session_id","turn","response","blocked"}` or `{"error":"…"}`. Every
//! turn is the exact journal sequence the CLI runs — load state, process
//! with `TurnOptions`, stamp the practice calendar, persist — so responses
//! are byte-identical to `qxfx0 turn` on the same session. The daemon does
//! not change determinism; it changes who pays initialization. The
//! morphology blobs and the seed graph are built once per process instead
//! of once per turn, which removes the ~200–450 ms cold-init class from
//! every turn after the first.
//!
//! Concurrency model: one OS thread per connection (std threads only — the
//! workspace stays no-async), and a single database worker thread that owns
//! the only `Persistence` handle. Turns execute strictly sequentially in
//! the worker: there is no cross-connection SQLite locking, no lock
//! hierarchy, and same-session turns are serialized by construction. A
//! hung client blocks only its own connection, never the listener and
//! never other sessions' progress beyond queue order.
//!
//! The daemon is a local trust boundary, so the transport is bounded:
//! the socket is `0600`, a newly created parent directory is `0700`,
//! request lines are capped ([`DEFAULT_MAX_REQUEST_BYTES`]), idle and
//! write operations have timeouts, and at most
//! [`DEFAULT_MAX_CONNECTIONS`] clients are admitted at once. Shutdown is
//! cooperative: [`serve_until`] stops accepting, waits for in-flight
//! connections up to a grace period, and removes the socket file.

use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use qxfx0_codex::journal::{load_or_create_state, save_journal_state};
use qxfx0_persistence::Persistence;
use qxfx0_pipeline::{process_turn_with_options, RendererAuthority, TurnInput, TurnOptions};
use qxfx0_types::system_state::SystemState;
use serde::{Deserialize, Serialize};

/// Maximum bytes in one request line, excluding the terminating newline.
pub const DEFAULT_MAX_REQUEST_BYTES: usize = 64 * 1024;
/// Maximum simultaneously admitted client connections.
pub const DEFAULT_MAX_CONNECTIONS: usize = 64;
/// How long a connection may sit idle between request lines.
pub const DEFAULT_READ_TIMEOUT: Duration = Duration::from_secs(300);
/// How long a single reply write may block on a slow client.
pub const DEFAULT_WRITE_TIMEOUT: Duration = Duration::from_secs(30);
/// How long shutdown waits for in-flight connections before returning.
pub const DEFAULT_SHUTDOWN_GRACE: Duration = Duration::from_secs(10);

/// Transport bounds for one daemon process. The defaults are the production
/// contract; tests and embedders may lower them explicitly.
#[derive(Debug, Clone)]
pub struct ServeConfig {
    pub max_request_bytes: usize,
    pub max_connections: usize,
    pub read_timeout: Duration,
    pub write_timeout: Duration,
    pub shutdown_grace: Duration,
}

impl Default for ServeConfig {
    fn default() -> Self {
        Self {
            max_request_bytes: DEFAULT_MAX_REQUEST_BYTES,
            max_connections: DEFAULT_MAX_CONNECTIONS,
            read_timeout: DEFAULT_READ_TIMEOUT,
            write_timeout: DEFAULT_WRITE_TIMEOUT,
            shutdown_grace: DEFAULT_SHUTDOWN_GRACE,
        }
    }
}

/// One line in: what the client asks for.
#[derive(Debug, Deserialize)]
pub struct ServeRequest {
    pub session_id: String,
    pub text: String,
}

/// One line out: what a completed turn produced.
#[derive(Debug, Serialize)]
pub struct ServeResponse {
    pub session_id: String,
    pub turn: usize,
    pub response: String,
    pub blocked: bool,
}

/// One line out on a rejected request. A rejected request mutates nothing.
#[derive(Debug, Serialize)]
pub struct ServeError {
    pub error: String,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Reply {
    Turn(ServeResponse),
    Error(ServeError),
}

/// A parsed request plus the channel its reply arrives on.
struct Job {
    request: ServeRequest,
    reply_to: mpsc::Sender<Reply>,
}

/// Keeps the admitted-connection count accurate even if a handler panics.
struct ActiveConnection {
    active: Arc<AtomicUsize>,
}

impl Drop for ActiveConnection {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Session-id policy mirrors the persistence boundary: a turn is rejected
/// without mutation on an empty id, control characters, or length > 128.
fn valid_session_id(session_id: &str) -> bool {
    !session_id.is_empty() && session_id.len() <= 128 && !session_id.chars().any(|c| c.is_control())
}

/// Bind the socket, removing a stale socket file left by a previous run.
/// Refuses to touch the path if something is still listening there.
///
/// The socket is created with mode `0600`. Missing parent components are
/// created with mode `0700`; an existing directory is left untouched so a
/// caller can deliberately place the socket in a managed location.
pub fn bind(socket_path: &Path) -> std::io::Result<UnixListener> {
    if socket_path.exists() {
        // A live listener answers; a stale file does not. Only replace the
        // file when nothing answers.
        if UnixStream::connect(socket_path).is_ok() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AddrInUse,
                format!("another daemon is listening at {}", socket_path.display()),
            ));
        }
        std::fs::remove_file(socket_path)?;
    }
    if let Some(parent) = socket_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(parent)?;
        }
    }
    let listener = UnixListener::bind(socket_path)?;
    if let Err(error) =
        std::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(0o600))
    {
        let _ = std::fs::remove_file(socket_path);
        return Err(error);
    }
    Ok(listener)
}

/// Serve connections forever with the production transport bounds. Returns
/// only on a fatal accept error or when the listener is closed; per-connection
/// errors are logged to stderr and never stop the daemon.
pub fn serve(listener: UnixListener, db_path: &str) -> std::io::Result<()> {
    static NEVER_SHUTDOWN: AtomicBool = AtomicBool::new(false);
    serve_until(listener, db_path, &ServeConfig::default(), &NEVER_SHUTDOWN)
}

/// Serve until `shutdown` becomes true, then stop accepting, drain in-flight
/// connections for at most `config.shutdown_grace`, and remove the socket
/// file. Per-connection errors never stop the daemon.
pub fn serve_until(
    listener: UnixListener,
    db_path: &str,
    config: &ServeConfig,
    shutdown: &AtomicBool,
) -> std::io::Result<()> {
    if config.max_connections == 0 {
        return Err(std::io::Error::new(
            ErrorKind::InvalidInput,
            "max_connections must be greater than zero",
        ));
    }
    if config.max_request_bytes == 0 {
        return Err(std::io::Error::new(
            ErrorKind::InvalidInput,
            "max_request_bytes must be greater than zero",
        ));
    }

    listener.set_nonblocking(true)?;
    let socket_path = listener
        .local_addr()
        .ok()
        .and_then(|address| address.as_pathname().map(Path::to_path_buf));

    let (job_tx, job_rx) = mpsc::channel::<Job>();
    // The single database worker: owns the only Persistence handle, runs
    // one turn at a time, forever.
    let worker_db_path = db_path.to_string();
    std::thread::spawn(move || match Persistence::open(&worker_db_path) {
        Ok(db) => {
            while let Ok(job) = job_rx.recv() {
                // A panic in one turn must not poison the daemon or the
                // connection's state. Unwinding rolls back any open
                // transaction; the connection stays usable for the next job.
                let reply = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    turn_reply(&db, &job.request)
                }))
                .unwrap_or_else(|_| error_reply("internal error while processing the turn".into()));
                let _ = job.reply_to.send(reply);
            }
        }
        Err(error) => {
            eprintln!("serve: database open failed: {error}");
            // Drain the queue so every waiting client gets an error reply
            // instead of a hang.
            while let Ok(job) = job_rx.recv() {
                let _ = job
                    .reply_to
                    .send(error_reply(format!("database open failed: {error}")));
            }
        }
    });

    let active = Arc::new(AtomicUsize::new(0));
    while !shutdown.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => {
                if let Err(error) = stream.set_nonblocking(false) {
                    eprintln!("serve: could not restore blocking mode: {error}");
                    continue;
                }
                let previous = active.fetch_add(1, Ordering::SeqCst);
                if previous >= config.max_connections {
                    active.fetch_sub(1, Ordering::SeqCst);
                    reject_at_capacity(stream, config);
                    continue;
                }
                let guard = ActiveConnection {
                    active: Arc::clone(&active),
                };
                let job_tx = job_tx.clone();
                let config = config.clone();
                std::thread::spawn(move || {
                    let _guard = guard;
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        handle_connection(stream, &job_tx, &config)
                    }));
                    match result {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) if !is_disconnect(&error) => {
                            eprintln!("serve: connection ended: {error}");
                        }
                        Ok(Err(_)) => {}
                        Err(_) => eprintln!("serve: connection handler panicked"),
                    }
                });
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => {
                drop(listener);
                remove_socket(socket_path.as_deref());
                return Err(error);
            }
        }
    }

    // Close the listener before draining so no new clients are admitted.
    drop(listener);
    let deadline = Instant::now() + config.shutdown_grace;
    while active.load(Ordering::SeqCst) > 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    remove_socket(socket_path.as_deref());
    Ok(())
}

fn remove_socket(path: Option<&Path>) {
    if let Some(path) = path {
        let _ = std::fs::remove_file(path);
    }
}

fn reject_at_capacity(stream: UnixStream, config: &ServeConfig) {
    let _ = stream.set_write_timeout(Some(config.write_timeout));
    let mut stream = stream;
    let _ = write_reply(
        &mut stream,
        error_reply(format!(
            "server is at its connection limit ({})",
            config.max_connections
        )),
    );
}

fn handle_connection(
    stream: UnixStream,
    job_tx: &mpsc::Sender<Job>,
    config: &ServeConfig,
) -> std::io::Result<()> {
    stream.set_read_timeout(Some(config.read_timeout))?;
    stream.set_write_timeout(Some(config.write_timeout))?;
    let reader_stream = stream.try_clone()?;
    let mut reader = BufReader::new(reader_stream);
    let mut writer = stream;
    loop {
        match read_bounded_line(&mut reader, config.max_request_bytes) {
            Ok(ReadLine::Eof) => return Ok(()),
            Ok(ReadLine::TooLong) => {
                write_reply(
                    &mut writer,
                    error_reply(format!(
                        "request line exceeds {} bytes",
                        config.max_request_bytes
                    )),
                )?;
                // The rest of an oversized line is unparseable framing, so
                // close instead of treating its tail as a new request.
                return Ok(());
            }
            Ok(ReadLine::InvalidUtf8) => {
                write_reply(
                    &mut writer,
                    error_reply("request line is not valid UTF-8".into()),
                )?;
            }
            Ok(ReadLine::Line(line)) => {
                if line.trim().is_empty() {
                    continue;
                }
                let reply = match serde_json::from_str::<ServeRequest>(&line) {
                    Ok(request) => {
                        let (reply_tx, reply_rx) = mpsc::channel();
                        match job_tx.send(Job {
                            request,
                            reply_to: reply_tx,
                        }) {
                            Ok(()) => match reply_rx.recv() {
                                Ok(reply) => reply,
                                Err(_) => error_reply("database worker is gone".into()),
                            },
                            Err(_) => error_reply("database worker is gone".into()),
                        }
                    }
                    Err(error) => error_reply(format!("malformed request line: {error}")),
                };
                write_reply(&mut writer, reply)?;
            }
            Err(error) if is_timeout(&error) => return Ok(()),
            Err(error) => return Err(error),
        }
    }
}

enum ReadLine {
    Eof,
    Line(String),
    InvalidUtf8,
    TooLong,
}

/// Read one newline-terminated line without ever buffering more than
/// `max_request_bytes + 1`. An over-long line is reported, not truncated:
/// silently parsing a truncated JSON object would make framing ambiguous.
fn read_bounded_line(reader: &mut BufReader<UnixStream>, max: usize) -> std::io::Result<ReadLine> {
    let mut buffer = Vec::new();
    let limit = u64::try_from(max.saturating_add(1)).unwrap_or(u64::MAX);
    let read = reader.take(limit).read_until(b'\n', &mut buffer)?;
    if read == 0 {
        return Ok(ReadLine::Eof);
    }
    // `max + 1` is allowed only when the extra byte is the newline itself.
    let too_long = if buffer.last() == Some(&b'\n') {
        buffer.len() > max.saturating_add(1)
    } else {
        buffer.len() > max
    };
    if too_long {
        return Ok(ReadLine::TooLong);
    }
    if buffer.last() == Some(&b'\n') {
        buffer.pop();
    }
    if buffer.last() == Some(&b'\r') {
        buffer.pop();
    }
    match String::from_utf8(buffer) {
        Ok(line) => Ok(ReadLine::Line(line)),
        Err(_) => Ok(ReadLine::InvalidUtf8),
    }
}

fn write_reply(writer: &mut UnixStream, reply: Reply) -> std::io::Result<()> {
    let encoded = serde_json::to_string(&reply).map_err(io_err)?;
    writer.write_all(encoded.as_bytes())?;
    writer.write_all(b"\n")?;
    writer.flush()
}

fn is_timeout(error: &std::io::Error) -> bool {
    matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut)
}

fn is_disconnect(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::BrokenPipe
            | ErrorKind::ConnectionReset
            | ErrorKind::ConnectionAborted
            | ErrorKind::UnexpectedEof
            | ErrorKind::TimedOut
            | ErrorKind::WouldBlock
    )
}

fn turn_reply(db: &Persistence, request: &ServeRequest) -> Reply {
    if !valid_session_id(&request.session_id) {
        return error_reply("session id must be 1-128 chars without control characters".into());
    }
    let mut state: SystemState = match load_or_create_state(db, &request.session_id) {
        Ok(state) => state,
        Err(error) => return error_reply(format!("state load failed: {error}")),
    };
    let input = TurnInput {
        raw_text: request.text.clone(),
        session_id: request.session_id.clone(),
    };
    let output = process_turn_with_options(
        &input,
        &mut state,
        TurnOptions::new().with_renderer(RendererAuthority::AuditedPlan),
    );
    if let Err(error) = save_journal_state(db, &request.session_id, &mut state) {
        return error_reply(format!("state save failed: {error}"));
    }
    Reply::Turn(ServeResponse {
        session_id: request.session_id.clone(),
        turn: state.dialogue.turn_count,
        response: output.response,
        blocked: output.blocked,
    })
}

fn error_reply(message: String) -> Reply {
    Reply::Error(ServeError { error: message })
}

fn io_err(error: serde_json::Error) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, error)
}
