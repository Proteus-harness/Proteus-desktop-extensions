//! Numeric session telemetry. Never keep a transcript or a usage ledger here.
use crate::{Model, Value, ValueExt, decimal};

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Rates {
    pub live: Option<f64>,
    pub ttft: Option<f64>,
    pub average: Option<f64>,
}

fn matches(model: &Value, selected: Option<&Model>) -> bool {
    selected.is_none_or(|m| model.str("provider") == m.provider && model.str("model") == m.name)
}

impl Rates {
    pub fn read(state: &Value, selected: Option<&Model>, running: bool) -> Self {
        let metrics = state.at("generation_metrics");
        if !matches(metrics.at("model"), selected) {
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

/// None retries on the next popup; Some(None) caches a valid, empty result.
/// Fold the ledger one row at a time, without a second full copy as a JSON tree.
pub(super) fn mean(text: &str, selected: Option<&Model>) -> Option<Option<f64>> {
    use serde::Deserializer;
    let mut decoder = serde_json::Deserializer::from_str(text);
    match decoder.deserialize_map(Mean(selected)) {
        Ok(rate) => decoder.end().is_ok().then_some(rate),
        // Legacy shapes (e.g. requests: null) keep Value's last-key-wins
        // semantics. Never cache a null or an invalid response.
        Err(e) if e.is_data() => {
            let snapshot = serde_json::from_str::<Value>(text).ok()?;
            if snapshot.is_null() {
                return None;
            }
            let mut total = Total::default();
            for row in snapshot.list("requests") {
                total.add(row, selected);
            }
            Some(total.rate())
        }
        Err(_) => None,
    }
}

#[derive(Clone, Copy)]
struct Mean<'a>(Option<&'a Model>);

impl<'de> serde::de::DeserializeSeed<'de> for Mean<'_> {
    type Value = Option<f64>;

    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_seq(self)
    }
}

impl<'de> serde::de::Visitor<'de> for Mean<'_> {
    type Value = Option<f64>;

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("usage snapshot or its requests array")
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut rate = None;
        while let Some(key) = map.next_key::<String>()? {
            if key == "requests" {
                rate = map.next_value_seed(self)?;
            } else {
                // IgnoredAny would also skip malformed metadata such as 1e999.
                map.next_value::<Value>()?;
            }
        }
        Ok(rate)
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut rows: A) -> Result<Self::Value, A::Error> {
        let mut total = Total::default();
        while let Some(row) = rows.next_element::<Value>()? {
            total.add(&row, self.0);
        }
        Ok(total.rate())
    }
}

/// Weight by elapsed time, not by averaging separate rates. Continue validating
/// the rest of the document even if either u64 sum overflows.
#[derive(Default)]
struct Total {
    tokens: u128,
    elapsed: u128,
}

impl Total {
    fn add(&mut self, request: &Value, selected: Option<&Model>) {
        if request.str("origin") != "direct"
            || request.str("status") != "completed"
            || !matches(request.at("model"), selected)
        {
            return;
        }
        let Some(output) = request.at("usage").at("output_tokens").as_u64() else {
            return;
        };
        let Some(duration) = request
            .i64("finished_at_ms")
            .zip(request.i64("started_at_ms"))
            .and_then(|(end, start)| end.checked_sub(start))
            .filter(|ms| *ms > 0)
        else {
            return;
        };
        self.tokens += u128::from(output);
        self.elapsed += duration as u128;
    }

    fn rate(self) -> Option<f64> {
        let tokens = u64::try_from(self.tokens).ok()?;
        let elapsed = u64::try_from(self.elapsed).ok()?;
        (elapsed > 0).then(|| tokens as f64 * 1000. / elapsed as f64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proteus_extension::json;

    #[test]
    fn session_mean_weights_only_measured_calls_for_the_matching_model() {
        let request = |ms, output| json!({"model":{"provider":"f","model":"x"},"status":"completed","origin":"direct","started_at_ms":0,"finished_at_ms":ms,"usage":{"output_tokens":output}});
        let mut other = request(10, 500);
        other["model"]["model"] = json!("y");
        let mut aux = request(10, 900);
        aux["origin"] = json!("auxiliary");
        let mut failed = request(500, 900);
        failed["status"] = json!("error");
        let mut missing = request(100, 12);
        missing["usage"] = Value::Null;
        let v = json!({"requests":[request(1000,5),request(3000,95),other,aux,failed,missing,request(0,30)]});
        let m = Model {
            provider: "f".into(),
            name: "x".into(),
        };
        assert_eq!(mean(&v.to_string(), Some(&m)), Some(Some(25.)));
        assert_eq!(mean(r#"{"requests":[]}"#, None), Some(None));
        assert_eq!(
            mean(&json!({"requests":[request(50,0)]}).to_string(), None),
            Some(Some(0.))
        );
    }

    #[test]
    fn cache_distinguishes_empty_overflow_and_invalid_responses() {
        let row = r#"{"origin":"direct","status":"completed","started_at_ms":0,"finished_at_ms":1000,"usage":{"output_tokens":1}}"#;
        let max = row.replace("tokens\":1", "tokens\":18446744073709551615");
        assert_eq!(
            mean(&format!(r#"{{"requests":[{max},{row}]}}"#), None),
            Some(None)
        );
        assert_eq!(
            mean(
                &format!(r#"{{"requests":[{max},{row}],"requests":[{row}]}}"#),
                None
            ),
            Some(Some(1.))
        );
        assert_eq!(mean(r#"{"requests":null}"#, None), Some(None));
        for text in [
            "null",
            r#"{"requests":[],"x":1e999}"#,
            r#"{"requests":[]}[]"#,
            r#"{"requests":[{"x":"\ud800"}]}"#,
        ] {
            assert_eq!(mean(text, None), None);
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
