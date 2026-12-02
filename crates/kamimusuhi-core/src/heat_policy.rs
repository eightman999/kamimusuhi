//! Pure heat / reinforcement policy for memory recall.
//!
//! Distilled from the FIO experience store: a memory warms only through
//! explicit usage feedback, and the stability of a hot memory grows
//! logarithmically with use so that no attractor can freeze in place.
//!
//! This module performs no I/O and keeps no state. Every function is a total
//! function over its inputs, including non-finite floating point values.

/// Base stability window: six hours.
pub const S_BASE_SECONDS: f64 = 21_600.0;
/// Upper clamp for live heat.
pub const HEAT_MAX: f64 = 4.0;
/// Floor below which a memory stops being "hot".
pub const HEAT_FLOOR: f64 = 0.05;

/// Per-item reinforcement decision derived from usage feedback.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReinforcementDecision {
    /// The item was injected and declared used: warm it.
    Reinforce,
    /// The item was injected but declared unused: cool it.
    Cool,
    /// No declaration available: leave it alone.
    Neutral,
}

/// Aggregated result of applying usage feedback to an injected set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageFeedback<T> {
    /// IDs to reinforce: `injected ∩ declared_used`.
    pub reinforce: Vec<T>,
    /// IDs to cool: injected but not declared used (only when declared).
    pub cool: Vec<T>,
}

/// Logarithmic stability window in seconds.
///
/// `S_BASE_SECONDS * (1 + ln(1 + use_count)) * type_multiplier * exp(0.45 * valence)`.
///
/// Non-finite inputs (or an intermediate overflow) collapse to the safe finite
/// fallback [`S_BASE_SECONDS`]; the result is always finite and at least `1.0`.
pub fn stability_seconds(use_count: u32, type_multiplier: f64, valence: f64) -> f64 {
    if !type_multiplier.is_finite() || !valence.is_finite() {
        return S_BASE_SECONDS;
    }
    if type_multiplier <= 0.0 {
        return 1.0;
    }
    // 0.45 * 1575 > 708.75 (f64 exp overflow threshold) -> fallback S_BASE_SECONDS.
    // 0.45 * -1660 < -747 (f64 subnormal underflow to 0.0) -> floor 1.0.
    if valence > 1575.0 {
        return S_BASE_SECONDS;
    }
    if valence < -1660.0 {
        return 1.0;
    }
    let log_factor = 1.0 + (1.0 + use_count as f64).ln();
    let exp_factor = (0.45 * valence).exp();
    if !exp_factor.is_finite() {
        return S_BASE_SECONDS;
    }
    if exp_factor == 0.0 {
        return 1.0;
    }
    let base_scaled = S_BASE_SECONDS * log_factor;
    let with_mult = base_scaled * type_multiplier;
    if !with_mult.is_finite() {
        return S_BASE_SECONDS;
    }
    let value = with_mult * exp_factor;
    if value.is_finite() {
        value.max(1.0)
    } else {
        S_BASE_SECONDS
    }
}

/// Decayed heat of a memory.
///
/// `base_heat * exp(-max(elapsed_secs, 0) / max(stability_secs, 1))`, clamped to
/// `[0.0, HEAT_MAX]`. A NaN anywhere yields `0.0`; no non-finite value escapes.
pub fn live_heat(base_heat: f64, elapsed_secs: f64, stability_secs: f64) -> f64 {
    if base_heat.is_nan() || elapsed_secs.is_nan() || stability_secs.is_nan() {
        return 0.0;
    }
    if base_heat <= 0.0 {
        return 0.0;
    }
    if elapsed_secs.is_infinite() {
        return if elapsed_secs.is_sign_positive() {
            0.0
        } else {
            base_heat.clamp(0.0, HEAT_MAX)
        };
    }
    let elapsed = elapsed_secs.max(0.0);
    let stability = stability_secs.max(1.0);
    let decay = if stability.is_infinite() {
        1.0
    } else {
        (-elapsed / stability).exp()
    };
    if !decay.is_finite() || decay <= 0.0 {
        return 0.0;
    }
    if !base_heat.is_finite() {
        return HEAT_MAX;
    }
    let value = base_heat * decay;
    if value.is_nan() {
        0.0
    } else {
        value.clamp(0.0, HEAT_MAX)
    }
}

/// Apply usage feedback to a set of injected IDs.
///
/// Reinforcement touches ONLY `injected ∩ declared_used`; a non-injected ID is
/// never reinforced. When `declared_used` is `None` (the field was omitted) the
/// call is neutral: nothing is reinforced and nothing is cooled, so unreported
/// injected IDs are not punished. Cooling happens only for `Some(used)`, and
/// only for injected IDs absent from `used`.
///
/// Results preserve the injected order and are de-duplicated.
pub fn apply_usage_feedback<T: Clone + Eq>(
    injected: &[T],
    declared_used: Option<&[T]>,
) -> UsageFeedback<T> {
    let Some(used) = declared_used else {
        return UsageFeedback {
            reinforce: Vec::new(),
            cool: Vec::new(),
        };
    };

    let mut reinforce: Vec<T> = Vec::new();
    let mut cool: Vec<T> = Vec::new();
    for item in injected {
        if used.contains(item) {
            if !reinforce.contains(item) {
                reinforce.push(item.clone());
            }
        } else if !cool.contains(item) {
            cool.push(item.clone());
        }
    }

    UsageFeedback { reinforce, cool }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn none_is_neutral() {
        let injected = vec![1, 2, 3];
        let fb = apply_usage_feedback(&injected, None);
        assert!(fb.reinforce.is_empty());
        assert!(fb.cool.is_empty());
    }

    #[test]
    fn intersection_only() {
        let injected = vec![1, 2, 3];
        let used = vec![2, 3, 4];
        let fb = apply_usage_feedback(&injected, Some(&used));
        assert_eq!(fb.reinforce, vec![2, 3]);
        assert_eq!(fb.cool, vec![1]);
    }

    #[test]
    fn results_are_deduplicated_in_injected_order() {
        let injected = vec![3, 1, 3, 2, 1];
        let used = vec![1, 3, 9];
        let fb = apply_usage_feedback(&injected, Some(&used));
        assert_eq!(fb.reinforce, vec![3, 1]);
        assert_eq!(fb.cool, vec![2]);
    }

    #[test]
    fn stability_is_logarithmic_not_linear() {
        let one = stability_seconds(1, 1.0, 0.0);
        let two = stability_seconds(2, 1.0, 0.0);
        let million = stability_seconds(1_000_000, 1.0, 0.0);
        // A million-fold increase in use count adds only a few base windows.
        assert!(million < one * 10.0);
        assert!(two > one);
        // And it stays far below a linear extrapolation.
        assert!(million < 1_000_000.0);
    }

    #[test]
    fn live_heat_decays_and_clamps() {
        assert_eq!(live_heat(2.0, 0.0, 100.0), 2.0);
        assert_eq!(live_heat(f64::NAN, 1.0, 1.0), 0.0);
        assert_eq!(live_heat(-1.0, 1.0, 1.0), 0.0);
        assert_eq!(live_heat(100.0, 0.0, 1.0), HEAT_MAX);
        assert!(live_heat(2.0, 100.0, 10.0) < 1.0);
    }
}
