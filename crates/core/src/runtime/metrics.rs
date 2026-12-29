//! Bounded aggregates. Use monotonic time for live intervals. Only the
//! aggregates, never an Instant, an argument or an Inbox body, are persisted.
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::{Phase, TaskView, Timings};

pub(super) fn ms(elapsed: Duration) -> u64 {
    elapsed.as_millis() as u64
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Sample {
    pub count: u64,
    pub total: u64,
    pub max: u64,
    pub last: u64,
}

impl Sample {
    pub(super) fn record(&mut self, value: u64) {
        self.count += 1;
        self.total = self.total.saturating_add(value);
        self.max = self.max.max(value);
        self.last = value;
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Metrics {
    pub tool_queue_ms: Sample,
    pub tool_exec_ms: Sample,
    pub hook_ms: Sample,
    pub permission_ms: Sample,
    pub resource_wait_ms: Sample,
    pub capacity_wait_ms: Sample,
    pub dependency_wait_ms: Sample,
    pub message_response_ms: Sample,
    pub steer_boundary_ms: Sample,
    pub handoff_ms: Sample,
    pub resource_contention_count: u64,
    pub conflict_refusal_count: u64,
    pub capacity_refusal_count: u64,
    pub background_slots_in_use: usize,
    pub subagent_slots_in_use: usize,
    pub worktree_setup_ms: Sample,
    pub worktree_setup_failures: u64,
    pub worktree_merge_conflicts: u64,
    pub recovery_count: u64,
    pub recovered_interrupted: u64,
    pub recovered_adopted: u64,
    pub completed_by_kind: BTreeMap<String, u64>,
}

impl Metrics {
    pub(super) fn finish(&mut self, view: &TaskView, admitted: bool) {
        let timing = &view.timing;
        self.tool_queue_ms.record(timing.tool_queue_ms);
        if admitted {
            self.tool_exec_ms.record(timing.tool_exec_ms);
        }
        self.hook_ms.record(timing.hook_ms);
        self.permission_ms.record(timing.permission_ms);
        if timing.dependency_wait_ms != 0 {
            self.dependency_wait_ms.record(timing.dependency_wait_ms);
        }
        let name = serde_json::to_value(view.descriptor.kind).unwrap_or_default();
        *self
            .completed_by_kind
            .entry(name.as_str().unwrap_or("external").to_owned())
            .or_default() += 1;
    }
}

/// Measure the time spent in each phase once, even if a holder changes
/// several times or a handoff is withdrawn before a slot becomes available.
pub(super) struct Clock {
    pub start: Instant,
    since: Instant,
    pub admitted: Option<Instant>,
    pub executed: Option<Instant>,
    pub handoff: Option<Instant>,
    timing: Timings,
    pub contended: bool,
    pub capacity: bool,
}

impl Clock {
    pub fn new() -> Self {
        let start = Instant::now();
        Self {
            start,
            since: start,
            admitted: None,
            executed: None,
            handoff: None,
            timing: Timings::default(),
            contended: false,
            capacity: false,
        }
    }

    pub(super) fn restored(view: &TaskView) -> Self {
        let mut clock = Self::new();
        clock.start = clock
            .start
            .checked_sub(Duration::from_millis(view.elapsed_ms))
            .unwrap_or(clock.start);
        clock.admitted = clock
            .start
            .checked_add(Duration::from_millis(view.timing.tool_queue_ms));
        clock.executed = clock
            .admitted
            .and_then(|t| t.checked_add(Duration::from_millis(view.timing.tool_exec_ms)));
        clock.timing = view.timing.clone();
        clock
    }

    pub fn transition(&mut self, old: &Phase, next: &Phase) {
        let now = Instant::now();
        self.timing = self.at(old, now);
        self.since = now;
        match next {
            Phase::Running => {
                self.admitted.get_or_insert(now);
                self.handoff = None;
            }
            Phase::PostHook => {
                self.executed.get_or_insert(now);
            }
            Phase::Capacity => {
                self.capacity = true;
                self.handoff.get_or_insert(now);
            }
            _ => {}
        }
    }

    pub fn handed_off(&mut self, phase: &Phase, arrived: Option<Instant>) -> u64 {
        let now = Instant::now();
        self.timing = self.at(phase, now);
        self.since = now;
        self.executed.get_or_insert(now);
        let delay = ms(now.duration_since(arrived.or(self.handoff).unwrap_or(now)));
        self.timing.handoff_ms = Some(delay);
        delay
    }

    pub fn at(&self, phase: &Phase, now: Instant) -> Timings {
        let mut t = self.timing.clone();
        let elapsed = ms(now.duration_since(self.since));
        match phase {
            Phase::Preparing | Phase::PostHook => t.hook_ms += elapsed,
            Phase::Permission | Phase::Approval => t.permission_ms += elapsed,
            Phase::Resource { .. } => t.resource_wait_ms += elapsed,
            Phase::Capacity => t.capacity_wait_ms += elapsed,
            Phase::Waiting { .. } | Phase::Question => t.dependency_wait_ms += elapsed,
            _ => {}
        }
        t.tool_queue_ms = ms(self.admitted.unwrap_or(now).duration_since(self.start));
        if let Some(start) = self.admitted {
            t.tool_exec_ms = ms(self
                .executed
                .unwrap_or(now)
                .saturating_duration_since(start));
        }
        t
    }
}
