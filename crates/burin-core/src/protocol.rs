//! Messages exchanged between the GUI and the privileged `burin-writer`.
//!
//! The writer sends one JSON object per line. The GUI may send the line
//! `cancel`; closing the connection also cancels.

use serde::{Deserialize, Serialize};

use crate::writer::{DeviceFailure, FlashResult, Progress};

pub const CANCEL: &str = "cancel";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum WriterMessage {
    /// First message on a connection; proves the writer was started by us.
    Hello { token: String, pid: u32 },
    Log { message: String },
    Progress(Progress),
    Fail(DeviceFailure),
    Done(FlashResult),
    /// Fatal error before or during flashing.
    Error { message: String },
}

/// Exit codes of `burin-writer`.
pub mod exit {
    pub const SUCCESS: i32 = 0;
    /// Some or all drives failed.
    pub const FAILED: i32 = 1;
    /// Bad arguments or refused targets; nothing was written.
    pub const INVALID: i32 = 2;
    pub const CANCELLED: i32 = 3;
}
