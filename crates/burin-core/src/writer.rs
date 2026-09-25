//! Multi-destination writing with read-back verification.
//!
//! The source is decompressed once on the calling thread and every chunk is
//! fanned out to one writer thread per destination. A destination that fails
//! is dropped while the others carry on, like `etcher-sdk`'s multi-write.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use xxhash_rust::xxh3::Xxh3;

use crate::aligned::AlignedBuf;
use crate::device::{self, Device};
use crate::drive::Drive;
use crate::error::IoResultExt;
use crate::source::{Compression, OpenSource};
use crate::{Error, Result};

const QUEUE_DEPTH: usize = 4;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);

#[derive(Debug, Clone)]
pub struct FlashOptions {
    pub verify: bool,
    /// Unmount the drives' volumes before writing.
    pub unmount: bool,
    pub eject_on_success: bool,
    pub chunk_size: usize,
}

impl Default for FlashOptions {
    fn default() -> Self {
        Self { verify: true, unmount: true, eject_on_success: false, chunk_size: 4 << 20 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Stage {
    Flashing,
    Verifying,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    pub stage: Stage,
    /// Image bytes written (or verified) on the slowest active drive.
    pub position: u64,
    pub total: Option<u64>,
    pub percentage: Option<f64>,
    /// Bytes per second.
    pub speed: f64,
    /// Seconds remaining in this stage.
    pub eta: Option<f64>,
    pub active: u32,
    pub failed: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceFailure {
    pub device: String,
    pub error: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlashResult {
    pub bytes_written: u64,
    pub successful: Vec<String>,
    pub failed: Vec<DeviceFailure>,
    pub cancelled: bool,
    /// xxh3-128 of the image data, hex encoded.
    pub checksum: Option<String>,
    pub duration_secs: f64,
}

#[derive(Debug, Clone)]
pub enum Event {
    Progress(Progress),
    Fail(DeviceFailure),
    Log(String),
}

type Sink<'a> = &'a mut dyn FnMut(Event);

struct Target<'a> {
    drive: &'a Drive,
    sender: Option<SyncSender<Arc<AlignedBuf>>>,
    handle: Option<JoinHandle<std::result::Result<Device, String>>>,
    position: Arc<AtomicU64>,
    error: Option<String>,
    _prepared: Option<device::Prepared>,
}

impl Target<'_> {
    fn fail(&mut self, error: String, sink: Sink) {
        if self.error.is_none() {
            sink(Event::Fail(DeviceFailure { device: self.drive.device.clone(), error: error.clone() }));
            self.error = Some(error);
        }
        self.sender = None;
    }

    fn is_active(&self) -> bool {
        self.error.is_none()
    }

    /// Closes the queue and waits for the writer thread.
    fn join(&mut self, sink: Sink) -> Option<Device> {
        self.sender = None;
        let handle = self.handle.take()?;
        match handle.join() {
            Ok(Ok(device)) => Some(device),
            Ok(Err(e)) => {
                self.fail(e, sink);
                None
            }
            Err(_) => {
                self.fail("writer thread panicked".into(), sink);
                None
            }
        }
    }
}

pub fn flash(
    source: OpenSource,
    drives: &[Drive],
    options: &FlashOptions,
    cancel: &AtomicBool,
    sink: Sink,
) -> Result<FlashResult> {
    let started = Instant::now();
    let OpenSource { info, mut reader, consumed } = source;
    sink(Event::Log(format!(
        "Image: {} ({:?}, {} bytes)",
        info.path,
        info.compression,
        info.compressed_size.map_or("unknown".into(), |s| s.to_string())
    )));

    let mut targets: Vec<Target> = drives
        .iter()
        .map(|drive| Target {
            drive,
            sender: None,
            handle: None,
            position: Arc::new(AtomicU64::new(0)),
            error: None,
            _prepared: None,
        })
        .collect();

    for target in &mut targets {
        match open_target(target.drive, options) {
            Ok((prepared, dev)) => {
                let (tx, rx) = sync_channel::<Arc<AlignedBuf>>(QUEUE_DEPTH);
                let position = target.position.clone();
                let name = format!("writer {}", target.drive.device);
                let handle = thread::Builder::new().name(name).spawn(move || {
                    let mut dev = dev;
                    for chunk in rx {
                        dev.write_chunk(&chunk).map_err(|e| e.to_string())?;
                        position.fetch_add(chunk.len() as u64, Ordering::Relaxed);
                    }
                    dev.sync().map_err(|e| format!("cannot flush data: {e}"))?;
                    Ok(dev)
                })?;
                target.sender = Some(tx);
                target.handle = Some(handle);
                target._prepared = Some(prepared);
            }
            Err(e) => target.fail(e.to_string(), sink),
        }
    }

    if !targets.iter().any(Target::is_active) {
        // Every drive failed to open: report those errors, not an empty write.
        return Ok(result(&targets, 0, None, false, started));
    }

    // Percentages: exact image size if known, otherwise compressed bytes consumed.
    let exact_size = info.size.filter(|_| !info.is_size_estimated);
    let compressed_total = info.compressed_size.filter(|_| info.compression != Compression::None);
    let use_consumed = exact_size.is_none() && compressed_total.is_some();
    let mut meter = Meter::new(Stage::Flashing, exact_size.or(info.size));

    let mut hasher = Xxh3::new();
    let mut total: u64 = 0;
    let mut read_error = None;
    let mut cancelled = false;

    while targets.iter().any(Target::is_active) {
        if cancel.load(Ordering::Relaxed) {
            cancelled = true;
            break;
        }
        let mut buf = AlignedBuf::new(options.chunk_size);
        let n = match buf.fill_from(&mut reader) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => {
                read_error = Some(Error::Validation(format!("error reading the image: {e}")));
                break;
            }
        };
        hasher.update(&buf);
        total += n as u64;
        let chunk = Arc::new(buf);
        for target in &mut targets {
            let failed = match &target.sender {
                Some(tx) => tx.send(chunk.clone()).is_err(),
                None => false,
            };
            if failed {
                // The thread quit early: collect its error.
                target.join(sink);
            }
        }
        if meter.due() {
            let percentage = use_consumed
                .then(|| ratio(consumed.load(Ordering::Relaxed), compressed_total.unwrap_or(0)));
            sink(Event::Progress(meter.progress(slowest(&targets), percentage, &targets)));
        }
    }

    let mut devices: Vec<Option<Device>> = targets.iter_mut().map(|t| t.join(sink)).collect();

    if let Some(e) = read_error {
        return Err(e);
    }
    if cancelled {
        return Ok(result(&targets, total, None, true, started));
    }
    if let Some(expected) = info.size.filter(|_| !info.is_size_estimated)
        && total != expected
        && targets.iter().any(Target::is_active)
    {
        return Err(Error::Validation(format!(
            "the image ended after {total} bytes, expected {expected}; it may be truncated"
        )));
    }
    let checksum = hasher.digest128();
    sink(Event::Log(format!("Wrote {total} bytes, xxh3-128 {checksum:032x}")));

    if options.verify && total > 0 {
        // Release the write handles before re-opening the devices.
        devices.iter_mut().for_each(|d| drop(d.take()));
        cancelled = verify(&mut targets, total, checksum, options, cancel, sink);
        if cancelled {
            return Ok(result(&targets, total, Some(checksum), true, started));
        }
    }
    drop(devices);

    for target in targets.iter().filter(|t| t.is_active()) {
        device::finish(target.drive, options.eject_on_success);
    }
    Ok(result(&targets, total, Some(checksum), false, started))
}

fn open_target(drive: &Drive, options: &FlashOptions) -> Result<(device::Prepared, Device)> {
    let prepared = if options.unmount { device::prepare(drive)? } else { device::Prepared::none() };
    let dev = Device::open_write(drive)?;
    Ok((prepared, dev))
}

/// Reads every successful drive back in parallel and compares checksums.
/// Returns `true` if cancelled.
fn verify(
    targets: &mut [Target],
    total: u64,
    expected: u128,
    options: &FlashOptions,
    cancel: &AtomicBool,
    sink: Sink,
) -> bool {
    let mut meter = Meter::new(Stage::Verifying, Some(total));
    let outcomes: Mutex<Vec<(usize, Result<()>)>> = Mutex::new(Vec::new());
    let mut cancelled = false;

    thread::scope(|scope| {
        for (index, target) in targets.iter().enumerate().filter(|(_, t)| t.is_active()) {
            let drive = target.drive;
            let position = target.position.clone();
            position.store(0, Ordering::Relaxed);
            let outcomes = &outcomes;
            scope.spawn(move || {
                let outcome = read_back(drive, total, options.chunk_size, &position, cancel)
                    .and_then(|hash| {
                        if hash == expected {
                            Ok(())
                        } else {
                            Err(Error::VerificationFailed { device: drive.device.clone() })
                        }
                    });
                outcomes.lock().unwrap().push((index, outcome));
            });
        }

        let running = targets.iter().filter(|t| t.is_active()).count();
        while outcomes.lock().unwrap().len() < running {
            thread::sleep(Duration::from_millis(50));
            if meter.due() {
                sink(Event::Progress(meter.progress(slowest(targets), None, targets)));
            }
        }
    });

    for (index, outcome) in outcomes.into_inner().unwrap() {
        match outcome {
            Ok(()) => {}
            Err(Error::Cancelled) => cancelled = true,
            Err(e) => targets[index].fail(e.to_string(), sink),
        }
    }
    cancelled
}

fn read_back(
    drive: &Drive,
    total: u64,
    chunk_size: usize,
    position: &AtomicU64,
    cancel: &AtomicBool,
) -> Result<u128> {
    let mut dev = Device::open_read(drive)?;
    let mut buf = AlignedBuf::new(chunk_size);
    let mut hasher = Xxh3::new();
    let mut done: u64 = 0;
    while done < total {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let want = (total - done).min(buf.capacity() as u64) as usize;
        let n = dev
            .read_chunk(&mut buf, want)
            .context(|| format!("read-back of {} failed", drive.device))?;
        if n == 0 {
            return Err(Error::Validation(format!("read-back of {} ended early at byte {done}", drive.device)));
        }
        hasher.update(&buf);
        done += n as u64;
        position.store(done, Ordering::Relaxed);
    }
    Ok(hasher.digest128())
}

fn slowest(targets: &[Target]) -> u64 {
    targets
        .iter()
        .filter(|t| t.is_active())
        .map(|t| t.position.load(Ordering::Relaxed))
        .min()
        .unwrap_or(0)
}

fn ratio(done: u64, total: u64) -> f64 {
    if total == 0 { 0.0 } else { (done as f64 / total as f64 * 100.0).min(100.0) }
}

fn result(
    targets: &[Target],
    bytes_written: u64,
    checksum: Option<u128>,
    cancelled: bool,
    started: Instant,
) -> FlashResult {
    FlashResult {
        bytes_written,
        successful: targets
            .iter()
            .filter(|t| t.is_active() && !cancelled)
            .map(|t| t.drive.device.clone())
            .collect(),
        failed: targets
            .iter()
            .filter_map(|t| {
                t.error
                    .as_ref()
                    .map(|e| DeviceFailure { device: t.drive.device.clone(), error: e.clone() })
            })
            .collect(),
        cancelled,
        checksum: checksum.map(|c| format!("{c:032x}")),
        duration_secs: started.elapsed().as_secs_f64(),
    }
}

/// Throttled progress with a smoothed speed estimate.
struct Meter {
    stage: Stage,
    total: Option<u64>,
    last_emit: Option<Instant>,
    last_position: u64,
    speed: f64,
}

impl Meter {
    fn new(stage: Stage, total: Option<u64>) -> Self {
        Self { stage, total, last_emit: None, last_position: 0, speed: 0.0 }
    }

    fn due(&self) -> bool {
        self.last_emit.is_none_or(|t| t.elapsed() >= PROGRESS_INTERVAL)
    }

    fn progress(&mut self, position: u64, percentage: Option<f64>, targets: &[Target]) -> Progress {
        let now = Instant::now();
        if let Some(last) = self.last_emit {
            let dt = now.duration_since(last).as_secs_f64();
            if dt > 0.0 {
                let instant = position.saturating_sub(self.last_position) as f64 / dt;
                self.speed = if self.speed == 0.0 { instant } else { self.speed * 0.8 + instant * 0.2 };
            }
        }
        self.last_emit = Some(now);
        self.last_position = position;

        let percentage = percentage.or_else(|| self.total.map(|t| ratio(position, t)));
        let eta = match (self.total, self.speed > 0.0) {
            (Some(total), true) => Some(total.saturating_sub(position) as f64 / self.speed),
            _ => None,
        };
        Progress {
            stage: self.stage,
            position,
            total: self.total,
            percentage,
            speed: self.speed,
            eta,
            active: targets.iter().filter(|t| t.is_active()).count() as u32,
            failed: targets.iter().filter(|t| !t.is_active()).count() as u32,
        }
    }
}
