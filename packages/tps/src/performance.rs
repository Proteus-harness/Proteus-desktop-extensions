//! Numeric session telemetry. Never keep a transcript or a usage ledger here.
use crate::{Model, Value, ValueExt, decimal, sample};

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Rates {
    pub live: Option<f64>,
    pub ttft: Option<f64>,
    pub average: Option<f64>,
}

impl Rates {
    pub fn read(state: &Value, selected: Option<&Model>, running: bool) -> Self {
        let metrics = state.at("generation_metrics");
        if !sample::matches_model(metrics, selected) {
            return Self::default();
        }
        let live = metrics
            .f64("live_tps")
            .filter(|v| running && v.is_finite() && *v > 0.);
        let ttft = metrics
            .at("ttft_ms_sum")
            .as_u64()
            .zip(metrics.at("ttft_samples").as_u64())
            .filter(|(_, count)| *count > 0)
            .map(|(sum, count)| sum as f64 / count as f64);
        Self {
            live,
            ttft,
            average: None,
        }
    }
}

pub(super) fn duration(ms: f64) -> String {
    if ms < 1000. {
        format!("{ms:.0}\u{a0}мс")
    } else {
        format!("{}\u{a0}с", decimal(ms / 1000.))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proteus_extension::json;

    #[test]
    fn streamed_rates_are_scoped_and_elapsed_units_do_not_wrap() {
        let v = json!({"generation_metrics":{"model":{"provider":"f","model":"x"},"live_tps":42.5,"ttft_ms_sum":3100,"ttft_samples":2}});
        let mut m = Model {
            provider: "f".into(),
            name: "x".into(),
        };
        let active = Rates::read(&v, Some(&m), true);
        assert_eq!((active.live, active.ttft), (Some(42.5), Some(1550.)));
        assert_eq!(Rates::read(&v, Some(&m), false).live, None);
        m.name = "other".into();
        assert_eq!(Rates::read(&v, Some(&m), true).ttft, None);
        assert_eq!(duration(6500.), "6,5\u{a0}с");
        assert_eq!(duration(530.), "530\u{a0}мс");
    }
}
