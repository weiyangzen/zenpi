//! Context budget management, summary cost ledger, and semantic checkpoint compaction.

use std::collections::BTreeSet;

use super::turn_loop::{admit_provider_send, next_id};
use super::{Agent, AgentError, AgentPhase, CompactionReport, Turn, TurnRole};
use crate::backend::{BackendError, CompletionRequest, ProviderEvent};

impl Agent {
    pub fn set_context_budget(&mut self, budget: crate::context::ContextBudget) {
        self.context_budget = budget;
        self.context_budget_explicit = true;
    }

    pub fn set_compaction_settings(&mut self, settings: crate::config::CompactionSettings) {
        self.compaction = settings;
    }

    pub fn context_budget(&self) -> crate::context::ContextBudget {
        let base = self
            .backend
            .model_descriptor(self.model.as_deref())
            .ok()
            .flatten()
            .map_or(
                crate::context::ContextBudget {
                    max_tokens: self
                        .context_budget
                        .max_tokens
                        .min(crate::providers::registry::UNKNOWN_CONTEXT_WINDOW),
                    reserved_output_tokens: self
                        .context_budget
                        .reserved_output_tokens
                        .min(crate::providers::registry::UNKNOWN_MAX_OUTPUT),
                },
                |model| {
                    if self.context_budget_explicit {
                        model.context_budget(self.context_budget)
                    } else {
                        // Honor the active model's real context window (e.g. 272K/400K/1M/1.05M)
                        // rather than clamping every model to the 128K default (Issue #27).
                        crate::context::ContextBudget {
                            max_tokens: model.context_window,
                            reserved_output_tokens: self
                                .context_budget
                                .reserved_output_tokens
                                .min(model.max_output_tokens),
                        }
                    }
                },
            );
        match self.adaptive_context_window {
            Some(adaptive) if self.context_budget_explicit => crate::context::ContextBudget {
                max_tokens: base.max_tokens.min(adaptive),
                reserved_output_tokens: base
                    .reserved_output_tokens
                    .min(adaptive.saturating_sub(1).max(1)),
            },
            Some(adaptive) => crate::context::ContextBudget {
                max_tokens: adaptive,
                reserved_output_tokens: base
                    .reserved_output_tokens
                    .min(adaptive.saturating_sub(1).max(1)),
            },
            None => base,
        }
    }

    /// Adaptively scale the effective context window upward when the provider
    /// confirms a real `usage.input_tokens` strictly larger than our local
    /// window estimate (e.g. a 1M upstream behind a 272K or unknown catalog entry).
    pub(super) fn adapt_context_window_from_usage(
        &mut self,
        observed_input_tokens: u64,
    ) -> Result<(), AgentError> {
        if self.context_budget_explicit {
            return Ok(());
        }
        let current = self.context_budget().max_tokens;
        if observed_input_tokens <= current {
            return Ok(());
        }
        let headroom = self
            .compaction
            .reserve_tokens
            .max((observed_input_tokens / 8).min(65_536));
        let target = crate::context::next_adaptive_window_tier(
            observed_input_tokens.saturating_add(headroom),
        );
        if target <= current {
            return Ok(());
        }
        self.adaptive_context_window = Some(target);
        self.session.append_event(serde_json::json!({
            "type": "adaptive_context_window",
            "direction": "scale_up",
            "previous_window": current,
            "new_window": target,
            "observed_input_tokens": observed_input_tokens,
            "model": self.model,
        }))?;
        Ok(())
    }

    /// Adaptively calibrate the effective context window downward when the
    /// provider returns `BackendError::ContextOverflow`, parsing the exact
    /// upstream token limit when present or shrinking below the attempted size.
    pub(super) fn adapt_context_window_from_overflow(
        &mut self,
        overflow_message: &str,
        attempted_tokens: u64,
    ) -> Result<(), AgentError> {
        let current = self.context_budget().max_tokens;
        let parsed = crate::context::parse_context_overflow_limit(overflow_message);
        let next = match parsed {
            Some(limit) if limit < current => limit,
            _ if attempted_tokens > 8_192 => {
                let shrunk = (attempted_tokens.saturating_mul(85) / 100).max(8_192);
                if shrunk < current {
                    shrunk
                } else {
                    return Ok(());
                }
            }
            _ => return Ok(()),
        };
        if next >= current {
            return Ok(());
        }
        self.adaptive_context_window = Some(next);
        self.session.append_event(serde_json::json!({
            "type": "adaptive_context_window",
            "direction": "scale_down",
            "previous_window": current,
            "new_window": next,
            "parsed_limit": parsed,
            "attempted_tokens": attempted_tokens,
            "model": self.model,
        }))?;
        Ok(())
    }

    /// The wire-level output limit is sent only when the user explicitly set
    /// the model's `max_output_tokens` through `model_overrides`; builtin and
    /// conservative registry defaults clamp local budgets but must not force
    /// the field onto OpenAI-wire upstreams that reject it.
    pub(super) fn explicit_output_limit(&self, reserved_output_tokens: u64) -> Option<u64> {
        let descriptor = self
            .backend
            .model_descriptor(self.model.as_deref())
            .ok()
            .flatten()?;
        if !matches!(
            descriptor.sources.get("max_output_tokens"),
            Some(crate::providers::registry::FieldSource::UserOverride { .. })
        ) {
            return None;
        }
        Some(reserved_output_tokens.min(descriptor.max_output_tokens))
    }

    /// Turn-level wire output limit: when the user explicitly overrode
    /// `max_output_tokens` (e.g. `32768` or `65536` for a reasoning model)
    /// without lowering `context_budget.reserved_output_tokens` below the
    /// `DEFAULT_RESERVED_OUTPUT_TOKENS` (`8192`) default, forward the
    /// overridden limit rather than clamping it back down to `8192` (Issue #24).
    pub(super) fn explicit_turn_output_limit(
        &self,
        turn_budget: &crate::context::ContextBudget,
    ) -> Option<u64> {
        let descriptor = self
            .backend
            .model_descriptor(self.model.as_deref())
            .ok()
            .flatten()?;
        if !matches!(
            descriptor.sources.get("max_output_tokens"),
            Some(crate::providers::registry::FieldSource::UserOverride { .. })
        ) {
            return None;
        }
        let limit = if self.context_budget.reserved_output_tokens
            == crate::context::DEFAULT_RESERVED_OUTPUT_TOKENS
        {
            descriptor
                .max_output_tokens
                .min(turn_budget.max_tokens.saturating_sub(1).max(1))
        } else {
            turn_budget
                .reserved_output_tokens
                .min(descriptor.max_output_tokens)
        };
        Some(limit)
    }

    /// Monetary caps use the same durable budget owner as request/token limits.
    pub fn set_summary_cost_limit(
        &mut self,
        limit_micro_usd: Option<u64>,
    ) -> Result<(), AgentError> {
        if self.phase == AgentPhase::Closed {
            return Err(AgentError::Closed);
        }
        if self.phase != AgentPhase::Idle {
            return Err(AgentError::NotIdle);
        }
        let limits = self
            .governance
            .as_ref()
            .map_or_else(Default::default, |ledger| ledger.limits());
        let mut candidate = crate::governance::BudgetLedger::restore(&self.session, limits)
            .map_err(|e| AgentError::Governance(e.to_string()))?;
        candidate
            .set_summary_cost_limit(limit_micro_usd)
            .map_err(|e| AgentError::Governance(e.to_string()))?;
        candidate
            .persist(&mut self.session)
            .map_err(|e| AgentError::Governance(e.to_string()))?;
        self.governance = Some(candidate);
        Ok(())
    }

    fn ensure_summary_ledger(&mut self) -> Result<(), AgentError> {
        if self.governance.is_none() {
            let mut ledger =
                crate::governance::BudgetLedger::restore(&self.session, Default::default())
                    .map_err(|e| AgentError::Governance(e.to_string()))?;
            // A running turn owns one slot; its existing terminal paths release
            // it even when this is the first operation that needs a ledger.
            if self.phase == AgentPhase::Running {
                ledger
                    .charge(crate::governance::ResourceKind::Concurrency, 1)
                    .map_err(|e| AgentError::Governance(e.to_string()))?;
            }
            ledger
                .persist(&mut self.session)
                .map_err(|e| AgentError::Governance(e.to_string()))?;
            self.governance = Some(ledger);
        }
        Ok(())
    }

    /// Prepare provider context, compacting it first (pi) when the latest real
    /// usage plus an estimate of later records exceeds `window - reserve`,
    /// when the request cannot fit, or when `force` (a context overflow) asks.
    pub(super) fn prepare_semantic_provider_context<F: Fn() -> bool>(
        &mut self,
        budget: crate::context::ContextBudget,
        force: bool,
        cancelled: &F,
    ) -> Result<crate::context::PreparedContext, AgentError> {
        use crate::context::{ContextBudget, PreparedContext, estimate_tokens};
        if cancelled() {
            return Err(BackendError::Cancelled.into());
        }
        if budget.max_tokens <= budget.reserved_output_tokens {
            return Err(AgentError::InvalidTurn(
                "context budget has no input capacity".into(),
            ));
        }
        let turns = self.context_source_for_provider()?;
        let estimate = estimate_tokens(&turns);
        let unbounded = ContextBudget {
            max_tokens: u64::MAX,
            reserved_output_tokens: 0,
        };
        let previous = self.session.latest_semantic_checkpoint(unbounded)?;
        let settings = self.compaction;
        // `budget` may already exclude the instructions; the window does not.
        let window = self.context_budget().max_tokens.max(budget.max_tokens);
        // Adaptively scale default compaction thresholds for large windows (256K-1M+):
        // leaves ~64K headroom and ~80K verbatim tail on 1M models while keeping
        // exact 16,384 / 20,000 defaults on <=128K windows and explicit configs.
        let defaults = crate::config::CompactionSettings::default();
        let eff_reserve_setting =
            if window >= 256_000 && settings.reserve_tokens == defaults.reserve_tokens {
                settings.reserve_tokens.max((window / 16).min(65_536))
            } else {
                settings.reserve_tokens
            };
        let eff_keep_setting =
            if window >= 256_000 && settings.keep_recent_tokens == defaults.keep_recent_tokens {
                settings.keep_recent_tokens.max((window / 10).min(80_000))
            } else {
                settings.keep_recent_tokens
            };
        // The configured reserve applies while it leaves more than half the
        // window for context; a smaller window keeps only its output reservation.
        let reserve = if eff_reserve_setting.saturating_mul(2) < window {
            eff_reserve_setting.max(budget.reserved_output_tokens)
        } else {
            budget.reserved_output_tokens
        };
        // Usage reported before the latest compaction measured the old context.
        let stale: BTreeSet<&str> = previous
            .iter()
            .flat_map(|checkpoint| checkpoint.retained_ids.iter().map(String::as_str))
            .collect();
        let used =
            crate::context::estimate_context_tokens(&turns, window - budget.max_tokens, &|turn| {
                !stale.contains(turn.id.as_str())
            });
        let over = estimate.input_tokens > budget.max_tokens - budget.reserved_output_tokens;
        let triggered = force || (settings.enabled && used > window.saturating_sub(reserve));
        if !over && !triggered {
            return Ok(PreparedContext { turns, estimate });
        }
        // An early (threshold) compaction that cannot run leaves a context
        // that still fits; an over-budget or overflowed one fails explicitly.
        let required = over || force;
        let unchanged = PreparedContext { turns, estimate };
        // Compaction rewrites history over a possibly broken tail. Leftover
        // unknown outcomes veto it; the turn must fail explicitly here rather
        // than send an over-budget request.
        if let Some(reason) = self.automation_vetoed() {
            if !required {
                return Ok(unchanged);
            }
            self.session.append_event(serde_json::json!({
                "type": "automation_vetoed", "automation": "semantic_compaction",
                "reason": reason, "turn_id": self.active_turn_id,
            }))?;
            return Err(AgentError::Recovery(format!(
                "compaction vetoed: {reason}; resolve with /recovery inspect"
            )));
        }
        let source = self.selected_history()?;
        let branch_id = self.session.selected_tree_branch();
        let session_id = self.session.session_id().to_owned();
        let keep_tokens =
            eff_keep_setting.min((budget.max_tokens - budget.reserved_output_tokens) / 2);
        let scope = self
            .active_turn_id
            .clone()
            .unwrap_or_else(|| "manual-compaction".into());
        let pump =
            crate::input_queue::InputPump::new(&mut self.session, self.input_port.clone(), &scope);
        let plan = crate::context::prepare_semantic_compaction(
            &source,
            &session_id,
            &branch_id,
            keep_tokens,
            &|| pump.poll(cancelled()),
        );
        pump.finish()?;
        let plan = match plan {
            Ok(plan) => plan,
            Err(crate::context::ContextError::InvalidCheckpoint) if !required => {
                return Ok(unchanged);
            }
            Err(e) => {
                return Err(AgentError::InvalidTurn(format!(
                    "semantic compaction has no safe bounded cut: {e}"
                )));
            }
        };
        let data = plan
            .summary_request_data(&source, previous.as_ref())
            .map_err(|e| {
                AgentError::InvalidTurn(format!(
                    "semantic summary source is invalid or cannot advance: {e}"
                ))
            })?;
        let descriptor = self.backend.model_descriptor(self.model.as_deref())?;
        let summary_provider = descriptor.as_ref().map_or_else(
            || self.backend.name().to_owned(),
            |model| model.provider.clone(),
        );
        let request_budget = self.context_budget();
        // When the user explicitly raised `max_output_tokens` via `model_overrides`
        // (e.g. reasoning models with 16k-64k output budgets) without lowering
        // `context_budget.reserved_output_tokens` below the 8192 default, scale
        // the summary output cap from that override instead of starving reasoning
        // summaries at 8192 (Issue #26).
        let summary_output_cap = if self.context_budget.reserved_output_tokens
            == crate::context::DEFAULT_RESERVED_OUTPUT_TOKENS
            && let Some(model) = descriptor.as_ref()
            && matches!(
                model.sources.get("max_output_tokens"),
                Some(crate::providers::registry::FieldSource::UserOverride { .. })
            )
            && model.max_output_tokens > request_budget.reserved_output_tokens
        {
            model
                .max_output_tokens
                .min((request_budget.max_tokens / 4).max(request_budget.reserved_output_tokens))
        } else {
            request_budget.reserved_output_tokens
        };
        // pi: the history summary may use 80% of the reserve, a split-turn
        // prefix 50%; neither exceeds the effective summary output cap.
        let history_limit = (settings.reserve_tokens / 5 * 4 + settings.reserve_tokens % 5 * 4 / 5)
            .max(summary_output_cap.min(settings.reserve_tokens))
            .min(summary_output_cap);
        let prefix_limit = (settings.reserve_tokens / 2)
            .max(summary_output_cap / 2)
            .min(summary_output_cap);
        let parts = [
            ("history", data.history, history_limit),
            ("turn_prefix", data.turn_prefix, prefix_limit),
        ]
        .into_iter()
        .filter_map(|(part, text, limit)| text.map(|text| (part, text, limit)))
        .collect::<Vec<_>>();
        if parts.iter().any(|(_, _, limit)| *limit == 0) {
            return Err(AgentError::InvalidTurn(
                "semantic summary output budget is zero".into(),
            ));
        }
        let operation_id = next_id("semantic-compaction");
        let request_scope = self.provider_request_scope(
            &operation_id,
            crate::backend::RequestPurpose::SemanticCompaction,
        )?;
        let price = descriptor.as_ref().and_then(|model| model.price.as_ref());
        let mut requests = Vec::new();
        for (part, text, output_limit) in parts {
            let mut request_turn = Turn::new(
                format!("summary-{}", self.session.next_sequence()),
                TurnRole::User,
                text,
            );
            request_turn.created_at_ms = source.last().map_or(0, |turn| turn.created_at_ms);
            let request_estimate = estimate_tokens(std::slice::from_ref(&request_turn))
                .input_tokens
                .saturating_add(crate::context::SUMMARY_INSTRUCTIONS.len().div_ceil(4) as u64)
                .saturating_add(64);
            // Each summary request must itself fit the context window.
            if request_estimate.saturating_add(output_limit) > request_budget.max_tokens {
                return Err(AgentError::InvalidTurn("semantic summary source exceeds model/request budget; existing checkpoint retained".into()));
            }
            // Reserve the full allowed input window for a monetary ceiling. This
            // is an upper-bound reservation, never a claim about the actual bill.
            let quote = price
                .map(|price| {
                    crate::governance::quoted_summary_cost(
                        price,
                        request_budget.max_tokens,
                        output_limit,
                    )
                })
                .transpose()
                .map_err(|e| AgentError::Governance(e.to_string()))?;
            requests.push((part, request_turn, request_estimate, output_limit, quote));
        }
        self.ensure_summary_ledger()?;
        let ledger = self.governance.as_mut().expect("summary ledger");
        ledger
            .persist(&mut self.session)
            .map_err(|e| AgentError::Governance(e.to_string()))?;
        // Reserve every summary's token/cost ceiling before the first send. HTTP
        // admission is charged separately, only when the backend starts a send.
        let mut candidate =
            crate::governance::BudgetLedger::restore(&self.session, ledger.limits())
                .map_err(|e| AgentError::Governance(e.to_string()))?;
        for (_, _, request_estimate, output_limit, quote) in &requests {
            candidate
                .charge(
                    crate::governance::ResourceKind::InputTokens,
                    *request_estimate,
                )
                .and_then(|_| {
                    candidate.charge(crate::governance::ResourceKind::OutputTokens, *output_limit)
                })
                .and_then(|_| candidate.reserve_summary_cost(*quote))
                .map_err(|e| AgentError::Governance(e.to_string()))?;
        }
        candidate
            .persist(&mut self.session)
            .map_err(|e| AgentError::Governance(e.to_string()))?;
        self.governance = Some(candidate);
        if cancelled() {
            return Err(BackendError::Cancelled.into());
        }
        self.session
            .begin_operation(&crate::session::InterruptedOperation {
                operation_id: operation_id.clone(),
                kind: crate::session::OperationKind::Compaction,
                turn_id: scope.clone(),
                retry_requires_confirmation: false,
            })?;
        use sha2::{Digest, Sha256};
        let deadline = self.provider_request_deadline(&request_scope);
        let outcome = (|| -> Result<PreparedContext, AgentError> {
            let mut summaries = Vec::new();
            let mut total_usage = crate::backend::Usage::default();
            let mut reported_model = None;
            for (part, request_turn, request_estimate, output_limit, quote) in requests {
                self.session.append_event(serde_json::json!({
                    "type":"semantic_summary_requested", "operation_id":operation_id, "part":part,
                    "source":plan.source(), "source_end":plan.source_end(),
                    "request_sha256":format!("{:x}",Sha256::digest(request_turn.content.as_bytes())),
                    "requested_model":self.model, "provider":summary_provider, "backend":self.backend.name(), "model_metadata":descriptor,
                    "budget":request_budget, "approximate_input_tokens":request_estimate,
                    "max_output_tokens":output_limit, "reserved_cost_micro_usd":quote,
                    "price_known":price.is_some(),
                }))?;
                let metadata = serde_json::json!({"purpose":"semantic_compaction"});
                let request_turns = [request_turn];
                let request = CompletionRequest::new(
                    &operation_id,
                    &request_turns,
                    self.model.as_deref(),
                    &[],
                )
                .with_instructions(Some(crate::context::SUMMARY_INSTRUCTIONS))
                .with_metadata(Some(&metadata));
                let request = match self.explicit_output_limit(output_limit) {
                    Some(limit) => request.with_max_output_tokens(limit),
                    None => request,
                };
                let pump = crate::input_queue::InputPump::new(
                    &mut self.session,
                    self.input_port.clone(),
                    &scope,
                );
                let mut streamed_bytes = 0usize;
                let mut admission_error = None;
                let mut before_send = |_kind, actual_scope: &crate::backend::RequestScope| {
                    let result = pump.with_session(|session| {
                        admit_provider_send(
                            session,
                            &mut self.governance,
                            &mut self.worker_budget,
                            self.worker_admission_operation.as_deref(),
                            self.tools.as_ref(),
                            actual_scope,
                            &request_scope,
                        )
                    });
                    result.map_err(|error| {
                        admission_error = Some(error);
                        BackendError::AdmissionDenied("provider request denied by owner".into())
                    })
                };
                let request_cancelled = || {
                    pump.poll(
                        cancelled()
                            || self.tools.as_ref().is_some_and(|runtime| {
                                runtime.context.checked_policy_evidence().is_err()
                            }),
                    )
                };
                let mut control = crate::backend::RequestControl {
                    cancelled: &request_cancelled,
                    deadline,
                    scope: request_scope.clone(),
                    before_send: &mut before_send,
                };
                let response = self.backend.complete_with_request_control(
                    request,
                    &mut control,
                    &mut |event| {
                        if let ProviderEvent::TextDelta { delta } = event {
                            streamed_bytes = streamed_bytes.saturating_add(delta.len());
                            if streamed_bytes > crate::context::MAX_SUMMARY_BYTES {
                                return Err(BackendError::InvalidResponse(
                                    "semantic summary exceeded byte limit".into(),
                                ));
                            }
                        }
                        Ok(())
                    },
                );
                pump.finish()?;
                if let Some(error) = admission_error {
                    return Err(error);
                }
                let response = response?;
                let actual_cost = response
                    .usage
                    .map(|usage| {
                        price
                            .map(|price| {
                                crate::governance::quoted_summary_cost(
                                    price,
                                    usage.input_tokens,
                                    usage.output_tokens,
                                )
                            })
                            .transpose()
                    })
                    .transpose()
                    .map_err(|e| AgentError::Governance(e.to_string()))?
                    .flatten();
                let mut raw_end = response
                    .content
                    .len()
                    .min(crate::context::MAX_SUMMARY_BYTES);
                while !response.content.is_char_boundary(raw_end) {
                    raw_end -= 1;
                }
                let annotation_bytes = serde_json::to_vec(&response.annotations)
                    .map_err(|e| AgentError::InvalidTurn(e.to_string()))?;
                let annotations = if annotation_bytes.len() <= crate::context::MAX_SUMMARY_BYTES {
                    serde_json::to_value(&response.annotations).expect("JSON values serialize")
                } else {
                    serde_json::json!({"omitted":true,"bytes":annotation_bytes.len(),
                    "sha256":format!("{:x}",Sha256::digest(&annotation_bytes))})
                };
                self.session.append_event(serde_json::json!({
                    "type":"semantic_summary_response", "operation_id":operation_id, "part":part,
                    "source":plan.source(), "response_id":response.response_id, "provider":summary_provider, "backend":self.backend.name(),
                    "model":response.model, "usage":response.usage, "usage_cost_estimate_micro_usd":actual_cost, "cost_basis":"reported_tokens_at_recorded_model_rates",
                    "raw_summary":&response.content[..raw_end], "raw_summary_bytes":response.content.len(),
                    "raw_summary_truncated":raw_end < response.content.len(),
                    "raw_summary_sha256":format!("{:x}",Sha256::digest(response.content.as_bytes())),
                    "annotations":annotations,
                }))?;
                if let Some(usage) = response.usage {
                    let ledger = self.governance.as_mut().expect("summary ledger");
                    ledger
                        .charge(
                            crate::governance::ResourceKind::InputTokens,
                            usage.input_tokens.saturating_sub(request_estimate),
                        )
                        .and_then(|_| {
                            ledger.charge(
                                crate::governance::ResourceKind::OutputTokens,
                                usage.output_tokens.saturating_sub(output_limit),
                            )
                        })
                        .and_then(|_| {
                            ledger.reserve_summary_cost(
                                actual_cost
                                    .zip(quote)
                                    .map(|(actual, quote)| actual.saturating_sub(quote)),
                            )
                        })
                        .and_then(|_| ledger.persist(&mut self.session))
                        .map_err(|e| AgentError::Governance(e.to_string()))?;
                }
                if cancelled() {
                    return Err(BackendError::Cancelled.into());
                }
                if response.usage.is_some_and(|usage| {
                    usage.input_tokens.saturating_add(output_limit) > request_budget.max_tokens
                }) {
                    return Err(AgentError::InvalidTurn("summary actual input usage exceeds request budget; previous checkpoint retained".into()));
                }
                let (summary, usage) = plan
                    .validate_summary_completion(&response, output_limit)
                    .map_err(|e| {
                        AgentError::InvalidTurn(format!(
                            "invalid semantic summary; previous checkpoint retained: {e}"
                        ))
                    })?;
                total_usage.input_tokens += usage.input_tokens;
                total_usage.output_tokens += usage.output_tokens;
                total_usage.total_tokens += usage.total_tokens;
                total_usage.cache_read_tokens += usage.cache_read_tokens;
                total_usage.cache_write_tokens += usage.cache_write_tokens;
                total_usage.reasoning_tokens += usage.reasoning_tokens;
                reported_model = reported_model.or(response.model);
                summaries.push((part, summary));
            }
            let (history, prefix) = match summaries.as_slice() {
                [("history", history), ("turn_prefix", prefix)] => {
                    (history.as_str(), Some(prefix.as_str()))
                }
                [("turn_prefix", prefix)] => (data.carried_summary.as_str(), Some(prefix.as_str())),
                [(_, history)] => (history.as_str(), None),
                _ => unreachable!("a compaction summarizes history or a turn prefix"),
            };
            let summary = crate::context::merge_summaries(history, prefix);
            let reported_model = reported_model
                .or_else(|| self.model.clone())
                .or_else(|| self.backend.model().map(str::to_owned))
                .ok_or_else(|| {
                    AgentError::InvalidTurn("summary model identity is unavailable".into())
                })?;
            let checkpoint = plan
                .finalize(
                    &self.selected_history()?,
                    summary,
                    summary_provider.clone(),
                    reported_model,
                    total_usage,
                    budget,
                    cancelled,
                )
                .map_err(|e| {
                    AgentError::InvalidTurn(format!("semantic checkpoint rejected: {e}"))
                })?;
            self.session.append_semantic_checkpoint_for_operation(
                &checkpoint,
                budget,
                cancelled,
                Some(&operation_id),
            )?;
            let turns = crate::context::restore_semantic_checkpoint(
                &self.selected_history()?,
                &checkpoint,
                self.session.session_id(),
                &self.session.selected_tree_branch(),
                budget,
            )
            .map_err(|e| AgentError::Recovery(e.to_string()))?;
            Ok(PreparedContext {
                estimate: estimate_tokens(&turns),
                turns,
            })
        })();
        let status = match &outcome {
            Ok(_) => crate::session::OperationOutcome::Succeeded,
            Err(AgentError::Backend(BackendError::Cancelled)) => {
                crate::session::OperationOutcome::Cancelled
            }
            Err(AgentError::Backend(
                BackendError::Transport(_)
                | BackendError::HttpStatus { .. }
                | BackendError::InvalidResponse(_),
            )) => crate::session::OperationOutcome::Interrupted,
            Err(_) => crate::session::OperationOutcome::Failed,
        };
        self.session.finish_operation(&operation_id, status)?;
        // Issue #26: During an active turn (`active_turn_id.is_some()`), an early
        // threshold compaction (`!required`) leaves an `unchanged` context that
        // still fits within the window. If the provider returned a truncated or
        // invalid semantic summary, retain the previous checkpoint, record a
        // durable skip event, and let the active turn proceed with `unchanged`
        // instead of aborting. Manual `/compact` (`active_turn_id.is_none()`) and
        // over-budget/forced compaction (`required == true`) remain fail-closed.
        if !required
            && self.active_turn_id.is_some()
            && let Err(AgentError::InvalidTurn(ref reason)) = outcome
        {
            self.session.append_event(serde_json::json!({
                "type": "context_compaction_skipped",
                "trigger": "auto_threshold",
                "semantic": true,
                "operation_id": operation_id,
                "turn_id": self.active_turn_id,
                "reason": reason,
                "previous_checkpoint_retained": true,
                "estimated_tokens": unchanged.estimate.input_tokens,
                "budget": budget,
            }))?;
            return Ok(unchanged);
        }
        outcome
    }

    /// Compact through the selected provider and publish only a validated,
    /// durable semantic checkpoint. Compatible hosts may call this synchronously.
    pub fn compact_context(&mut self) -> Result<CompactionReport, AgentError> {
        self.compact_context_with_control(|| false)
    }

    /// Explicit headless/manual compaction supporting optional custom summary
    /// instructions and emitting unified `CompactionStarted`/`CompactionCompleted`
    /// lifecycle events (`ZPP-027`, Issue `#29` P1-10).
    pub fn compact_context_with_instructions(
        &mut self,
        instructions: Option<&str>,
        cancelled: impl Fn() -> bool,
    ) -> Result<CompactionReport, AgentError> {
        if let Some(note) = instructions.map(str::trim).filter(|s| !s.is_empty()) {
            self.session.append_event(serde_json::json!({
                "type": "compaction_instructions",
                "instructions": note,
            }))?;
        }
        let before_est = if self.session.is_slab_backed() {
            crate::context::estimate_tokens_from_views(self.session.iter_turn_views()).input_tokens
        } else {
            self.context_source_for_provider()
                .map(|t| crate::context::estimate_tokens(&t).input_tokens)
                .unwrap_or(0)
        };
        super::emit_tool_event(
            &mut self.events,
            self.live_tool_sink.as_ref(),
            super::AgentEvent::CompactionStarted {
                trigger: "explicit".into(),
                before_tokens: before_est,
            },
        );
        let report = self.compact_context_with_control(cancelled)?;
        let summary = report
            .semantic_checkpoint
            .as_ref()
            .map(|cp| cp.summary.clone());
        super::emit_tool_event(
            &mut self.events,
            self.live_tool_sink.as_ref(),
            super::AgentEvent::CompactionCompleted {
                trigger: "explicit".into(),
                compacted: report.compacted,
                before_tokens: report.estimated_tokens_before,
                after_tokens: report.estimated_tokens_after,
                summary,
                boundary_seq: report.marker_sequence,
            },
        );
        Ok(report)
    }

    pub fn compact_context_with_control(
        &mut self,
        cancelled: impl Fn() -> bool,
    ) -> Result<CompactionReport, AgentError> {
        if self.phase == AgentPhase::Closed {
            return Err(AgentError::Closed);
        }
        if self.phase != AgentPhase::Idle {
            return Err(AgentError::NotIdle);
        }
        if !self.operation_recovery().is_empty() {
            return Err(AgentError::Recovery(
                "resolve interrupted operations before compaction".into(),
            ));
        }
        let source_turns = self.session.turn_count();
        let before = if self.session.is_slab_backed() {
            crate::context::estimate_tokens_from_views(self.session.iter_turn_views())
        } else {
            crate::context::estimate_tokens(&self.context_source_for_provider()?)
        };
        let previous = self
            .session
            .latest_semantic_checkpoint(crate::context::ContextBudget {
                max_tokens: u64::MAX,
                reserved_output_tokens: 0,
            })?;
        // Manual compaction has no active user turn, but its existing owner
        // still services queue tickets while waiting for the summary provider.
        // Match InputPump's manual scope and retire it on success or failure.
        self.input_port.set_scope(Some("manual-compaction"));
        let preparing = self.input_port.preparation();
        let result =
            self.prepare_semantic_provider_context(self.context_budget(), false, &cancelled);
        drop(preparing);
        self.input_port.set_scope(None);
        let prepared = result?;
        let checkpoint =
            self.session
                .latest_semantic_checkpoint(crate::context::ContextBudget {
                    max_tokens: u64::MAX,
                    reserved_output_tokens: 0,
                })?;
        let compacted = checkpoint != previous;
        let marker_sequence = self.session.next_sequence();
        self.session.append_event(serde_json::json!({
            "type": if compacted { "context_compacted" } else { "context_compaction_skipped" },
            "trigger": "manual_slash", "semantic": true,
            "reason": if compacted { "semantic_checkpoint_committed" } else { "within_budget" },
            "source_turns": source_turns, "estimated_tokens": prepared.estimate.input_tokens,
            "budget": self.context_budget(),
        }))?;
        Ok(CompactionReport {
            compacted,
            already_recorded: !compacted && checkpoint.is_some(),
            source_turns,
            prepared_turns: prepared.turns.len(),
            estimated_tokens_before: before.input_tokens,
            estimated_tokens_after: prepared.estimate.input_tokens,
            marker_sequence,
            semantic_checkpoint: checkpoint,
        })
    }
}

#[cfg(test)]
mod compaction_report_tests {
    use super::super::CompactionReport;

    #[test]
    fn compaction_report_serializes_without_the_legacy_digest_checkpoint() {
        let fields = serde_json::json!({
            "compacted": false, "already_recorded": false, "source_turns": 3,
            "prepared_turns": 3, "estimated_tokens_before": 40,
            "estimated_tokens_after": 40, "marker_sequence": 7,
        });
        let report: CompactionReport = serde_json::from_value(fields.clone()).unwrap();
        let mut serialized = serde_json::to_value(&report).unwrap();
        assert_eq!(serialized["semantic_checkpoint"], serde_json::Value::Null);
        serialized
            .as_object_mut()
            .unwrap()
            .remove("semantic_checkpoint");
        assert_eq!(serialized, fields);
        // A report serialized before ZE-235 still reads, its digest checkpoint ignored.
        for legacy in [
            serde_json::Value::Null,
            serde_json::json!({"source_start":0,"source_end":2,"source_sha256":"ab",
                "summary":"Compacted context checkpoint","estimated_tokens_before":9,
                "estimated_tokens_after":4}),
        ] {
            let mut old = fields.clone();
            old["checkpoint"] = legacy;
            old["semantic_checkpoint"] = serde_json::Value::Null;
            let read: CompactionReport = serde_json::from_value(old).unwrap();
            assert_eq!(read, report);
        }
    }
}
