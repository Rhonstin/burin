//! Runs a flash: starts the privileged writer, accepts its loopback
//! connection and forwards its messages to the UI over a channel.
//!
//! Same logic as `src-tauri/src/flash.rs`; only the event sink differs
//! (a futures channel instead of `AppHandle::emit`).

use std::io::{self, BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use burin_core::protocol::{CANCEL, WriterMessage};
use burin_core::source::SourceKind;
use burin_core::writer::FlashResult;
use burin_core::writer::{DeviceFailure, Progress};
use futures::channel::mpsc::UnboundedSender;

use crate::elevate::{self, Elevated, Exit};

/// How long the user may take to answer the password prompt.
const AUTH_TIMEOUT: Duration = Duration::from_secs(300);
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);

/// Everything the UI hears about a running flash.
#[derive(Debug, Clone)]
pub enum FlashEvent {
    Progress(Progress),
    Fail(DeviceFailure),
    Log(String),
    Finished(FlashFinished),
}

/// Handle to a running flash; dropping it does not stop the flash.
pub struct FlashHandle {
    session: Arc<Session>,
}

#[derive(Default)]
struct Session {
    cancelled: AtomicBool,
    stream: Mutex<Option<TcpStream>>,
}

#[derive(Debug, Clone)]
pub struct FlashRequest {
    /// File path or URL, depending on `kind`.
    pub image: String,
    pub kind: SourceKind,
    pub devices: Vec<String>,
    pub verify: bool,
    pub eject: bool,
    /// The user confirmed the system-drive warning.
    pub allow_system: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinishStatus {
    Success,
    Partial,
    Failed,
    Cancelled,
    Error,
}

#[derive(Debug, Clone)]
pub struct FlashFinished {
    pub status: FinishStatus,
    pub result: Option<FlashResult>,
    pub error: Option<String>,
}

impl FlashFinished {
    fn error(message: impl Into<String>) -> Self {
        Self { status: FinishStatus::Error, result: None, error: Some(message.into()) }
    }

    fn cancelled() -> Self {
        Self { status: FinishStatus::Cancelled, result: None, error: None }
    }
}

/// Starts the writer on a background thread. Events (ending with exactly one
/// `Finished`) arrive on `events`.
pub fn start(request: FlashRequest, events: UnboundedSender<FlashEvent>) -> Result<FlashHandle, String> {
    if request.devices.is_empty() {
        return Err("no target drives selected".into());
    }
    let writer = writer_path().map_err(|e| format!("cannot find burin-writer: {e}"))?;
    let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|e| e.to_string())?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let token = random_token();
    let args = writer_args(&request, &listener, &token).map_err(|e| e.to_string())?;

    let session = Arc::new(Session::default());
    let handle = FlashHandle { session: session.clone() };
    thread::Builder::new()
        .name("flash".into())
        .spawn(move || {
            let emit = |event| {
                let _ = events.unbounded_send(event);
            };
            let finished = run(&emit, &session, &listener, &token, &writer, &args);
            emit(FlashEvent::Finished(finished));
        })
        .map_err(|e| e.to_string())?;
    Ok(handle)
}

impl FlashHandle {
    pub fn cancel(&self) {
        let session = &self.session;
        session.cancelled.store(true, Ordering::Relaxed);
        if let Some(stream) = session.stream.lock().unwrap().as_mut() {
            let _ = stream.write_all(format!("{CANCEL}\n").as_bytes());
        }
    }
}

fn writer_args(request: &FlashRequest, listener: &TcpListener, token: &str) -> io::Result<Vec<String>> {
    let flag = match request.kind {
        SourceKind::File => "--image",
        SourceKind::Url => "--url",
    };
    let mut args = vec![flag.to_owned(), request.image.clone()];
    for device in &request.devices {
        args.extend(["--device".to_owned(), device.clone()]);
    }
    if !request.verify {
        args.push("--no-verify".into());
    }
    if request.eject {
        args.push("--eject".into());
    }
    if request.allow_system {
        args.push("--allow-system".into());
    }
    if crate::show_virtual_drives() {
        args.push("--allow-virtual".into());
    }
    args.extend([
        "--ipc".to_owned(),
        listener.local_addr()?.to_string(),
        "--token".to_owned(),
        token.to_owned(),
    ]);
    Ok(args)
}

fn run(
    emit: &dyn Fn(FlashEvent),
    session: &Session,
    listener: &TcpListener,
    token: &str,
    writer: &Path,
    args: &[String],
) -> FlashFinished {
    let mut child = match elevate::spawn(writer, args) {
        Ok(child) => child,
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => return FlashFinished::cancelled(),
        Err(e) => return FlashFinished::error(format!("cannot start the writer: {e}")),
    };

    let reader = match accept(session, listener, token, &mut child) {
        Ok(reader) => reader,
        Err(finished) => return *finished,
    };

    let mut result = None;
    let mut error = None;
    let mut failures = Vec::new();
    for line in reader.lines() {
        let Ok(line) = line else { break };
        match serde_json::from_str::<WriterMessage>(&line) {
            Ok(WriterMessage::Progress(p)) => {
                emit(FlashEvent::Progress(p));
            }
            Ok(WriterMessage::Fail(f)) => {
                eprintln!("[writer] {} failed: {}", f.device, f.error);
                failures.push(format!("{}: {}", f.device, f.error));
                emit(FlashEvent::Fail(f));
            }
            Ok(WriterMessage::Log { message }) => {
                eprintln!("[writer] {message}");
                emit(FlashEvent::Log(message));
            }
            Ok(WriterMessage::Done(r)) => result = Some(r),
            Ok(WriterMessage::Error { message }) => error = Some(message),
            Ok(WriterMessage::Hello { .. }) => {}
            Err(e) => eprintln!("[writer] unreadable message ({e}): {line}"),
        }
    }
    session.stream.lock().unwrap().take();
    let exit = wait(&mut child, Duration::from_secs(10));

    match (result, error) {
        (_, Some(message)) if failures.is_empty() => FlashFinished::error(message),
        (_, Some(message)) => FlashFinished::error(format!("{message}\n\n{}", failures.join("\n"))),
        (Some(result), None) => {
            let status = if result.cancelled {
                FinishStatus::Cancelled
            } else if result.failed.is_empty() {
                FinishStatus::Success
            } else if result.successful.is_empty() {
                FinishStatus::Failed
            } else {
                FinishStatus::Partial
            };
            FlashFinished { status, result: Some(result), error: None }
        }
        (None, None) if session.cancelled.load(Ordering::Relaxed) => FlashFinished::cancelled(),
        (None, None) => FlashFinished::error(match exit {
            Some(Exit::Code(code)) => format!("the writer stopped unexpectedly (exit code {code})"),
            Some(Exit::AuthFailed(message)) => message,
            Some(Exit::AuthCancelled) => "authorization was cancelled".into(),
            None => "the writer stopped responding".into(),
        }),
    }
}

/// Waits for the writer to connect back and prove it knows the token.
/// The error is the (boxed) final outcome when it never does.
fn accept(
    session: &Session,
    listener: &TcpListener,
    token: &str,
    child: &mut Elevated,
) -> Result<BufReader<TcpStream>, Box<FlashFinished>> {
    let started = Instant::now();
    loop {
        if session.cancelled.load(Ordering::Relaxed) {
            child.kill();
            return Err(Box::new(FlashFinished::cancelled()));
        }
        match listener.accept() {
            Ok((stream, addr)) if addr.ip().is_loopback() => {
                if let Some(reader) = handshake(stream, token) {
                    let clone = reader.get_ref().try_clone().ok();
                    *session.stream.lock().unwrap() = clone;
                    if session.cancelled.load(Ordering::Relaxed) {
                        // Cancelled between the check above and storing the stream.
                        let _ = reader.get_ref().write_all(format!("{CANCEL}\n").as_bytes());
                    }
                    return Ok(reader);
                }
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(Box::new(FlashFinished::error(format!("IPC failure: {e}")))),
        }
        let outcome = match child.try_wait() {
            Ok(None) => None,
            Ok(Some(Exit::AuthCancelled)) => Some(FlashFinished::cancelled()),
            Ok(Some(Exit::AuthFailed(message))) => Some(FlashFinished::error(message)),
            Ok(Some(Exit::Code(code))) => Some(FlashFinished::error(format!(
                "the writer exited before connecting (exit code {code})"
            ))),
            Err(e) => Some(FlashFinished::error(e.to_string())),
        };
        if let Some(finished) = outcome {
            return Err(Box::new(finished));
        }
        if started.elapsed() > AUTH_TIMEOUT {
            child.kill();
            return Err(Box::new(FlashFinished::error("timed out waiting for authorization")));
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn handshake(stream: TcpStream, token: &str) -> Option<BufReader<TcpStream>> {
    stream.set_nonblocking(false).ok()?;
    stream.set_read_timeout(Some(HELLO_TIMEOUT)).ok()?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    match serde_json::from_str::<WriterMessage>(&line).ok()? {
        WriterMessage::Hello { token: t, .. } if t == token => {
            reader.get_ref().set_read_timeout(None).ok()?;
            Some(reader)
        }
        _ => None,
    }
}

fn wait(child: &mut Elevated, timeout: Duration) -> Option<Exit> {
    let started = Instant::now();
    while started.elapsed() < timeout {
        match child.try_wait() {
            Ok(Some(exit)) => return Some(exit),
            Ok(None) => thread::sleep(Duration::from_millis(100)),
            Err(_) => return None,
        }
    }
    None
}

fn random_token() -> String {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("OS random source");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The writer ships next to the main executable.
/// `BURIN_WRITER` overrides it for development.
fn writer_path() -> io::Result<PathBuf> {
    if let Some(path) = std::env::var_os("BURIN_WRITER") {
        return Ok(PathBuf::from(path));
    }
    let exe = std::env::current_exe()?;
    let path = exe
        .parent()
        .ok_or_else(|| io::Error::other("executable has no parent directory"))?
        .join(format!("burin-writer{}", std::env::consts::EXE_SUFFIX));
    if !path.is_file() {
        return Err(io::Error::new(io::ErrorKind::NotFound, path.display().to_string()));
    }
    #[cfg(target_os = "linux")]
    if std::env::var_os("APPIMAGE").is_some() {
        // root cannot read the user's FUSE mount of the AppImage.
        return copy_out_of_appimage(&path);
    }
    Ok(path)
}

#[cfg(target_os = "linux")]
fn copy_out_of_appimage(path: &std::path::Path) -> io::Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("burin-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    let target = dir.join("burin-writer");
    std::fs::copy(path, &target)?;
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o700))?;
    Ok(target)
}
