//! Adaptive optimization feedback (H38): cardinality error tracking, generic
//! vs custom plan choice and statistics freshness.

use std::collections::BTreeMap;

use crate::cost::CostModel;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanMode {
    Auto,
    ForceGeneric,
    ForceCustom,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct FeedbackKey {
    pub plan_hash: u64,
    pub operator: u32,
}

impl FeedbackKey {
    pub fn new(plan_hash: u64, operator: u32) -> Self {
        Self {
            plan_hash,
            operator,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FeedbackObservation {
    pub key: FeedbackKey,
    pub ratio: f64,
    pub samples: u32,
}

impl FeedbackObservation {
    pub fn error(&self) -> f64 {
        (self.ratio - 1.0).abs()
    }

    pub fn should_reopt(&self, max_error: f64, min_samples: u32) -> bool {
        self.samples >= min_samples && self.error() > max_error
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FeedbackStore {
    samples: BTreeMap<FeedbackKey, (f64, u32)>,
}

impl FeedbackStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record actual/estimated rows with an EWMA ratio.
    pub fn record(&mut self, key: FeedbackKey, estimated: f64, actual: f64, alpha: f64) {
        if estimated <= 0.0 || actual < 0.0 {
            return;
        }
        let ratio = actual / estimated;
        let entry = self.samples.entry(key).or_insert((ratio, 0));
        if entry.1 == 0 {
            *entry = (ratio, 1);
        } else {
            entry.0 = alpha * ratio + (1.0 - alpha) * entry.0;
            entry.1 += 1;
        }
    }

    pub fn ratio(&self, key: &FeedbackKey) -> Option<f64> {
        self.samples.get(key).map(|(ratio, _)| *ratio)
    }

    pub fn samples(&self, key: &FeedbackKey) -> u32 {
        self.samples.get(key).map_or(0, |(_, count)| *count)
    }

    pub fn should_reopt(&self, key: &FeedbackKey, max_error: f64, min_samples: u32) -> bool {
        self.samples.get(key).is_some_and(|(ratio, count)| {
            *count >= min_samples && (ratio - 1.0).abs() > max_error
        })
    }

    pub fn observation(&self, key: &FeedbackKey) -> Option<FeedbackObservation> {
        self.samples.get(key).map(|(ratio, samples)| FeedbackObservation {
            key: *key,
            ratio: *ratio,
            samples: *samples,
        })
    }

    pub fn observations(&self) -> Vec<FeedbackObservation> {
        self.samples
            .iter()
            .map(|(key, (ratio, samples))| FeedbackObservation {
                key: *key,
                ratio: *ratio,
                samples: *samples,
            })
            .collect()
    }
}

/// Auto uses the generic plan when its cost is within `threshold` of custom.
pub fn choose_mode(
    mode: PlanMode,
    estimated_generic: f64,
    estimated_custom: f64,
    threshold: f64,
) -> PlanMode {
    match mode {
        PlanMode::ForceGeneric | PlanMode::ForceCustom => mode,
        PlanMode::Auto => {
            if estimated_generic <= estimated_custom * threshold {
                PlanMode::ForceGeneric
            } else {
                PlanMode::ForceCustom
            }
        }
    }
}

/// Advisory cache admission: do not cache one-off expensive plans.
pub fn should_admit_plan(estimated_cost: f64, expected_reuse: u32) -> bool {
    expected_reuse >= 2 && estimated_cost <= 1_000_000.0
}

/// Closed loop: observe real cardinalities, calibrate the cost model and flag
/// when the plan should be re-optimized.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AdaptivePlanner {
    pub feedback: FeedbackStore,
    pub model: CostModel,
    pub reopt_count: u64,
}

impl AdaptivePlanner {
    pub fn new(model: CostModel) -> Self {
        Self {
            feedback: FeedbackStore::new(),
            model,
            reopt_count: 0,
        }
    }

    pub fn observe(
        &mut self,
        key: FeedbackKey,
        estimated_rows: f64,
        actual_rows: f64,
        max_error: f64,
    ) -> bool {
        self.feedback.record(key, estimated_rows, actual_rows, 0.5);
        self.model.calibrate(estimated_rows, actual_rows);
        if self.feedback.should_reopt(&key, max_error, 2) {
            self.reopt_count += 1;
            true
        } else {
            false
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StatsFreshness {
    pub collected_rows: u64,
    pub current_rows: u64,
    pub threshold: f64,
}

impl StatsFreshness {
    pub fn new(collected_rows: u64, current_rows: u64, threshold: f64) -> Self {
        Self {
            collected_rows,
            current_rows,
            threshold,
        }
    }

    pub fn stale(&self) -> bool {
        if self.collected_rows == 0 {
            return self.current_rows > 0;
        }
        let delta = (self.current_rows as f64 - self.collected_rows as f64).abs();
        delta / self.collected_rows as f64 > self.threshold
    }
}
