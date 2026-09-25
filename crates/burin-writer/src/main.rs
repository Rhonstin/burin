//! Privileged writer process.
//!
//! The GUI runs unprivileged and starts this binary through pkexec, UAC or
//! osascript. It re-validates every target on its own (never trusting the
//! GUI's view of the drives), writes and verifies the image, and streams
//! progress back as JSON lines, either over a loopback TCP connection
//! (`--ipc`) or on stdout.

#![cfg_attr(windows, windows_subsystem = "windows")]

use std::io::{self, BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use clap::Parser;
use burin_core::constraints::{self, Status};
use burin_core::drive::{self, Drive, ListOptions};
use burin_core::protocol::{CANCEL, WriterMessage, exit};
use burin_core::source::{self, Origin};
use burin_core::writer::{self, Event, FlashOptions};

#[derive(Parser)]
#[command(version, about = "Writes a disk image to one or more drives")]
#[command(group = clap::ArgGroup::new("source").required(true).args(["image", "url"]))]
struct Args {
    /// Image file (raw, .gz, .xz, .bz2, .zst or .zip).
    #[arg(long)]
    image: Option<PathBuf>,
    /// Image URL (http or https), streamed straight to the drives.
    #[arg(long)]
    url: Option<String>,
    /// Target drive, e.g. /dev/sdb. Repeat for several drives.
    #[arg(long = "device", required = true)]
    devices: Vec<String>,
    /// Skip reading the drives back after writing.
    #[arg(long)]
    no_verify: bool,
    /// Eject the drives when done.
    #[arg(long)]
    eject: bool,
    /// Permit drives flagged as system drives (the user confirmed the warning).
    #[arg(long)]
    allow_system: bool,
    /// Permit virtual drives such as loop devices.
    #[arg(long)]
    allow_virtual: bool,
    /// Loopback address of the GUI to report to.
    #[arg(long, requires = "token")]
    ipc: Option<SocketAddr>,
    /// Secret the GUI expects in the first message.
    #[arg(long)]
    token: Option<String>,
}

enum Output {
    Stdout,
    Socket(TcpStream),
}

impl Output {
    fn send(&mut self, message: &WriterMessage) {
        let mut line = serde_json::to_string(message).expect("messages serialize");
        line.push('\n');
        // If the GUI went away the cancel watcher stops the write; nothing to do here.
        let _ = match self {
            Output::Stdout => io::stdout().lock().write_all(line.as_bytes()),
            Output::Socket(stream) => stream.write_all(line.as_bytes()),
        };
    }
}

fn main() -> ExitCode {
    let args = Args::parse();
    let cancel = Arc::new(AtomicBool::new(false));

    let mut out = match connect(&args, &cancel) {
        Ok(out) => out,
        Err(e) => {
            eprintln!("burin-writer: {e}");
            return ExitCode::from(exit::INVALID as u8);
        }
    };

    let code = run(&args, &mut out, &cancel);
    ExitCode::from(code as u8)
}

fn connect(args: &Args, cancel: &Arc<AtomicBool>) -> io::Result<Output> {
    let Some(addr) = args.ipc else {
        watch_for_cancel(Box::new(io::stdin()), cancel.clone(), false);
        return Ok(Output::Stdout);
    };
    if !addr.ip().is_loopback() {
        return Err(io::Error::other("--ipc must be a loopback address"));
    }
    let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(10))?;
    stream.set_nodelay(true)?;
    watch_for_cancel(Box::new(stream.try_clone()?), cancel.clone(), true);
    let mut out = Output::Socket(stream);
    out.send(&WriterMessage::Hello {
        token: args.token.clone().unwrap_or_default(),
        pid: std::process::id(),
    });
    Ok(out)
}

/// How long a cancelled write may take to wind down (e.g. a stalled
/// download blocking a read) before the process exits anyway.
const CANCEL_GRACE: Duration = Duration::from_secs(10);

impl Args {
    fn origin(&self) -> Origin<'_> {
        match (&self.image, &self.url) {
            (Some(path), _) => Origin::File(path),
            (None, Some(url)) => Origin::Url(url),
            (None, None) => unreachable!("clap requires one source"),
        }
    }
}

/// Cancels on a `cancel` line. On a socket, losing the GUI also cancels.
fn watch_for_cancel(input: Box<dyn io::Read + Send>, cancel: Arc<AtomicBool>, cancel_on_eof: bool) {
    std::thread::spawn(move || {
        let mut requested = false;
        for line in BufReader::new(input).lines() {
            match line {
                Ok(l) if l.trim() == CANCEL => {
                    requested = true;
                    break;
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
        if requested || cancel_on_eof {
            cancel.store(true, Ordering::Relaxed);
            std::thread::sleep(CANCEL_GRACE);
            std::process::exit(exit::CANCELLED);
        }
    });
}

fn run(args: &Args, out: &mut Output, cancel: &AtomicBool) -> i32 {
    let targets = match validate(args) {
        Ok(t) => t,
        Err(message) => {
            out.send(&WriterMessage::Error { message });
            return exit::INVALID;
        }
    };
    for t in &targets {
        out.send(&WriterMessage::Log { message: format!("Target: {} ({})", t.device, t.description) });
    }

    let source = match source::open(args.origin()) {
        Ok(s) => s,
        Err(e) => {
            out.send(&WriterMessage::Error { message: e.to_string() });
            return exit::INVALID;
        }
    };
    let options = FlashOptions { verify: !args.no_verify, eject_on_success: args.eject, ..Default::default() };

    let mut sink = |event: Event| {
        out.send(&match event {
            Event::Progress(p) => WriterMessage::Progress(p),
            Event::Fail(f) => WriterMessage::Fail(f),
            Event::Log(message) => WriterMessage::Log { message },
        })
    };
    let outcome = writer::flash(source, &targets, &options, cancel, &mut sink);
    match outcome {
        Ok(result) => {
            let code = if result.cancelled {
                exit::CANCELLED
            } else if result.failed.is_empty() {
                exit::SUCCESS
            } else {
                exit::FAILED
            };
            out.send(&WriterMessage::Done(result));
            code
        }
        Err(e) => {
            out.send(&WriterMessage::Error { message: e.to_string() });
            exit::FAILED
        }
    }
}

/// Resolves every requested device against a fresh drive listing and applies
/// the same rules as the GUI. Anything unknown or unsafe is refused.
fn validate(args: &Args) -> Result<Vec<Drive>, String> {
    let image = source::inspect(args.origin()).map_err(|e| e.to_string())?;
    let drives = drive::list(ListOptions { include_virtual: args.allow_virtual }).map_err(|e| e.to_string())?;

    let mut targets: Vec<Drive> = Vec::new();
    for requested in &args.devices {
        let drive = drives
            .iter()
            .find(|d| &d.device == requested || &d.raw == requested)
            .ok_or_else(|| format!("{requested} is not a drive that can be flashed"))?;
        if targets.iter().any(|t| t.device == drive.device) {
            continue;
        }
        for status in constraints::statuses(drive, Some(&image)) {
            let refused = match status {
                Status::System => !args.allow_system,
                s => s.is_error(),
            };
            if refused {
                return Err(format!("refusing to write to {}: {}", drive.device, describe(status)));
            }
        }
        targets.push(drive.clone());
    }
    Ok(targets)
}

fn describe(status: Status) -> &'static str {
    match status {
        Status::Locked => "the drive is write-protected",
        Status::TooSmall => "the drive is too small for the image",
        Status::ContainsImage => "the image is stored on this drive",
        Status::System => "it is a system drive",
        Status::Large => "it is a large drive",
    }
}
