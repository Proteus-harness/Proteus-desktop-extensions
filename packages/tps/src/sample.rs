//! Read provider usage without retaining the session's full request history.

use proteus_extension::{Value, ValueExt};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Model {
    pub provider: String,
    pub name: String,
}

impl Model {
    pub fn selected(state: &Value) -> Option<(&str, &str)> {
        let model = state.at("config").at("model");
        Some((model.opt_str("provider")?, model.opt_str("name")?))
    }

    pub fn key(&self) -> (&str, &str) {
        (&self.provider, &self.name)
    }
}

#[derive(Debug)]
pub struct Sample {
    pub model: Model,
    pub output: u64,
    pub elapsed_ms: u64,
}

impl Sample {
    pub fn rate(&self) -> f64 {
        rate(self.output.into(), self.elapsed_ms.into())
    }
}

fn rate(tokens: u128, elapsed_ms: u128) -> f64 {
    tokens as f64 * 1000. / elapsed_ms as f64
}

fn completed(request: &Value) -> bool {
    request.str("origin") == "direct" && request.str("status") == "completed"
}

pub(super) fn matches_model(row: &Value, selected: Option<&Model>) -> bool {
    selected.is_none_or(|m| {
        let model = row.at("model");
        model.str("provider") == m.provider && model.str("model") == m.name
    })
}

// The two endpoints decode timestamps differently. Once decoded, a valid
// observation always uses the same duration and unduplicated output count.
fn measure(row: &Value, start: Option<i64>, end: i64) -> Result<(u64, u64), &'static str> {
    let start = start.ok_or("Провайдер не сообщил время начала запроса.")?;
    let ms = end
        .checked_sub(start)
        .filter(|ms| *ms > 0)
        .ok_or("Длительность запроса неизвестна или некорректна.")?;
    let tokens = row
        .at("usage")
        .at("output_tokens")
        .as_u64()
        .ok_or("Провайдер не сообщил число выходных токенов.")?;
    Ok((tokens, ms as u64))
}

/// None means no usable ledger; Some(None) means a valid ledger without
/// measurable requests (including the legacy null requests field).
pub(super) fn mean(snapshot: &Value, selected: Option<&Model>) -> Option<Option<f64>> {
    let requests = match snapshot.get("requests")? {
        Value::Null => return Some(None),
        requests => requests.as_array()?,
    };
    // Each observation is bounded by u64, but a whole ledger need not be.
    // Widen the exact integer totals and round only when displaying the rate.
    let (mut tokens, mut elapsed) = (0_u128, 0_u128);
    for row in requests {
        if completed(row)
            && matches_model(row, selected)
            && let Some(end) = row.i64("finished_at_ms")
            && let Ok((output, ms)) = measure(row, row.i64("started_at_ms"), end)
        {
            tokens += u128::from(output);
            elapsed += u128::from(ms);
        }
    }
    Some((elapsed > 0).then(|| rate(tokens, elapsed)))
}

// Some JSON bridges encode integral milliseconds as decimal numbers.
// Keep native integers exact, and never truncate fractional decimal times.
fn latest_timestamp(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| {
        let number = value.as_f64()?;
        const EXACT_INTEGER_LIMIT: f64 = (1_u64 << 53) as f64;
        (number.abs() < EXACT_INTEGER_LIMIT && number.fract() == 0.).then(|| number as i64)
    })
}

/// Pick the latest *finished* ordinary request. Missing usage on that request
/// remains unknown rather than silently displaying an older successful sample.
pub fn latest(snapshot: &Value, selected: Option<&Model>) -> Result<Option<Sample>, &'static str> {
    let requests = snapshot
        .get("requests")
        .and_then(Value::as_array)
        .ok_or("Журнал скорости недоступен для этого чата.")?;
    let mut latest = None;
    for request in requests.iter().rev() {
        let Some(finished_at) = latest_timestamp(request.at("finished_at_ms")) else {
            continue;
        };
        // The last row wins an equal finish. An older or tied row cannot
        // replace a matched request, whatever its model is.
        if latest
            .as_ref()
            .is_some_and(|(_, known)| finished_at <= *known)
        {
            continue;
        }
        // Keep scanning: the ledger is not guaranteed to be in finish
        // order. But a row that cannot win needs no status/model lookup.
        #[cfg(test)]
        LATEST_STATUS_INSPECTIONS.set(LATEST_STATUS_INSPECTIONS.get() + 1);
        if completed(request) && matches_model(request, selected) {
            latest = Some((request, finished_at));
        }
    }
    let Some((request, finished_at)) = latest else {
        return Ok(None);
    };
    let (output, elapsed_ms) = measure(request, latest_timestamp(request.at("started_at_ms")), finished_at)?;
    // Borrow the SDK snapshot. Only the winner's model identity is retained.
    let model = request.at("model");
    Ok(Some(Sample {
        model: Model {
            provider: model.str("provider").to_owned(),
            name: model.str("model").to_owned(),
        },
        output,
        elapsed_ms,
    }))
}

pub fn decimal(value: f64) -> String {
    // A small positive rate or duration would otherwise read exactly like zero.
    if value > 0.0 && value < 0.05 {
        return "<0,1".into();
    }
    let mut text = format!("{value:.1}");
    if let Some(separator) = text.find('.') {
        text.replace_range(separator..separator + 1, ",");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use proteus_extension::json;

    fn request(end: i64, output: Value) -> Value {
        json!({"origin":"direct","status":"completed","started_at_ms":1000,
            "finished_at_ms":end,"model":{"provider":"fixture","model":"model"},
            "usage":{"output_tokens":output,"reasoning_output_tokens":99}})
    }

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
        assert_eq!(mean(&v, Some(&m)), Some(Some(25.)));
        assert_eq!(mean(&json!({"requests":[]}), None), Some(None));
        assert_eq!(
            mean(&json!({"requests":[request(50,0)]}), None),
            Some(Some(0.))
        );
    }

    #[test]
    fn malformed_ledgers_do_not_settle_the_average_as_empty() {
        for snapshot in [
            Value::Null,
            json!({}),
            json!({"requests":false}),
            json!({"requests":{"request":"not an array"}}),
        ] {
            assert_eq!(mean(&snapshot, None), None, "malformed ledger: {snapshot}");
        }
        assert_eq!(mean(&json!({"requests":[]}), None), Some(None));
        assert_eq!(
            mean(&json!({"requests":[request(3000, json!(60))]}), None),
            Some(Some(30.))
        );
    }

    #[test]
    fn cache_distinguishes_null_and_empty_and_accumulates_wide_counters() {
        let row = json!({"origin":"direct","status":"completed","started_at_ms":0,
            "finished_at_ms":1000,"usage":{"output_tokens":1}});
        let mut max = row.clone();
        max["usage"]["output_tokens"] = json!(u64::MAX);
        assert_eq!(
            mean(&json!({"requests":[max,row]}), None),
            Some(Some((u64::MAX as f64 + 1.) / 2.))
        );
        // Three valid signed durations can also exceed a u64 total.
        let mut long = request(i64::MAX, json!(1));
        long["started_at_ms"] = json!(0);
        assert_eq!(
            mean(&json!({"requests":[&long,&long,&long]}), None),
            Some(Some(1000. / i64::MAX as f64))
        );
        assert_eq!(mean(&json!({"requests":null}), None), Some(None));
        assert_eq!(mean(&Value::Null, None), None);
    }

    #[test]
    fn selected_model_borrows_two_typed_fields() {
        let state = json!({"config":{"model":{"provider":"","name":"fixture"}}});
        let (provider, name) = Model::selected(&state).unwrap();
        assert_eq!((provider, name), ("", "fixture"));
        let original = state["config"]["model"]["name"].as_str().unwrap();
        assert!(std::ptr::eq(name, original));
        let malformed = json!({"config":{"model":{"provider":"","name":7}}});
        assert!(Model::selected(&malformed).is_none());
    }

    #[test]
    fn rate_uses_output_once_and_latest_finish_not_array_order_or_helpers() {
        let mut helper = request(9000, json!(900));
        helper["origin"] = json!("compaction");
        let mut running = request(10000, json!(999));
        running["status"] = json!("unfinished");
        let sample = latest(
            &json!({"requests":[request(3000,json!(100)),request(2000,json!(90)),helper,running]}),
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(sample.rate(), 50.);
        assert_eq!(decimal(sample.rate()), "50,0");
        assert_eq!(sample.output, 100);
    }

    #[test]
    fn latest_does_not_skip_a_newer_integral_decimal_timestamp() {
        let old = request(2000, json!(90));
        let mut current = request(4000, json!(60));
        current["started_at_ms"] = json!(1000.0);
        current["finished_at_ms"] = json!(4000.0);
        let ledger = json!({"requests":[old.clone(),current.clone()]});
        assert_eq!(latest(&ledger, None).unwrap().unwrap().rate(), 20.);

        // Preserve strict handling of fractional times and avoid fabricating
        // integer time from decimal numbers outside the exact IEEE-754 range.
        for start in [json!(0.25), json!(-9007199254740994.0), json!(i64::MIN)] {
            current["started_at_ms"] = start;
            let ledger = json!({"requests":[old.clone(),current.clone()]});
            assert!(latest(&ledger, None).is_err());
        }
    }

    #[test]
    fn unavailable_latest_sample_does_not_fall_back_to_old_speed() {
        for output in [Value::Null, json!(-1), json!(1.5)] {
            assert!(
                latest(
                    &json!({"requests":[request(2000,json!(100)),request(4000,output)]}),
                    None
                )
                .is_err()
            );
        }
        for end in [1000, 500] {
            assert!(latest(&json!({"requests":[request(end,json!(100))]}), None).is_err());
        }
        assert_eq!(
            latest(&json!({"requests":[request(2000,json!(0))]}), None)
                .unwrap()
                .unwrap()
                .rate(),
            0.
        );
        assert!(latest(&Value::Null, None).is_err());

        // The mean accepts fractional times; latest must not reuse the older row.
        let mut row = request(3000, json!(30));
        row["started_at_ms"] = json!(1000.5);
        let v = json!({"requests":[request(2000, json!(60)), row]});
        assert_eq!(mean(&v, None), Some(Some(30.)));
        assert!(latest(&v, None).is_err());
    }

    #[test]
    fn selected_model_does_not_show_previous_models_rate() {
        let selected = Model {
            provider: "fixture".into(),
            name: "new-model".into(),
        };
        assert!(
            latest(
                &json!({"requests":[request(2000,json!(90))]}),
                Some(&selected)
            )
            .unwrap()
            .is_none()
        );
    }

    #[test]
    fn equal_finish_keeps_the_last_eligible_request_of_the_selected_model() {
        let selected = Model {
            provider: "fixture".into(),
            name: "model".into(),
        };
        let mut other_name = request(4000, json!(400));
        other_name["model"]["model"] = json!("other");
        let mut other_provider = request(5000, json!(500));
        other_provider["model"]["provider"] = json!("other");
        let mut unfinished = request(6000, json!(600));
        unfinished["finished_at_ms"] = json!(null);
        let snapshot = json!({"requests":[request(3000,json!(50)), other_name,
            request(3000,json!(120)), other_provider, unfinished, request(2500,json!(25))]});
        let sample = latest(&snapshot, Some(&selected)).unwrap().unwrap();
        assert_eq!((sample.output, sample.elapsed_ms), (120, 2000));
        assert_eq!(sample.model, selected);
        let unfiltered = latest(&snapshot, None).unwrap().unwrap();
        assert_eq!((unfiltered.output, unfiltered.elapsed_ms), (500, 4000));
    }

    #[test]
    fn selected_finish_preserves_error_priority_and_checked_duration() {
        let first = request(i64::MAX, json!(30));
        let mut last = request(i64::MAX, Value::Null);
        last["started_at_ms"] = Value::Null;
        assert_eq!(
            latest(&json!({"requests":[&first, &last]}), None).unwrap_err(),
            "Провайдер не сообщил время начала запроса."
        );
        last["started_at_ms"] = json!(i64::MIN);
        assert_eq!(
            latest(&json!({"requests":[&first, &last]}), None).unwrap_err(),
            "Длительность запроса неизвестна или некорректна."
        );
        last["started_at_ms"] = json!(i64::MAX - 1000);
        assert_eq!(
            latest(&json!({"requests":[&first, &last]}), None).unwrap_err(),
            "Провайдер не сообщил число выходных токенов."
        );
    }

    #[test]
    fn positive_measurements_below_display_precision_stay_distinct_from_zero() {
        assert_eq!(decimal(0.0), "0,0");
        assert_eq!(decimal(1.0 / 30.0), "<0,1"); // One token over 30 seconds.
        assert_eq!(decimal(37.0 / 1000.0), "<0,1"); // A 37 ms request, in seconds.
        assert_eq!(decimal(0.05), "0,1");
        assert_eq!(decimal(12.5), "12,5");
    }
}

#[cfg(test)]
thread_local! {
    static LATEST_STATUS_INSPECTIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
#[test]
fn latest_speed_avoids_status_checks_on_older_ledger_rows() {
    let mut rows = (1..=4096).map(|i| proteus_extension::json!({
        "origin":"direct","status":"completed","started_at_ms":0,"finished_at_ms":i,
        "model":{"provider":"fixture","model":"model"},"usage":{"output_tokens":i}
    })).collect::<Vec<_>>();
    let mut auxiliary = rows[1].clone();
    auxiliary["finished_at_ms"] = proteus_extension::json!(8000);
    auxiliary["origin"] = proteus_extension::json!("auxiliary");
    rows.insert(0, auxiliary);
    LATEST_STATUS_INSPECTIONS.set(0);
    let sample = latest(&proteus_extension::json!({"requests":rows}), None).unwrap().unwrap();
    assert_eq!((sample.output, sample.elapsed_ms), (4096, 4096));
    let checks = LATEST_STATUS_INSPECTIONS.get();
    eprintln!("4097 latency-ledger rows: {checks} origin/status inspections");
    assert_eq!(checks, 2);
}
