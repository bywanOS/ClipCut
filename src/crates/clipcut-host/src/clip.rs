//! One Auto Clip at a time, like the one-export-at-a-time [`Exporter`].
//!
//! The editor window and the API server each run long jobs, and an Auto Clip
//! job (download, transcribe, moments, face tracking, project build) holds
//! the machine for minutes. The slot below is the window's side of that
//! discipline: `begin` claims it, `cancel` asks the running job to stop, and
//! the job's [`Job`] drops the claim when it finishes.

use std::sync::Arc;

use crate::jobs::{Job, SingleFlight};

/// The one-at-a-time slot for Auto Clip jobs, mirroring [`Exporter`].
#[derive(Clone)]
pub struct Clipper {
    slot: Arc<SingleFlight>,
}

impl Default for Clipper {
    fn default() -> Self {
        Self::new()
    }
}

impl Clipper {
    /// An empty slot, ready to claim.
    pub fn new() -> Self {
        Self {
            slot: Arc::new(SingleFlight::new()),
        }
    }

    /// Claim the slot for one Auto Clip job, or refuse when one runs already.
    pub fn begin(&self) -> Result<Job, String> {
        self.slot.begin("clip")
    }

    /// Ask the running Auto Clip job, if any, to stop.
    pub fn cancel(&self) {
        self.slot.cancel();
    }

    /// Whether an Auto Clip job is running right now.
    pub fn is_busy(&self) -> bool {
        self.slot.is_busy()
    }
}
