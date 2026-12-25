use crate::config::{ProviderConfig, ProviderKind};
use crate::error::{LegatusError, Result};
use crate::models::UsageStats;
use crate::providers::{BackendRequest, BackendResponse, ModelBackend, StreamSignal};
use async_trait::async_trait;
use serde_json::json;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Deterministic high-concurrency swarm simulator for offline testing, demos, and stress benchmarks.
pub struct MockBackend {
    name: String,
    config: ProviderConfig,
    call_counter: AtomicU64,
}

impl MockBackend {
    pub fn new(name: String, config: ProviderConfig) -> Self {
        Self {
            name,
            config,
            call_counter: AtomicU64::new(0),
        }
    }
}

#[async_trait]
impl ModelBackend for MockBackend {
    fn name(&self) -> &str {
        &self.name
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::Mock
    }

    fn default_model(&self) -> Option<&str> {
        self.config.model.as_deref().or(Some("legatus-sim-v1"))
    }

    fn check_ready(&self) -> (bool, String) {
        (true, "in-process swarm simulator ready".to_string())
    }

    async fn execute(&self, req: BackendRequest) -> Result<BackendResponse> {
        if req.cancel.is_cancelled() {
            return Err(LegatusError::Cancelled(format!(
                "mock worker '{}' cancelled",
                req.agent_name
            )));
        }
        let start = Instant::now();
        let seq = self.call_counter.fetch_add(1, Ordering::Relaxed) + 1;
        let latency_ms = self.config.simulated_latency_ms.unwrap_or(40);

        // Allow tests to deterministically trigger failures via prompt marker.
        if req.prompt.contains("[MOCK_FAIL_ALWAYS]") {
            return Err(LegatusError::provider_err(
                &self.name,
                "simulated persistent failure",
                true,
            ));
        }

        if latency_ms > 0 {
            tokio::select! {
                biased;
                _ = req.cancel.cancelled() => {
                    return Err(LegatusError::Cancelled(format!("mock worker '{}' cancelled", req.agent_name)));
                }
                _ = tokio::time::sleep(Duration::from_millis(latency_ms)) => {}
            }
        }

        let model = req
            .model_override
            .clone()
            .or_else(|| self.config.model.clone())
            .unwrap_or_else(|| "legatus-sim-v1".to_string());

        let content = match req.phase.as_str() {
            "plan" => {
                // Generate a realistic multi-wave DAG with parallel cohorts and a convergence stage.
                json!({
                    "strategy": "Divide the objective into reconnaissance, parallel specialist cohorts, integration, and verification.",
                    "tasks": [
                        {
                            "key": "recon_architecture",
                            "title": "Reconnaissance & Architecture Blueprint",
                            "description": "Analyze mission requirements, identify constraints, interfaces, and architectural boundaries.",
                            "role": "architect",
                            "route": "centurion",
                            "depends_on": [],
                            "verification_criteria": "Must produce concrete interfaces, module boundaries, and key risks.",
                            "priority": 10
                        },
                        {
                            "key": "cohort_core_engine",
                            "title": "Core Engine Implementation Spec",
                            "description": "Design and produce the primary execution core using the reconnaissance blueprint.",
                            "role": "systems_engineer",
                            "route": "legionnaire",
                            "depends_on": ["recon_architecture"],
                            "verification_criteria": "Covers concurrency safety, error handling, and performance.",
                            "priority": 8
                        },
                        {
                            "key": "cohort_interfaces",
                            "title": "API & Integration Surface",
                            "description": "Design external APIs, CLI ergonomics, streaming telemetry, and observability hooks.",
                            "role": "api_engineer",
                            "route": "legionnaire",
                            "depends_on": ["recon_architecture"],
                            "verification_criteria": "Specifies endpoints, payloads, and failure semantics.",
                            "priority": 8
                        },
                        {
                            "key": "cohort_resilience",
                            "title": "Security, Guardrails & Testing Plan",
                            "description": "Define sandboxing, retry/circuit-breaker policy, budget controls, and verification suite.",
                            "role": "security_qa",
                            "route": "legionnaire",
                            "depends_on": ["recon_architecture"],
                            "verification_criteria": "Addresses failure modes, isolation, and automated test coverage.",
                            "priority": 7
                        },
                        {
                            "key": "cohort_integration",
                            "title": "End-to-End Integration Review",
                            "description": "Reconcile outputs from core, interfaces, and resilience cohorts into a cohesive delivery plan.",
                            "role": "lead_integrator",
                            "route": "centurion",
                            "depends_on": ["cohort_core_engine", "cohort_interfaces", "cohort_resilience"],
                            "verification_criteria": "No conflicting contracts across cohorts.",
                            "priority": 5
                        }
                    ]
                })
                .to_string()
            }
            "critic" => {
                // If the prompt explicitly requests a first-pass revision test, reject once then approve!
                if req.prompt.contains("[TEST_CRITIC_REVISE_ONCE]")
                    && !req.prompt.contains("REVISION_APPLIED")
                {
                    json!({
                        "approved": false,
                        "score": 0.62,
                        "feedback": "Initial draft needs explicit edge-case handling and concrete verification markers.",
                        "required_changes": [
                            "Include REVISION_APPLIED confirmation with strengthened edge-case handling."
                        ]
                    })
                    .to_string()
                } else {
                    json!({
                        "approved": true,
                        "score": 0.96,
                        "feedback": "Deliverable meets verification criteria with clear structure and completeness.",
                        "required_changes": []
                    })
                    .to_string()
                }
            }
            "synthesize" => {
                format!(
                    "# Legatus Mission Synthesis\n\nExecuted across simulated legion cohorts (call #{seq}, provider `{}`).\n\n## Executive Summary\nAll cohorts completed their assigned deliverables and posted shared artifacts to the Legion Blackboard. Upstream dependencies converged cleanly and passed quality gates.\n\n## Consolidated Outcome\n- Strategy decomposed and executed in parallel waves.\n- Shared blackboard artifacts integrated without conflict.\n- Ready for operational deployment.",
                    self.name
                )
            }
            "council_round" => {
                format!(
                    "### Position from {} (`{}`)\n- Analysis #{seq}: Evaluated the objective from the `{}` perspective.\n- Key Recommendation: Combine hierarchical planning with isolated parallel worker execution and strict verification gates.\n- Critique & Refinement: Incorporated prior council signals and hardened failure boundaries.",
                    req.agent_name, self.name, req.agent_name
                )
            }
            "board_turn" => {
                // Support realistic multi-agent @mention handoffs in board simulation tests!
                if req.agent_name == "architect" && !req.prompt.contains("HANDOFF_DONE") {
                    "Architecture spec ready! Passing implementation to @backend and @reviewer for parallel execution. (HANDOFF_DONE)".to_string()
                } else if req.agent_name == "backend" {
                    "Backend implementation complete and tested! @reviewer please verify edge cases; @architect spec honored.".to_string()
                } else if req.agent_name == "reviewer" {
                    "Security & code review complete — zero critical issues found. Reporting back to @architect.".to_string()
                } else {
                    format!(
                        "Acknowledged by @{} (via `{}` turn #{seq}). Completed requested work on the board.",
                        req.agent_name, self.name
                    )
                }
            }
            _ => {
                let revision_marker = if req.prompt.contains("Critic Revision Feedback") {
                    "\n- REVISION_APPLIED: Addressed all critic review findings and edge cases."
                } else {
                    ""
                };
                let bb_key = req
                    .agent_name
                    .chars()
                    .map(|c| if c.is_alphanumeric() { c } else { '_' })
                    .collect::<String>();
                format!(
                    "### Deliverable by `{}` (provider `{}`, call #{seq})\nCompleted assigned unit of work cleanly.{revision_marker}\n\n[[BLACKBOARD key=\"artifact_{bb_key}\"]]Completed by {} on {}[[/BLACKBOARD]]\n[[MESSAGE to=\"*\" topic=\"status\"]]Worker {} finished deliverable #{seq}[[/MESSAGE]]",
                    req.agent_name, self.name, req.agent_name, self.name, req.agent_name
                )
            }
        };

        let session_id = req
            .resume_session_id
            .clone()
            .unwrap_or_else(|| format!("mock-sess-{seq}"));
        if let Some(sink) = &req.stream_sink {
            sink(StreamSignal::SessionStarted {
                id: session_id.clone(),
                provider: self.name.clone(),
            });
            sink(StreamSignal::TextDelta(content.clone()));
        }

        let input_tokens = (req.prompt.len() / 4).max(16) as u64;
        let output_tokens = (content.len() / 4).max(16) as u64;

        Ok(BackendResponse {
            provider: self.name.clone(),
            model,
            content,
            session_id: Some(session_id),
            usage: UsageStats {
                input_tokens,
                output_tokens,
                cached_tokens: 0,
                cost_usd: 0.0002,
                num_turns: 1,
            },
            duration_ms: start.elapsed().as_millis() as u64,
            raw_metadata: json!({"mock_call_seq": seq}),
        })
    }
}
