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
use std::time::Duration;
use tokio::sync::Semaphore;

/// Shared mission budget guard checked before and after every model invocation.
#[derive(Clone)]
pub struct BudgetGuard {
    limit_usd: f64,
    spent_usd: Arc<Mutex<f64>>,
}

impl BudgetGuard {
    pub fn new(limit_usd: f64) -> Self {
        Self::with_spent(limit_usd, 0.0)
    }

    pub fn with_spent(limit_usd: f64, spent_usd: f64) -> Self {
        Self {
            limit_usd,
            spent_usd: Arc::new(Mutex::new(spent_usd.max(0.0))),
        }
    }

    pub fn check(&self) -> Result<()> {
        if self.limit_usd <= 0.0 {
            return Ok(());
        }
        let spent = *self.spent_usd.lock();
        if spent >= self.limit_usd {
            return Err(LegatusError::BudgetExceeded {
                spent,
                limit: self.limit_usd,
            });
        }
        Ok(())
    }

    pub fn record(&self, cost_usd: f64) -> Result<()> {
        let mut g = self.spent_usd.lock();
        *g += cost_usd;
        if self.limit_usd > 0.0 && *g > self.limit_usd {
            return Err(LegatusError::BudgetExceeded {
                spent: *g,
                limit: self.limit_usd,
            });
        }
        Ok(())
    }

    pub fn remaining(&self) -> Option<f64> {
        if self.limit_usd <= 0.0 {
            return None;
        }
        let spent = *self.spent_usd.lock();
        Some((self.limit_usd - spent).max(0.0))
    }
}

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

/// Smart Model & Agent Router supporting role-based routing, multi-CLI load balancing,
/// automatic failover, circuit breakers, concurrency caps, timeouts, and budget guards.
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
        let ready_map: BTreeMap<String, bool> = self
            .registry
            .statuses()
            .into_iter()
            .map(|s| (s.name, s.enabled && s.ready))
            .collect();

        self.routes
            .iter()
            .map(|(name, rc)| {
                let ready_targets = rc
                    .targets
                    .iter()
                    .filter(|t| *ready_map.get(*t).unwrap_or(&false))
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
    /// - Single direct provider names (`"claude-cli"`, `"codex-cli"`, `"openai"`)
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
    /// retries, automatic failover, timeouts, and budget guards.
    pub async fn execute(
        &self,
        mission_id: &str,
        task_id: Option<&str>,
        route_spec: &str,
        mut req: BackendRequest,
        timeout_secs: u64,
        budget: Option<&BudgetGuard>,
    ) -> Result<BackendResponse> {
        if req.cancel.is_cancelled() {
            return Err(LegatusError::Cancelled(format!(
                "agent '{}' cancelled before dispatch",
                req.agent_name
            )));
        }
        if let Some(b) = budget {
            b.check()?;
            if req.max_budget_usd.is_none() {
                req.max_budget_usd = b.remaining();
            }
        }

        let (mut candidates, max_retries) = self.resolve_candidates(route_spec);
        if candidates.is_empty() {
            return Err(LegatusError::NoAvailableProvider(route_spec.to_string()));
        }

        // Whoever wants agents kept apart must not find one at work in their own folder.
        candidates.retain(|name| {
            self.registry.get(name).is_none_or(|entry| {
                let apart = req.use_worktree.unwrap_or(entry.config.use_worktree);
                !apart || entry.backend.kind().works_apart()
            })
        });
        if candidates.is_empty() {
            return Err(LegatusError::Validation(format!(
                "'{route_spec}' cannot work in a worktree. Choose somebody else, or turn worktrees off"
            )));
        }

        // A session can only be carried on by the provider that has it, so ask that one first.
        let session_owner = req.resume_provider.clone();
        if let Some(at) = candidates.iter().position(|c| Some(c) == session_owner.as_ref()) {
            candidates[..=at].rotate_right(1);
        }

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
            let attempts = max_retries + 1;
            for attempt in 1..=attempts {
                if req.cancel.is_cancelled() {
                    return Err(LegatusError::Cancelled(format!(
                        "agent '{}' cancelled before dispatch",
                        req.agent_name
                    )));
                }
                if let Some(b) = budget {
                    b.check()?;
                }

                // Acquire global + per-provider concurrency permits, respecting cancellation.
                let _global_permit = tokio::select! {
                    _ = req.cancel.cancelled() => {
                        return Err(LegatusError::Cancelled(format!("agent '{}' cancelled while queued", req.agent_name)));
                    }
                    p = self.global_semaphore.clone().acquire_owned() => {
                        p.map_err(|_| LegatusError::Internal("global semaphore closed".into()))?
                    }
                };
                let _provider_permit = tokio::select! {
                    _ = req.cancel.cancelled() => {
                        return Err(LegatusError::Cancelled(format!("agent '{}' cancelled while queued on {}", req.agent_name, provider_name)));
                    }
                    p = rt.semaphore.clone().acquire_owned() => {
                        p.map_err(|_| LegatusError::Internal("provider semaphore closed".into()))?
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

                let _in_flight = InFlightGuard::new(&rt.in_flight);
                let outcome = if timeout_secs > 0 {
                    // Use a child cancel token so timeouts ask the CLI to stop gracefully first.
                    let mut timed_req = req.clone();
                    let child_cancel = req.cancel.child_token();
                    timed_req.cancel = child_cancel.clone();
                    let exec_fut = reg.backend.execute(timed_req);
                    tokio::pin!(exec_fut);
                    tokio::select! {
                        res = &mut exec_fut => res,
                        _ = tokio::time::sleep(Duration::from_secs(timeout_secs)) => {
                            child_cancel.cancel();
                            let _ = tokio::time::timeout(Duration::from_millis(250), &mut exec_fut).await;
                            Err(LegatusError::Timeout(timeout_secs))
                        }
                    }
                } else {
                    reg.backend.execute(req.clone()).await
                };
                drop(_in_flight);
                if outcome.is_err()
                    && let Some(sink) = &req.stream_sink
                {
                    sink(StreamSignal::BrokenOff);
                }

                match outcome {
                    Ok(resp) => {
                        probe.record_success();
                        if let Some(b) = budget {
                            let _ = b.record(resp.usage.cost_usd);
                        }
                        return Ok(resp);
                    }
                    Err(LegatusError::Cancelled(c)) => {
                        return Err(LegatusError::Cancelled(c));
                    }
                    Err(err) => {
                        probe.record_failure();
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
