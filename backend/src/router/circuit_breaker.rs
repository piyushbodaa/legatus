use crate::config::CircuitBreakerConfig;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CircuitState {
    Closed,
    Open,
    HalfOpen,
}

#[derive(Debug)]
struct Inner {
    state: CircuitState,
    consecutive_failures: u32,
    opened_at: Option<Instant>,
    half_open_probes: u32,
    total_successes: u64,
    total_failures: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CircuitSnapshot {
    pub state: CircuitState,
    pub consecutive_failures: u32,
    pub total_successes: u64,
    pub total_failures: u64,
}

/// Per-provider circuit breaker preventing cascading failures across swarms.
pub struct CircuitBreaker {
    cfg: CircuitBreakerConfig,
    inner: Mutex<Inner>,
}

impl CircuitBreaker {
    pub fn new(cfg: CircuitBreakerConfig) -> Self {
        Self {
            cfg,
            inner: Mutex::new(Inner {
                state: CircuitState::Closed,
                consecutive_failures: 0,
                opened_at: None,
                half_open_probes: 0,
                total_successes: 0,
                total_failures: 0,
            }),
        }
    }

    /// Returns a probe guard if a request is permitted to attempt this provider.
    /// If the guard is dropped without calling `record_success` or `record_failure`
    /// (e.g. on cancellation, budget error, or task abort), any consumed half-open probe
    /// slot is automatically released.
    pub fn acquire_probe(&self) -> Option<ProbeGuard<'_>> {
        let mut g = self.inner.lock();
        let half_open = match g.state {
            CircuitState::Closed => false,
            CircuitState::Open => {
                let cooldown = Duration::from_secs(self.cfg.cooldown_secs);
                if g.opened_at
                    .is_some_and(|opened| opened.elapsed() >= cooldown)
                {
                    g.state = CircuitState::HalfOpen;
                    g.half_open_probes = 1;
                    true
                } else {
                    return None;
                }
            }
            CircuitState::HalfOpen => {
                if g.half_open_probes < self.cfg.half_open_max_probes {
                    g.half_open_probes += 1;
                    true
                } else {
                    return None;
                }
            }
        };
        Some(ProbeGuard {
            breaker: self,
            half_open,
            settled: false,
        })
    }

    /// Returns true if a request is permitted to attempt this provider.
    pub fn allow_request(&self) -> bool {
        let Some(mut guard) = self.acquire_probe() else {
            return false;
        };
        guard.settled = true;
        true
    }

    pub fn record_success(&self) {
        let mut g = self.inner.lock();
        g.state = CircuitState::Closed;
        g.consecutive_failures = 0;
        g.opened_at = None;
        g.half_open_probes = 0;
        g.total_successes += 1;
    }

    pub fn record_failure(&self) {
        let mut g = self.inner.lock();
        g.consecutive_failures += 1;
        g.total_failures += 1;
        if g.state == CircuitState::HalfOpen
            || g.consecutive_failures >= self.cfg.failure_threshold.max(1)
        {
            g.state = CircuitState::Open;
            g.opened_at = Some(Instant::now());
            g.half_open_probes = 0;
        }
    }

    fn release_probe(&self) {
        let mut g = self.inner.lock();
        if g.state == CircuitState::HalfOpen {
            g.half_open_probes = g.half_open_probes.saturating_sub(1);
        }
    }

    pub fn snapshot(&self) -> CircuitSnapshot {
        let mut g = self.inner.lock();
        // Refresh open -> half_open visibility for dashboards without consuming a probe.
        let visible_state = if g.state == CircuitState::Open
            && g.opened_at
                .is_some_and(|t| t.elapsed() >= Duration::from_secs(self.cfg.cooldown_secs))
        {
            g.state = CircuitState::HalfOpen;
            g.half_open_probes = 0;
            CircuitState::HalfOpen
        } else {
            g.state
        };
        CircuitSnapshot {
            state: visible_state,
            consecutive_failures: g.consecutive_failures,
            total_successes: g.total_successes,
            total_failures: g.total_failures,
        }
    }
}

/// RAII guard for a circuit-breaker attempt. Releases a half-open probe slot on drop
/// if neither `record_success` nor `record_failure` was called.
pub struct ProbeGuard<'a> {
    breaker: &'a CircuitBreaker,
    half_open: bool,
    settled: bool,
}

impl ProbeGuard<'_> {
    pub fn record_success(&mut self) {
        self.settled = true;
        self.breaker.record_success();
    }

    pub fn record_failure(&mut self) {
        self.settled = true;
        self.breaker.record_failure();
    }
}

impl Drop for ProbeGuard<'_> {
    fn drop(&mut self) {
        if self.half_open && !self.settled {
            self.breaker.release_probe();
        }
    }
}
