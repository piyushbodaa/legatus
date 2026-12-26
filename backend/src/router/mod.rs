pub mod circuit_breaker;

use crate::config::{LegatusConfig, LoadBalanceStrategy, RouteConfig};
use crate::error::{LegatusError, Result};
use crate::events::EventBus;
use crate::models::{SwarmEvent, SwarmEventKind};
use crate::providers::{BackendRequest, BackendResponse, ProviderRegistry, ProviderStatus, StreamSignal};
use circuit_breaker::{CircuitBreaker, CircuitSnapshot};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;

struct InFlightGuard<'a>(&'a AtomicUsize);

impl<'a> InFlightGuard<'a> {
    fn new(counter: &'a AtomicUsize) -> Self {
        counter.fetch_add(1, Ordering::Relaxed);
        Self(counter)
    }
}

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderRuntimeStatus {
    #[serde(flatten)]
    pub status: ProviderStatus,
    pub in_flight: usize,
    pub circuit: CircuitSnapshot,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteSummary {
    pub name: String,
    pub description: String,
    pub load_balance: LoadBalanceStrategy,
    pub targets: Vec<String>,
    pub ready_targets: Vec<String>,
    pub max_retries: u32,
}

struct ProviderRuntime {
    semaphore: Arc<Semaphore>,
    in_flight: Arc<AtomicUsize>,
    breaker: Arc<CircuitBreaker>,
}

/// Smart Agent Router supporting role-based routing, multi-CLI load balancing,
/// automatic failover, circuit breakers, concurrency caps, and timeouts.
#[derive(Clone)]
pub struct ModelRouter {
    registry: ProviderRegistry,
    routes: Arc<BTreeMap<String, RouteConfig>>,
    runtimes: Arc<BTreeMap<String, ProviderRuntime>>,
    rr_counters: Arc<Mutex<BTreeMap<String, usize>>>,
    global_semaphore: Arc<Semaphore>,
    events: EventBus,
}

impl ModelRouter {
    pub fn new(cfg: &LegatusConfig, registry: ProviderRegistry, events: EventBus) -> Self {
        let mut runtimes = BTreeMap::new();
        for name in registry.names() {
            let max_conc = registry
                .get(&name)
                .map(|r| r.config.max_concurrency.max(1))
                .unwrap_or(4);
            runtimes.insert(
                name,
                ProviderRuntime {
                    semaphore: Arc::new(Semaphore::new(max_conc)),
                    in_flight: Arc::new(AtomicUsize::new(0)),
                    breaker: Arc::new(CircuitBreaker::new(cfg.circuit_breaker.clone())),
                },
            );
        }

        Self {
            registry,
            routes: Arc::new(cfg.routes.clone()),
            runtimes: Arc::new(runtimes),
            rr_counters: Arc::new(Mutex::new(BTreeMap::new())),
            global_semaphore: Arc::new(Semaphore::new(
                cfg.orchestrator.max_global_concurrency.max(1),
            )),
            events,
        }
    }

    pub fn provider_statuses(&self) -> Vec<ProviderRuntimeStatus> {
        self.registry
            .statuses()
            .into_iter()
            .map(|status| {
                let (in_flight, circuit) = self
                    .runtimes
                    .get(&status.name)
                    .map(|rt| (rt.in_flight.load(Ordering::Relaxed), rt.breaker.snapshot()))
                    .unwrap_or_else(|| {
                        (
                            0,
                            CircuitSnapshot {
                                state: circuit_breaker::CircuitState::Closed,
                                consecutive_failures: 0,
                                total_successes: 0,
                                total_failures: 0,
                            },
                        )
                    });
                ProviderRuntimeStatus {
                    status,
                    in_flight,
                    circuit,
                }
            })
            .collect()
    }

    pub fn route_summaries(&self) -> Vec<RouteSummary> {
        let statuses = self.registry.statuses();
        self.route_summaries_from_statuses(&statuses)
    }

    pub fn route_summaries_from_statuses(&self, statuses: &[ProviderStatus]) -> Vec<RouteSummary> {
        Self::route_summaries_from_routes(&self.routes, statuses)
    }

    pub fn route_summaries_from_config(
        cfg: &LegatusConfig,
        statuses: &[ProviderStatus],
    ) -> Vec<RouteSummary> {
        Self::route_summaries_from_routes(&cfg.routes, statuses)
    }

    fn route_summaries_from_routes(
        routes: &BTreeMap<String, RouteConfig>,
        statuses: &[ProviderStatus],
    ) -> Vec<RouteSummary> {
        let ready_map: BTreeMap<&str, bool> = statuses
            .iter()
            .map(|s| (s.name.as_str(), s.enabled && s.ready))
            .collect();

        routes
            .iter()
            .map(|(name, rc)| {
                let ready_targets = rc
                    .targets
                    .iter()
                    .filter(|t| *ready_map.get(t.as_str()).unwrap_or(&false))
                    .cloned()
                    .collect();
                RouteSummary {
                    name: name.clone(),
                    description: rc.description.clone(),
                    load_balance: rc.load_balance,
                    targets: rc.targets.clone(),
                    ready_targets,
                    max_retries: rc.max_retries,
                }
            })
            .collect()
    }

    /// Resolve a route specification into an ordered list of candidate provider names and retry count.
    /// Supports:
    /// - Configured route names (`"commander"`, `"legionnaire"`, `"critic"`)
    /// - Single direct provider names (`"claude-cli"`, `"codex-cli"`, `"grok-cli"`)
    /// - Pools that share the work (`"claude-cli,codex-cli"`)
    /// - Lines, where the next one steps in if the one before fails (`"claude-cli>codex-cli"`)
    fn resolve_candidates(&self, route_spec: &str) -> (Vec<String>, u32) {
        if let Some(rc) = self.routes.get(route_spec) {
            let candidates = self.order_candidates(route_spec, &rc.targets, rc.load_balance);
            return (candidates, rc.max_retries);
        }

        if route_spec.contains('>') {
            let targets: Vec<String> = route_spec
                .split('>')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            let candidates =
                self.order_candidates(route_spec, &targets, LoadBalanceStrategy::Priority);
            return (candidates, 1);
        }

        // Ad-hoc comma-separated provider pool (e.g. "claude-cli,codex-cli")
        if route_spec.contains(',') {
            let targets: Vec<String> = route_spec
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            let candidates =
                self.order_candidates(route_spec, &targets, LoadBalanceStrategy::RoundRobin);
            return (candidates, 1);
        }

        // Direct single provider name — must be enabled and ready.
        let targets = [route_spec.to_string()];
        let candidates = self.order_candidates(route_spec, &targets, LoadBalanceStrategy::Priority);
        if !candidates.is_empty() {
            return (candidates, 1);
        }

        (Vec::new(), 0)
    }

    /// Whether a route leads to an agent CLI that can be given a worktree. Simulated agents
    /// touch no files, so they need none.
    pub fn needs_folder(&self, route_spec: &str) -> bool {
        self.named_by(route_spec).into_iter().filter_map(|name| self.registry.get(name)).any(|entry| {
            let kind = entry.backend.kind();
            entry.config.enabled && kind.is_cli() && kind.works_apart()
        })
    }

    /// Whether the settings ask for a worktree for whoever comes first on a route. Asking
    /// must not count as a turn.
    pub fn wants_worktree(&self, route_spec: &str) -> bool {
        let mut named = self.named_by(route_spec).into_iter().filter_map(|name| self.registry.get(name));
        named.find(|e| e.config.enabled && e.backend.check_ready().0).is_some_and(|e| e.config.use_worktree)
    }

    fn named_by<'a>(&'a self, route_spec: &'a str) -> Vec<&'a str> {
        match self.routes.get(route_spec) {
            Some(route) => route.targets.iter().map(String::as_str).collect(),
            None => route_spec.split(['>', ',']).map(str::trim).collect(),
        }
    }

    fn order_candidates(
        &self,
        route_key: &str,
        targets: &[String],
        strategy: LoadBalanceStrategy,
    ) -> Vec<String> {
        let mut ready: Vec<String> = targets
            .iter()
            .filter(|name| {
                self.registry
                    .get(name)
                    .is_some_and(|reg| reg.config.enabled && reg.backend.check_ready().0)
            })
            .cloned()
            .collect();

        if ready.len() <= 1 {
            return ready;
        }

        match strategy {
            LoadBalanceStrategy::Priority => ready,
            LoadBalanceStrategy::RoundRobin => {
                let mut map = self.rr_counters.lock();
                let counter = map.entry(route_key.to_string()).or_insert(0);
                let idx = *counter % ready.len();
                *counter = counter.wrapping_add(1);
                ready.rotate_left(idx);
                ready
            }
            LoadBalanceStrategy::LeastBusy => {
                ready.sort_by_key(|name| {
                    self.runtimes
                        .get(name)
                        .map(|rt| rt.in_flight.load(Ordering::Relaxed))
                        .unwrap_or(usize::MAX)
                });
                ready
            }
        }
    }

    /// Execute a request through a route with circuit breakers, concurrency semaphores,
    /// retries and automatic failover. An agent that gives no sign of life for `quiet_secs`
    /// is stopped.
    pub async fn execute(
        &self,
        mission_id: &str,
        task_id: Option<&str>,
        route_spec: &str,
        mut req: BackendRequest,
        quiet_secs: u64,
    ) -> Result<BackendResponse> {
        if req.cancel.is_cancelled() {
            return Err(LegatusError::Cancelled(format!(
                "agent '{}' cancelled before dispatch",
                req.agent_name
            )));
        }

        let (mut candidates, max_retries) = self.resolve_candidates(route_spec);
        if candidates.is_empty() {
            return Err(LegatusError::NoAvailableProvider(route_spec.to_string()));
        }

        // Whoever wants agents kept apart must not find one at work in their own folder.
        candidates.retain(|name| {
            self.registry.get(name).is_none_or(|entry| {
                let apart = req.in_worktree || req.use_worktree.unwrap_or(entry.config.use_worktree);
                !apart || entry.backend.kind().works_apart()
            })
        });
        if candidates.is_empty() {
            return Err(LegatusError::Validation(format!(
                "'{route_spec}' cannot work in a worktree. Choose somebody else, or turn worktrees off"
            )));
        }

        if req.in_worktree {
            req.use_worktree = Some(false);
        }

        // A session can only be carried on by the provider that has it, so ask that one first.
        let session_owner = req.resume_provider.clone();
        if let Some(at) = candidates.iter().position(|c| Some(c) == session_owner.as_ref()) {
            candidates[..=at].rotate_right(1);
        }

        let only_answers = matches!(req.phase.as_str(), "plan" | "critic" | "synthesize");
        let mut last_err: Option<LegatusError> = None;

        for (idx, provider_name) in candidates.iter().enumerate() {
            if session_owner.as_ref().is_some_and(|owner| owner != provider_name) {
                req.resume_session_id = None;
                if let Some(prompt) = req.fresh_prompt.take() {
                    req.prompt = prompt;
                }
            }
            let Some(reg) = self.registry.get(provider_name) else {
                continue;
            };
            let Some(rt) = self.runtimes.get(provider_name) else {
                continue;
            };

            let Some(mut probe) = rt.breaker.acquire_probe() else {
                last_err = Some(LegatusError::provider_err(
                    provider_name,
                    "circuit breaker open",
                    true,
                ));
                continue;
            };

            // Retry transient errors on the selected provider before failing over to next candidate.
            let attempts = max_retries.saturating_add(1);
            for attempt in 1..=attempts {
                if req.cancel.is_cancelled() {
                    return Err(LegatusError::Cancelled(format!(
                        "agent '{}' cancelled before dispatch",
                        req.agent_name
                    )));
                }

                // A queue for one busy provider must leave other providers free to run.
                let provider_permit = tokio::select! {
                    _ = req.cancel.cancelled() => {
                        return Err(LegatusError::Cancelled(format!("agent '{}' cancelled while queued on {}", req.agent_name, provider_name)));
                    }
                    p = rt.semaphore.acquire() => {
                        p.map_err(|_| LegatusError::Internal("provider semaphore closed".into()))?
                    }
                };
                let global_permit = tokio::select! {
                    _ = req.cancel.cancelled() => {
                        return Err(LegatusError::Cancelled(format!("agent '{}' cancelled while queued", req.agent_name)));
                    }
                    p = self.global_semaphore.acquire() => {
                        p.map_err(|_| LegatusError::Internal("global semaphore closed".into()))?
                    }
                };

                let mut assigned = SwarmEvent::new(
                    mission_id,
                    SwarmEventKind::AgentAssigned,
                    format!("{} goes to {provider_name}", req.agent_name),
                )
                .with_agent(&req.agent_name)
                .with_data(json!({
                    "provider": provider_name,
                    "model": req.model_override.as_deref().or(reg.backend.default_model()),
                    "attempt": attempt,
                }));
                if let Some(tid) = task_id {
                    assigned = assigned.with_task(tid);
                }
                self.events.emit(assigned);

                let in_flight = InFlightGuard::new(&rt.in_flight);
                let is_last_try = attempt == attempts && idx + 1 == candidates.len();
                let err_sink = if is_last_try {
                    req.stream_sink.clone()
                } else {
                    None
                };
                let outcome = if quiet_secs > 0 {
                    // Use a child cancel token so timeouts ask the CLI to stop gracefully first.
                    let mut timed_req = if is_last_try {
                        std::mem::take(&mut req)
                    } else {
                        req.clone()
                    };
                    let child_cancel = timed_req.cancel.child_token();
                    timed_req.cancel = child_cancel.clone();
                    // Whatever it says or does counts. Long work is fine, silence is not.
                    let heard = Arc::new(Mutex::new(Instant::now()));
                    let (inner, seen) = (timed_req.stream_sink.take(), heard.clone());
                    timed_req.stream_sink = Some(Arc::new(move |signal| {
                        *seen.lock() = Instant::now();
                        if let Some(sink) = &inner {
                            sink(signal);
                        }
                    }));
                    let limit = Duration::from_secs(quiet_secs);
                    let exec_fut = reg.backend.execute(timed_req);
                    tokio::pin!(exec_fut);
                    loop {
                        let left = limit.saturating_sub(heard.lock().elapsed());
                        if left.is_zero() {
                            child_cancel.cancel();
                            let _ = tokio::time::timeout(Duration::from_millis(250), &mut exec_fut).await;
                            break Err(LegatusError::Timeout(quiet_secs));
                        }
                        tokio::select! {
                            res = &mut exec_fut => break res,
                            _ = tokio::time::sleep(left) => {}
                        }
                    }
                } else {
                    let next_req = if is_last_try {
                        std::mem::take(&mut req)
                    } else {
                        req.clone()
                    };
                    reg.backend.execute(next_req).await
                };
                // Retry backoff consumes no execution capacity.
                drop((in_flight, global_permit, provider_permit));
                if outcome.is_err()
                    && let Some(sink) = req.stream_sink.as_ref().or(err_sink.as_ref())
                {
                    sink(StreamSignal::BrokenOff);
                }

                match outcome {
                    Ok(resp) => {
                        probe.record_success();
                        return Ok(resp);
                    }
                    Err(LegatusError::Cancelled(c)) => {
                        return Err(LegatusError::Cancelled(c));
                    }
                    Err(err) => {
                        probe.record_failure();
                        // Whoever does the work may have left half of it behind. Starting over
                        // on top of that would make it worse.
                        if matches!(err, LegatusError::Timeout(_)) && !only_answers {
                            return Err(err);
                        }
                        let retryable = err.is_retryable();
                        last_err = Some(err);

                        if retryable && attempt < attempts {
                            let backoff_ms = 250u64 * (1u64 << (attempt - 1).min(4));
                            tokio::select! {
                                _ = req.cancel.cancelled() => {
                                    return Err(LegatusError::Cancelled("cancelled during retry backoff".into()));
                                }
                                _ = tokio::time::sleep(Duration::from_millis(backoff_ms)) => {}
                            }
                            continue;
                        }
                        break;
                    }
                }
            }

            // Emit fallback telemetry if another candidate exists.
            if let Some(next_provider) = candidates.get(idx + 1) {
                let mut ev = SwarmEvent::new(
                    mission_id,
                    SwarmEventKind::ProviderFallback,
                    format!(
                        "Provider '{}' failed for {}; falling back to '{}'",
                        provider_name, req.agent_name, next_provider
                    ),
                )
                .with_agent(&req.agent_name)
                .with_data(json!({
                    "from": provider_name,
                    "to": next_provider,
                    "route": route_spec,
                    "reason": last_err.as_ref().map(|e| e.to_string()),
                }));
                if let Some(tid) = task_id {
                    ev = ev.with_task(tid);
                }
                self.events.emit(ev);
            }
        }

        Err(last_err.unwrap_or_else(|| LegatusError::NoAvailableProvider(route_spec.to_string())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orchestrator::OrchestratorEngine;
    use std::task::{Context, Waker};

    #[tokio::test]
    async fn waiting_for_a_provider_or_retry_does_not_reserve_global_capacity() {
        let mut config = LegatusConfig::mock_only(":memory:");
        config.orchestrator.max_global_concurrency = 1;
        config.providers.get_mut("mock").unwrap().max_concurrency = 1;
        let router = OrchestratorEngine::new(config).unwrap().router;
        let provider = &router.runtimes["mock"];
        let check = |prompt: &str, available| {
            let req = BackendRequest { prompt: prompt.into(), ..Default::default() };
            let mut attempt = std::pin::pin!(router.execute("mission", None, "mock", req, 0));
            // Poll to the first wait without depending on the wall-clock backoff.
            assert!(attempt.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_pending());
            assert_eq!(router.global_semaphore.available_permits(), 1);
            assert_eq!(provider.semaphore.available_permits(), available);
        };

        let busy = provider.semaphore.try_acquire().unwrap();
        check("queued", 0);
        drop(busy);
        check("[MOCK_FAIL_ALWAYS]", 1);
        assert_eq!(provider.breaker.snapshot().total_failures, 1);
    }
}
