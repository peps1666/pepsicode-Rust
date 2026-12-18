//! Shared request allocation and model cost accounting.
//!
//! 1:1 compatible with `pepsicode/execution/budget.py` and `pepsicode/llm/cost_tracker.py`.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use pepsicode_protocol::Usage;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum BudgetError {
    #[error("Task budget must be a positive finite USD estimate")]
    InvalidBudgetLimit,
    #[error("modelRequestLimit must be a positive integer")]
    InvalidRequestLimit,
    #[error("Budget exceeded: ${spent:.4} >= ${limit:.4}")]
    BudgetExceeded { limit: f64, spent: f64 },
    #[error("Model usage unavailable; cannot safely continue a budget-limited task")]
    UnmeteredUsage,
    #[error("{0}")]
    RequestLimitReached(String),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModelPricing {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
}

impl ModelPricing {
    pub fn for_model(model: &str) -> Self {
        match model {
            "claude-sonnet-4-20250514" => Self {
                input: 3.0,
                output: 15.0,
                cache_read: 0.30,
                cache_write: 3.75,
            },
            "claude-opus-4-20250514" => Self {
                input: 15.0,
                output: 75.0,
                cache_read: 1.50,
                cache_write: 18.75,
            },
            "claude-haiku-3-20240307" => Self {
                input: 0.25,
                output: 1.25,
                cache_read: 0.03,
                cache_write: 0.30,
            },
            "gpt-4o" => Self {
                input: 2.50,
                output: 10.0,
                cache_read: 1.25,
                cache_write: 2.50,
            },
            "gpt-4o-mini" => Self {
                input: 0.15,
                output: 0.60,
                cache_read: 0.08,
                cache_write: 0.15,
            },
            "gpt-4-turbo" => Self {
                input: 10.0,
                output: 30.0,
                cache_read: 5.0,
                cache_write: 10.0,
            },
            _ => Self {
                input: 3.0,
                output: 15.0,
                cache_read: 0.30,
                cache_write: 3.75,
            },
        }
    }

    pub fn calculate_cost(&self, usage: Usage) -> f64 {
        (usage.input_tokens as f64 * self.input
            + usage.output_tokens as f64 * self.output
            + usage.cache_read_tokens as f64 * self.cache_read
            + usage.cache_write_tokens as f64 * self.cache_write)
            / 1_000_000.0
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub cost_usd: f64,
    pub call_count: u64,
    pub error_count: u64,
    pub total_duration_ms: u64,
}

impl ModelUsage {
    pub fn total_tokens(&self) -> u64 {
        self.input_tokens + self.output_tokens + self.cache_read_tokens + self.cache_write_tokens
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CostTracker {
    pub by_model: BTreeMap<String, ModelUsage>,
    pub total_cost_usd: f64,
}

impl CostTracker {
    pub fn add_usage(&mut self, model: &str, usage: Usage, duration_ms: u64) -> f64 {
        let cost = ModelPricing::for_model(model).calculate_cost(usage);
        let entry = self.by_model.entry(model.to_string()).or_default();
        entry.input_tokens += usage.input_tokens;
        entry.output_tokens += usage.output_tokens;
        entry.cache_read_tokens += usage.cache_read_tokens;
        entry.cache_write_tokens += usage.cache_write_tokens;
        entry.cost_usd += cost;
        entry.call_count += 1;
        entry.total_duration_ms += duration_ms;
        self.total_cost_usd += cost;
        cost
    }
}

struct BudgetState {
    tracker: CostTracker,
    limit: Option<f64>,
    max_requests: u32,
    requests: u32,
    unmetered: bool,
    coordinator_reserve: u32,
}

/// Shared request/cost budget across a parent task and all of its sub-agents.
#[derive(Clone)]
pub struct RequestBudget {
    inner: Arc<Mutex<BudgetState>>,
    priced_in_flight: Arc<AtomicBool>,
}

/// `Send + Sync` RAII guard returned when reserving a priced request; releases the
/// in-flight serialization slot on drop without holding a `std::sync::MutexGuard`
/// across async `.await` points.
pub struct BudgetPermit {
    priced_in_flight: Option<Arc<AtomicBool>>,
}

impl Drop for BudgetPermit {
    fn drop(&mut self) {
        if let Some(flag) = self.priced_in_flight.take() {
            flag.store(false, Ordering::Release);
        }
    }
}

impl RequestBudget {
    pub fn new(
        limit: Option<f64>,
        max_requests: u32,
        coordinator_reserve: u32,
    ) -> Result<Self, BudgetError> {
        if let Some(lim) = limit
            && (!lim.is_finite() || lim <= 0.0)
        {
            return Err(BudgetError::InvalidBudgetLimit);
        }
        if max_requests < 1 {
            return Err(BudgetError::InvalidRequestLimit);
        }
        Ok(Self {
            inner: Arc::new(Mutex::new(BudgetState {
                tracker: CostTracker::default(),
                limit,
                max_requests,
                requests: 0,
                unmetered: false,
                coordinator_reserve,
            })),
            priced_in_flight: Arc::new(AtomicBool::new(false)),
        })
    }

    pub fn is_unmetered(&self) -> bool {
        self.inner.lock().expect("budget mutex poisoned").unmetered
    }

    pub fn requests_used(&self) -> u32 {
        self.inner.lock().expect("budget mutex poisoned").requests
    }

    pub fn total_cost_usd(&self) -> f64 {
        self.inner
            .lock()
            .expect("budget mutex poisoned")
            .tracker
            .total_cost_usd
    }

    /// Reserve a single model request slot (and serialize transport when a USD budget cap is set).
    pub fn reserve_request(
        &self,
        is_worker: bool,
        child_quota: Option<(u32, u32)>,
        model: &str,
        request_body: &Value,
        max_tokens: u64,
    ) -> Result<BudgetPermit, BudgetError> {
        let has_cap = self
            .inner
            .lock()
            .expect("budget mutex poisoned")
            .limit
            .is_some();

        let guard_flag = if has_cap {
            while self
                .priced_in_flight
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
            {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Some(Arc::clone(&self.priced_in_flight))
        } else {
            None
        };

        let permit = BudgetPermit {
            priced_in_flight: guard_flag,
        };

        let mut state = self.inner.lock().expect("budget mutex poisoned");

        Self::check_state(&state, is_worker)?;
        if let Some((used, limit)) = child_quota
            && used >= limit
        {
            return Err(BudgetError::RequestLimitReached(
                "Sub-agent model request limit reached".into(),
            ));
        }

        if let Some(limit) = state.limit {
            let pricing = ModelPricing::for_model(model);
            let body_bytes = serde_json::to_vec(request_body)
                .map(|b| b.len())
                .unwrap_or(0) as f64;
            let projected =
                (body_bytes * pricing.input + max_tokens as f64 * pricing.output) / 1_000_000.0;
            if state.tracker.total_cost_usd + projected > limit {
                return Err(BudgetError::BudgetExceeded {
                    limit,
                    spent: state.tracker.total_cost_usd + projected,
                });
            }
        }

        state.requests += 1;
        drop(state);
        Ok(permit)
    }

    fn check_state(state: &BudgetState, is_worker: bool) -> Result<(), BudgetError> {
        if let Some(limit) = state.limit {
            if state.unmetered {
                return Err(BudgetError::UnmeteredUsage);
            }
            if state.tracker.total_cost_usd >= limit {
                return Err(BudgetError::BudgetExceeded {
                    limit,
                    spent: state.tracker.total_cost_usd,
                });
            }
        }
        if state.requests >= state.max_requests {
            return Err(BudgetError::RequestLimitReached(
                "Shared model request limit reached".into(),
            ));
        }
        if is_worker
            && state.max_requests.saturating_sub(state.requests) <= state.coordinator_reserve
        {
            return Err(BudgetError::RequestLimitReached(
                "Remaining requests are reserved for the coordinator".into(),
            ));
        }
        Ok(())
    }

    pub fn record_usage(&self, model: &str, usage: Option<Usage>, duration_ms: u64) {
        let mut state = self.inner.lock().expect("budget mutex poisoned");
        match usage {
            Some(u) => {
                state.tracker.add_usage(model, u, duration_ms);
            }
            None => {
                state.unmetered = true;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn enforces_coordinator_reserve_and_unmetered_lockout() {
        let budget = RequestBudget::new(Some(1.0), 3, 1).unwrap();
        let body = json!({"model": "claude-sonnet-4-20250514", "messages": []});

        {
            let _p = budget
                .reserve_request(true, None, "claude-sonnet-4-20250514", &body, 1024)
                .unwrap();
        }
        budget.record_usage(
            "claude-sonnet-4-20250514",
            Some(Usage {
                input_tokens: 1000,
                output_tokens: 500,
                ..Default::default()
            }),
            50,
        );
        {
            let _p = budget
                .reserve_request(true, None, "claude-sonnet-4-20250514", &body, 1024)
                .unwrap();
        }
        // Now 2 of 3 used -> 1 left == coordinator_reserve -> worker blocked, coordinator allowed
        let worker_err = budget
            .reserve_request(true, None, "claude-sonnet-4-20250514", &body, 1024)
            .err()
            .unwrap();
        assert!(matches!(worker_err, BudgetError::RequestLimitReached(_)));

        // Missing usage marks budget unmetered -> blocks further budget-limited requests
        budget.record_usage("claude-sonnet-4-20250514", None, 10);
        assert!(budget.is_unmetered());
        let err = budget
            .reserve_request(false, None, "claude-sonnet-4-20250514", &body, 1024)
            .err()
            .unwrap();
        assert!(matches!(err, BudgetError::UnmeteredUsage));
    }
}
