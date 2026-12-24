//! Numeric session telemetry. Never keep a transcript or a usage ledger here.
use crate::{Model, Precision, Value, ValueExt, decimal, sample};

fn fields_except_eq(old: &Value, new: &Value, omitted: &[&str]) -> bool {
    let (Some(old), Some(new)) = (old.as_object(), new.as_object()) else {
        return false;
    };
    let fields = |map: &proteus_extension::Map<String, Value>| {
        map.len() - omitted.iter().filter(|key| map.contains_key(**key)).count()
    };
    fields(old) == fields(new)
        && old
            .iter()
            .filter(|(key, _)| !omitted.contains(&key.as_str()))
            .all(|(key, value)| new.get(key) == Some(value))
}

fn valid_live(metrics: &Value) -> Option<f64> {
    metrics.f64("live_tps").filter(|v| v.is_finite() && *v > 0.)
}

pub(super) fn same_visible_rates(old: &Value, new: &Value) -> bool {
    if old == new {
        return true;
    }
    let key = "generation_metrics";
    let (old_metrics, new_metrics) = (old.at(key), new.at(key));
    if !fields_except_eq(old, new, &[key])
        || !fields_except_eq(old_metrics, new_metrics, &["live_tps", "ttft_ms_sum", "ttft_samples"])
        || !same_ttft(old_metrics, new_metrics)
    {
        return false;
    }
    let (old, new) = (valid_live(old_metrics), valid_live(new_metrics));
    old == new
        || old
            .zip(new)
            .is_some_and(|(old, new)| same_positive_bins(old, new))
}

fn same_positive_bins(old: f64, new: f64) -> bool {
    // Both live rates are positive and finite. Match the display's whole
    // number and '<1' marker before considering decimal formatting.
    if old.round() != new.round() {
        return false;
    }
    if old < 0.05 || new < 0.05 {
        return old < 0.05 && new < 0.05;
    }

    // Use the same decimal formatter as the visible text, without building
    // the unit/prefix strings or replacing the dot. Multiplying by ten
    // would not preserve rounding at floating-point decimal boundaries.
    let (mut left, mut right) = ([0; 32], [0; 32]);
    match (
        decimal_bytes(old, &mut left),
        decimal_bytes(new, &mut right),
    ) {
        (Some(left), Some(right)) => left == right,
        // Fixed decimal text for unusually large finite inputs can exceed
        // the fast-path buffer. Preserve the existing display comparison.
        _ => Precision::Decimal.speed("", Some(old)) == Precision::Decimal.speed("", Some(new)),
    }
}

fn decimal_bytes(rate: f64, bytes: &mut [u8]) -> Option<&[u8]> {
    use std::io::{Cursor, Write as _};
    let mut out = Cursor::new(&mut *bytes);
    write!(out, "{rate:.1}").ok()?;
    let end = out.position() as usize;
    Some(&bytes[..end])
}

fn mean_ttft(metrics: &Value) -> Option<f64> {
    metrics.at("ttft_ms_sum").as_u64()
        .zip(metrics.at("ttft_samples").as_u64())
        .filter(|(_, count)| *count > 0)
        .map(|(sum, count)| sum as f64 / count as f64)
}

fn same_ttft(old: &Value, new: &Value) -> bool {
    if old.at("ttft_ms_sum") == new.at("ttft_ms_sum")
        && old.at("ttft_samples") == new.at("ttft_samples")
    {
        return true;
    }
    let (old, new) = (mean_ttft(old), mean_ttft(new));
    if old == new {
        return true;
    }
    let (Some(old), Some(new)) = (old, new) else { return false };
    if old < 1000. && new < 1000. {
        // Fixed precision formatting rounds halfway values to even.
        return old.round_ties_even() == new.round_ties_even();
    }
    if old < 1000. || new < 1000. {
        return false; // The visible unit changes.
    }
    let (mut left, mut right) = ([0; 32], [0; 32]);
    match (decimal_bytes(old / 1000., &mut left), decimal_bytes(new / 1000., &mut right)) {
        (Some(left), Some(right)) => left == right,
        _ => duration(old) == duration(new),
    }
}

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
        let live = running.then(|| valid_live(metrics)).flatten();
        Self {
            live,
            ttft: mean_ttft(metrics),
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
    fn positive_live_bins_match_both_visible_labels_at_rounding_edges() {
        let mut values = vec![f64::MIN_POSITIVE, 1e40, f64::MAX];
        for center in [
            0.05_f64,
            0.15,
            0.45,
            0.5,
            1.15,
            1.5,
            42.55,
            1024.05,
            1e40,
            f64::MAX,
        ] {
            values.extend([center.next_down(), center]);
            if center < f64::MAX {
                values.push(center.next_up());
            }
        }
        for &old in &values {
            for &new in &values {
                let expected = [Precision::Whole, Precision::Decimal]
                    .into_iter()
                    .all(|p| p.speed("", Some(old)) == p.speed("", Some(new)));
                assert_eq!(same_positive_bins(old, new), expected, "{old} vs {new}");
            }
        }
    }

    #[test]
    fn changes_in_ttft_accumulators_redraw_only_at_a_visible_label_boundary() {
        let state = |sum: Option<u64>, samples: Option<u64>| json!({"generation_metrics": {
            "model":{"model":"m","provider":"p"},"live_tps":42.,
            "ttft_ms_sum":sum,"ttft_samples":samples
        }});
        for (sum, count, next_sum, next_count) in [
            (Some(601), Some(1), Some(601_100), Some(1000)),
            (Some(2050), Some(2), Some(2040), Some(2)),
            (Some(2), Some(0), None, Some(2)),
        ] {
            let old = state(sum, count);
            let new = state(next_sum, next_count);
            let old_label = Rates::read(&old, None, true).ttft.map(duration);
            let new_label = Rates::read(&new, None, true).ttft.map(duration);
            assert_eq!(old_label, new_label);
            assert!(same_visible_rates(&old, &new), "equal TTFT label republished");
        }
        for (old, new) in [
            (state(Some(999), Some(1)), state(Some(1000), Some(1))),
            (state(Some(1200), Some(2)), state(Some(1202), Some(2))),
            (state(Some(1000), Some(0)), state(Some(1000), Some(1))),
            (state(Some(1020), Some(1)), state(Some(1120), Some(1))),
        ] {
            assert_ne!(
                Rates::read(&old, None, true).ttft.map(duration),
                Rates::read(&new, None, true).ttft.map(duration)
            );
            assert!(!same_visible_rates(&old, &new));
        }
    }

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

#[cfg(test)]
mod allocation_tests {
    use super::*;
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    thread_local! {
        static ALLOCS: Cell<Option<usize>> = const { Cell::new(None) };
    }

    struct Counted;

    fn count() {
        let _ = ALLOCS.try_with(|value| {
            if let Some(previous) = value.get() {
                value.set(Some(previous + 1));
            }
        });
    }

    // Delegate all layouts and ownership to the system allocator.
    unsafe impl GlobalAlloc for Counted {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            count();
            unsafe { System.alloc(layout) }
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            unsafe { System.dealloc(ptr, layout) }
        }

        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
            count();
            unsafe { System.realloc(ptr, layout, size) }
        }
    }

    #[global_allocator]
    static ALLOCATOR: Counted = Counted;

    #[test]
    fn live_tick_comparison_formats_no_temporary_heap_strings() {
        let state = |speed| {
            proteus_extension::json!({"generation_metrics":{
                "model":{"provider":"provider","model":"m"},"live_tps":speed,
                "ttft_ms_sum":1200,"ttft_samples":2
            }})
        };
        let old = state(42.501);
        let updated = state(42.509);
        ALLOCS.set(Some(0));
        let mut equivalent = true;
        for _ in 0..128 {
            equivalent &= std::hint::black_box(same_visible_rates(&old, &updated));
        }
        let allocations = ALLOCS.replace(None).unwrap();
        assert!(equivalent);
        eprintln!("128 equivalent live tick comparisons allocated {allocations} times");
        assert_eq!(allocations, 0);
    }
}
