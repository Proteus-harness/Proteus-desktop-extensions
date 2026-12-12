use proteus_extension::{Value, ValueExt};

const RATES: [(&str, [f64; 4]); 5] = [
    ("gpt-6-astra", [10., 1., 12.5, 50.]),
    ("gpt-5.6-sol", [4., 0.4, 5., 20.]),
    ("gpt-5.6", [4., 0.4, 5., 20.]),
    ("gpt-5.6-terra", [2., 0.2, 2.5, 12.]),
    ("gpt-5.6-luna", [0.2, 0.02, 0.25, 1.2]),
];
#[derive(Default)]
pub struct Totals {
    pub input: Option<i64>,
    pub output: Option<i64>,
    cache_input: u128,
    cache_hits: u128,
    /// None until a request can be priced; a known zero is still shown.
    pub cost: Option<f64>,
}

impl Totals {
    /// Authored example for the read-only preview, not a provider response.
    pub(super) fn example() -> Self {
        let (input, output, cached) = (5_500, 270, 3_600);
        Self {
            input: Some(input),
            output: Some(output),
            cache_input: input as u128,
            cache_hits: cached as u128,
            cost: price("gpt-6-astra", input, output, cached, || 0),
        }
    }

    /// Numeric percentage only; each surface chooses its own unit spacing.
    pub fn cache_hit_percent(&self) -> Option<impl std::fmt::Display + use<>> {
        if self.cache_input == 0 {
            return None;
        }
        let tenths = (self.cache_hits * 1000 + self.cache_input / 2) / self.cache_input;
        let partial = self.cache_hits > 0 && self.cache_hits < self.cache_input;
        Some(std::fmt::from_fn(move |f| match (tenths, partial) {
            (0, true) => f.write_str("<0,1"),
            (1000, true) => f.write_str(">99,9"),
            (n, _) if n % 10 == 0 => write!(f, "{}", n / 10),
            (n, _) => write!(f, "{},{}", n / 10, n % 10),
        }))
    }
}

fn add_count(total: &mut Option<i64>, count: Option<i64>) {
    if let Some(count) = count {
        *total = Some(total.unwrap_or(0).saturating_add(count));
    }
}

pub fn summarize(requests: &[Value]) -> Totals {
    let mut total = Totals::default();
    for request in requests {
        accumulate(&mut total, request.at("model"), request.at("usage"));
    }
    total
}

fn accumulate(total: &mut Totals, model: &Value, usage: &Value) {
    let count = |field| usage.i64(field).filter(|count| *count >= 0);
    let (input, output) = (count("input_tokens"), count("output_tokens"));
    add_count(&mut total.input, input);
    add_count(&mut total.output, output);
    // Totals above stand on their own; both cache share and pricing need valid input.
    let Some(input) = input else { return };
    let raw_cached = count("cached_input_tokens");
    if let Some(cached) = raw_cached {
        if cached > input {
            return;
        }
        total.cache_input += input as u128;
        total.cache_hits += cached as u128;
    }
    if let Some(output) = output {
        if let Some(cost) = price(
            model.str("model"),
            input,
            output,
            raw_cached.unwrap_or(0),
            || count("cache_creation_input_tokens").unwrap_or(0),
        ) {
            *total.cost.get_or_insert(0.) += cost;
        }
    }
}

// Only model and usage need owned Values for the reducer.
#[cfg(test)]
#[derive(Default)]
struct Request {
    model: Value,
    usage: Value,
}

#[cfg(test)]
impl<'de> serde::Deserialize<'de> for Request {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        use serde::de::{Deserializer, MapAccess, SeqAccess, Visitor};

        #[derive(serde::Deserialize)]
        #[serde(field_identifier, rename_all = "snake_case")]
        enum Field {
            Model,
            Usage,
            #[serde(other)]
            Other,
        }

        // Only the outer object can write to the request. Walk every other
        // field without owning its strings or building nested Value trees.
        // IgnoredAny would skip validation of e.g. 1e999 or lone surrogates.
        struct Row<'a>(Option<&'a mut Request>);

        impl<'de> serde::de::DeserializeSeed<'de> for Row<'_> {
            type Value = ();

            fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
                d.deserialize_any(self)
            }
        }

        impl<'de> Visitor<'de> for Row<'_> {
            type Value = ();

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a usage request")
            }

            fn visit_map<A: MapAccess<'de>>(mut self, mut map: A) -> Result<(), A::Error> {
                while let Some(key) = map.next_key::<Field>()? {
                    match (self.0.as_deref_mut(), key) {
                        (Some(row), Field::Model) => row.model = map.next_value()?,
                        (Some(row), Field::Usage) => row.usage = map.next_value()?,
                        _ => map.next_value_seed(Row(None))?,
                    }
                }
                Ok(())
            }

            // Legacy non-objects contribute nothing. Consume them here rather
            // than forcing a full-history fallback for a single unusual row.
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
                while seq.next_element_seed(Row(None))?.is_some() {}
                Ok(())
            }
            fn visit_unit<E>(self) -> Result<(), E> {
                Ok(())
            }
            fn visit_bool<E>(self, _: bool) -> Result<(), E> {
                Ok(())
            }
            fn visit_i64<E>(self, _: i64) -> Result<(), E> {
                Ok(())
            }
            fn visit_u64<E>(self, _: u64) -> Result<(), E> {
                Ok(())
            }
            fn visit_f64<E>(self, _: f64) -> Result<(), E> {
                Ok(())
            }
            fn visit_str<E>(self, _: &str) -> Result<(), E> {
                Ok(())
            }
        }
        let mut row = Request::default();
        d.deserialize_any(Row(Some(&mut row)))?;
        Ok(row)
    }
}

// Do not build a JSON tree for the whole usage history on every visible poll.
// A provider row retains the same Value semantics as the original reducer.
#[cfg(test)]
pub fn decode_snapshot(text: &str) -> serde_json::Result<Option<Totals>> {
    use serde::{
        Deserialize, Deserializer,
        de::{SeqAccess, Visitor},
    };

    #[derive(Deserialize)]
    struct Snapshot {
        #[serde(default, deserialize_with = "rows")]
        requests: Totals,
        // Read top-level metadata with the same strict JSON number/string
        // rules as ordinary Value; the requests array is not part of this map.
        #[serde(flatten)]
        _metadata: std::collections::BTreeMap<String, Value>,
    }

    fn rows<'de, D: Deserializer<'de>>(d: D) -> Result<Totals, D::Error> {
        struct Rows;
        impl<'de> Visitor<'de> for Rows {
            type Value = Totals;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an array of usage requests")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut rows: A) -> Result<Totals, A::Error> {
                let mut totals = Totals::default();
                while let Some(row) = rows.next_element::<Request>()? {
                    accumulate(&mut totals, &row.model, &row.usage);
                }
                Ok(totals)
            }
        }
        d.deserialize_seq(Rows)
    }

    match serde_json::from_str::<Option<Snapshot>>(text) {
        Ok(snapshot) => Ok(snapshot.map(|s| s.requests)),
        // Preserve the permissive existing policy for legacy non-array shapes,
        // duplicate request fields (last wins), and the parser's JSON errors.
        Err(_) => serde_json::from_str::<Value>(text)
            .map(|s| (!s.is_null()).then(|| summarize(s.list("requests")))),
    }
}

fn price(
    model: &str,
    input: i64,
    output: i64,
    cached: i64,
    written: impl FnOnce() -> i64,
) -> Option<f64> {
    let (_, rate) = RATES.iter().find(|(name, _)| *name == model)?;
    // This field is only used for pricing. Unknown models still contribute
    // displayed token totals without examining their cache-write counter.
    let written = written();
    let fresh = input.checked_sub(cached)?.checked_sub(written)?;
    if fresh < 0 {
        return None;
    }
    let (input_factor, output_factor) = if input > 272_000 { (2., 1.5) } else { (1., 1.) };
    let input = (fresh as f64 * rate[0] + cached as f64 * rate[1] + written as f64 * rate[2])
        * input_factor
        / 1e6;
    let output = output as f64 * rate[3] * output_factor / 1e6;
    Some(input + output)
}

pub fn money(value: f64) -> String {
    let mut text = format!("${value:.6}");
    let point = text.find('.').unwrap_or(text.len());
    while text.ends_with('0') && text.len() > point + 3 {
        text.pop();
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use proteus_extension::json;

    #[test]
    fn projected_rows_validate_discarded_fields_and_use_last_matching_key() {
        let text = r#"{"requests":[null,42,-5,0.1,false,"old",[],
            [{"usage":{"input_tokens":99}}],
            {"usage":{"input_tokens":10},"model":null,"extra":{"usage":{}},
             "us\u0061ge":{"input_tokens":5,"output_tokens":0},
             "model":{"model":"gpt-6-astra"},
             "metadata":{"usage":{"input_tokens":99},"x":[{"model":null}]}}]}"#;
        let totals = decode_snapshot(text).unwrap().unwrap();
        assert_eq!((totals.input, totals.output), (Some(5), Some(0)));
        assert_eq!(totals.cost.map(money).as_deref(), Some("$0.00005"));
        for invalid in [
            r#"{"requests":[{"other":1e999}]}"#,
            r#"{"requests":[{"other":"\ud800"}]}"#,
            r#"{"requests":[[{"other":1e999}]]}"#,
            r#"{"requests":[{"extra":[{"usage":[{"ignored":1e999}]}]}]}"#,
            r#"{"requests":[{"extra":{"model":{"\ud800":true}}}]}"#,
        ] {
            assert!(decode_snapshot(invalid).is_err());
        }
    }

    fn percent(total: &Totals) -> Option<String> {
        total.cache_hit_percent().map(|n| n.to_string())
    }

    #[test]
    fn summary_skips_missing_usage_and_unknown_cost_without_double_counting_cache() {
        let requests = json!([
            {"model":{"model":"gpt-6-astra"}, "usage":{"input_tokens":1000,"output_tokens":10,
                "cached_input_tokens":600,"cache_creation_input_tokens":200}},
            {"model":{"model":"unknown"}, "usage":{"input_tokens":40}},
            {"model":{"model":"gpt-6-astra"}, "usage":null},
            {"model":{"model":"gpt-6-astra"}, "usage":{}}
        ]);
        let total = summarize(requests.as_array().unwrap());
        assert_eq!((total.input, total.output), (Some(1040), Some(10)));
        assert_eq!(total.cost.map(money).as_deref(), Some("$0.0056"));
        assert_eq!(percent(&total).as_deref(), Some("60"));
    }

    #[test]
    fn hit_rate_is_weighted_and_only_uses_valid_reported_pairs() {
        let requests = json!([
            {"usage":{"input_tokens":1,"cached_input_tokens":1}},
            {"usage":{"input_tokens":7,"cached_input_tokens":0}},
            {"usage":{"input_tokens":500}},
            {"usage":{"output_tokens":10,"cached_input_tokens":4}},
            {"usage":{"input_tokens":1,"cached_input_tokens":2}}
        ]);
        let requests = requests.as_array().unwrap();
        let total = summarize(requests);
        assert_eq!(percent(&total).as_deref(), Some("12,5"));
        assert_eq!(percent(&summarize(&requests[1..2])).as_deref(), Some("0"));
        assert_eq!(percent(&summarize(&requests[2..])), None);
    }

    #[test]
    fn rounding_does_not_turn_a_partial_cache_hit_into_an_exact_endpoint() {
        for (rows, expected) in [
            ([(200_000, 0), (200_000, 0)], "0"),
            ([(200_000, 128), (200_000, 0)], "<0,1"),
            ([(200_000, 200), (200_000, 0)], "0,1"),
            ([(200_000, 100_000), (200_000, 100_000)], "50"),
            ([(200_000, 199_872), (200_000, 200_000)], ">99,9"),
            ([(200_000, 200_000), (200_000, 200_000)], "100"),
        ] {
            let requests = rows.map(|(input, cached)| {
                json!({"usage":{"input_tokens":input,"output_tokens":1,"cached_input_tokens":cached}})
            });
            let total = summarize(&requests);
            assert_eq!(percent(&total).as_deref(), Some(expected));
        }
        let no_input = json!({"usage":{"input_tokens":0,"cached_input_tokens":0}});
        assert_eq!(percent(&summarize(&[no_input])), None);
    }

    #[test]
    fn long_context_keeps_tariff_and_invalid_cache_has_no_price() {
        assert_eq!(
            money(price("gpt-6-astra", 300_000, 100, 0, || 0).unwrap()),
            "$6.0075"
        );
        assert_eq!(price("gpt-6-astra", 5, 1, 6, || 0), None);
        assert_eq!(price("gpt-6-astra", 5, 1, 4, || 2), None);
    }
}
