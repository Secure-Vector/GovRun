//! What happened in a team, in order, for the pane's timeline: one bar per
//! member (spawned to finished), arrows for mail and handoffs, marks for
//! board writes and leases.

use std::time::SystemTime;

use crate::Status;

/// Events kept; the oldest go first past this.
pub const MAX_EVENTS: usize = 2_048;

/// One thing that happened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeamEvent {
    pub at: SystemTime,
    pub kind: TeamEventKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TeamEventKind {
    Spawned { name: String, parent: String },
    Finished { name: String, status: Status },
    Mail { from: String, to: String },
    Board { key: String, by: String },
    Handoff { from: String, to: String },
    Lease { path: String, by: String },
}
