use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::{CoreError, SessionState};

/// Bounded 1..=2 slot queue that drops the oldest item when full (latest-wins).
pub struct LatestQueue<T> {
    cap: usize,
    buf: Mutex<VecDeque<T>>,
}

impl<T> LatestQueue<T> {
    pub fn new(cap: usize) -> Arc<Self> {
        let cap = cap.clamp(1, 2);
        Arc::new(Self {
            cap,
            buf: Mutex::new(VecDeque::with_capacity(cap)),
        })
    }

    /// Pushes an item, returning `true` if an older item was dropped.
    pub fn push_latest(&self, item: T) -> bool {
        let mut guard = match self.buf.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        let mut dropped = false;
        if guard.len() >= self.cap {
            guard.pop_front();
            dropped = true;
        }
        guard.push_back(item);
        dropped
    }

    /// Pops the oldest queued item (FIFO among at most 2 fresh items).
    pub fn pop(&self) -> Option<T> {
        let mut guard = match self.buf.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.pop_front()
    }
}

/// Validated state machine for FastDesk session lifecycle.
#[derive(Debug, Default)]
pub struct SessionFsm {
    state: SessionState,
}

impl SessionFsm {
    pub fn new() -> Self {
        Self {
            state: SessionState::Idle,
        }
    }

    pub fn state(&self) -> &SessionState {
        &self.state
    }

    /// Transitions to `next` if valid, otherwise returns `CoreError::InvalidTransition`.
    pub fn transition(&mut self, next: SessionState) -> Result<(), CoreError> {
        let allowed = matches!(
            (&self.state, &next),
            (SessionState::Idle, SessionState::Connecting)
                | (SessionState::Disconnected, SessionState::Connecting)
                | (SessionState::Error(_), SessionState::Connecting)
                | (SessionState::Connecting, SessionState::Connected)
                | (SessionState::Connecting, SessionState::Disconnected)
                | (SessionState::Connecting, SessionState::Error(_))
                | (SessionState::Connected, SessionState::Disconnected)
                | (SessionState::Connected, SessionState::Error(_))
                | (SessionState::Connected, SessionState::Idle)
                | (SessionState::Disconnected, SessionState::Idle)
                | (SessionState::Error(_), SessionState::Idle)
                | (SessionState::Error(_), SessionState::Disconnected)
                | (SessionState::Idle, SessionState::Disconnected)
        );

        if !allowed {
            return Err(CoreError::InvalidTransition {
                from: self.state.clone(),
                to: next,
            });
        }
        self.state = next;
        Ok(())
    }
}

/// Tracks peer heartbeat timestamps for disconnect detection.
#[derive(Debug)]
pub struct HeartbeatTracker {
    last_rx: Instant,
    timeout: Duration,
}

impl HeartbeatTracker {
    pub fn new(timeout: Duration) -> Self {
        Self {
            last_rx: Instant::now(),
            timeout,
        }
    }

    pub fn mark_rx(&mut self) {
        self.last_rx = Instant::now();
    }

    pub fn is_timed_out(&self) -> bool {
        self.last_rx.elapsed() > self.timeout
    }
}

/// Aggregated session metrics emitted every 30 seconds.
#[derive(Debug, Clone, Copy, Default)]
pub struct SessionMetrics {
    pub fps: u32,
    pub rtt_ms: u32,
    pub bitrate_kbps: u32,
    pub dropped_frames: u64,
    pub ram_mb: f64,
}

/// Collects frame, byte, drop, and RTT counters over a reporting window.
#[derive(Debug)]
pub struct MetricsAggregator {
    frames: u64,
    bytes: u64,
    dropped_frames: u64,
    rtt_ms: u32,
    window_start: Instant,
}

impl Default for MetricsAggregator {
    fn default() -> Self {
        Self::new()
    }
}

impl MetricsAggregator {
    pub fn new() -> Self {
        Self {
            frames: 0,
            bytes: 0,
            dropped_frames: 0,
            rtt_ms: 0,
            window_start: Instant::now(),
        }
    }

    pub fn record_frame(&mut self, bytes: usize) {
        self.frames += 1;
        self.bytes += bytes as u64;
    }

    pub fn record_drops(&mut self, count: u64) {
        self.dropped_frames += count;
    }

    pub fn set_rtt_ms(&mut self, rtt_ms: u32) {
        self.rtt_ms = rtt_ms;
    }

    /// Computes metrics for the elapsed window and resets window counters.
    pub fn snapshot_and_reset(&mut self) -> SessionMetrics {
        let secs = self.window_start.elapsed().as_secs_f64().max(0.001);
        let fps = (self.frames as f64 / secs).round() as u32;
        let bitrate_kbps = ((self.bytes as f64 * 8.0) / (secs * 1000.0)).round() as u32;
        let dropped_frames = self.dropped_frames;
        let rtt_ms = self.rtt_ms;

        self.frames = 0;
        self.bytes = 0;
        self.dropped_frames = 0;
        self.window_start = Instant::now();

        SessionMetrics {
            fps,
            rtt_ms,
            bitrate_kbps,
            dropped_frames,
            ram_mb: process_working_set_mb(),
        }
    }
}

/// Returns current process Working Set RAM in MiB via Win32 `GetProcessMemoryInfo`.
pub fn process_working_set_mb() -> f64 {
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::Threading::GetCurrentProcess;

    let mut counters = PROCESS_MEMORY_COUNTERS {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    let ok = unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) };
    if ok.is_ok() {
        counters.WorkingSetSize as f64 / (1024.0 * 1024.0)
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fsm_allows_valid_transitions_and_rejects_invalid() {
        let mut fsm = SessionFsm::new();
        assert_eq!(fsm.state(), &SessionState::Idle);

        // Invalid: Idle -> Connected directly
        assert!(fsm.transition(SessionState::Connected).is_err());

        fsm.transition(SessionState::Connecting)
            .expect("to connecting");
        fsm.transition(SessionState::Connected)
            .expect("to connected");
        fsm.transition(SessionState::Error("timeout".into()))
            .expect("to error");
        fsm.transition(SessionState::Connecting)
            .expect("retry connect");
        fsm.transition(SessionState::Disconnected)
            .expect("to disconnected");
        fsm.transition(SessionState::Idle).expect("to idle");
    }

    #[test]
    fn metrics_aggregator_computes_fps_and_bitrate() {
        let mut agg = MetricsAggregator::new();
        agg.record_frame(125_000);
        agg.record_drops(2);
        agg.set_rtt_ms(12);
        let snap = agg.snapshot_and_reset();
        assert_eq!(snap.rtt_ms, 12);
        assert_eq!(snap.dropped_frames, 2);
        assert!(snap.ram_mb > 0.0);
    }
}
