use proteus_extension::{Result, Value, ValueExt, bail};
use serde::Deserialize;

const RATES: [(&str, [f64; 4]); 5] = [
    ("gpt-6-astra", [10., 1., 12.5, 50.]),
    ("gpt-5.6-sol", [4., 0.4, 5., 20.]),
    ("gpt-5.6", [4., 0.4, 5., 20.]),
    ("gpt-5.6-terra", [2., 0.2, 2.5, 12.]),
    ("gpt-5.6-luna", [0.2, 0.02, 0.25, 1.2]),
];
pub const WINDOW: usize = 20;
pub const SPLIT: i64 = 272_000;

pub fn model_filter() -> String {
    RATES.map(|(name, _)| name).join(",")
}

// Only scalar aggregates survive each ledger read. Each reported request
// contributes one vote to the mean, irrespective of the size of its prompt.
#[derive(Default, Deserialize, PartialEq)]
pub struct Average {
    sum: f64,
    pub n: usize,
}

impl Average {
    fn add(&mut self, ratio: f64) {
        self.sum += ratio;
        self.n += 1;
    }

    fn valid(&self) -> bool {
        // Each measured request contributes one fraction in [0, 1].
        (0.0..=self.n as f64).contains(&self.sum)
    }

    pub fn percent(&self) -> String {
        if self.n == 0 {
            return "—".into();
        }
        rate(self.sum / self.n as f64)
    }
}

pub fn rate(ratio: f64) -> String {
    format!(
        "{} %",
        percent((ratio * 1000.).round() as u128, ratio > 0. && ratio < 1.)
    )
}

#[derive(Default, Deserialize, PartialEq)]
pub struct Totals {
    pub input: Option<i64>,
    pub output: Option<i64>,
    cache_input: u128,
    cache_hits: u128,
    cache_unmeasured: usize,
    pub mean: Average,
    pub recent: Average,
    pub last: Option<f64>,
    pub requests: usize,
    /// None until a request can be priced; a known zero is still shown.
    #[serde(skip)]
    pub cost: Option<EstimatedCost>,
}

#[derive(Clone, Copy, Default, PartialEq)]
pub struct EstimatedCost {
    amount: f64,
    pub requests: usize,
}

impl EstimatedCost {
    pub fn display(self) -> String {
        money(self.amount)
    }
}

impl Totals {
    /// Authored example for the read-only preview, not a provider response.
    pub(super) fn example() -> Self {
        let row = |input: i64, output: i64, cached: i64| {
            proteus_extension::json!({
                "model":{"model":"gpt-6-astra"}, "usage":{"input_tokens":input,"output_tokens":output,"cached_input_tokens":cached}
            })
        };
        summarize(&[row(2400, 180, 1200), row(3100, 90, 2400)])
    }

    pub(super) fn cache_coverage(&self) -> Option<(usize, usize)> {
        let measured = self.mean.n;
        (measured > 0 && self.cache_unmeasured > 0)
            .then_some((measured, measured + self.cache_unmeasured))
    }

    /// Numeric percentage only; each surface chooses its own unit spacing.
    pub fn cache_hit_percent(&self) -> Option<impl std::fmt::Display + use<>> {
        if self.cache_input == 0 {
            return None;
        }
        let tenths = (self.cache_hits * 1000 + self.cache_input / 2) / self.cache_input;
        let partial = self.cache_hits > 0 && self.cache_hits < self.cache_input;
        Some(percent(tenths, partial))
    }
}

fn percent(tenths: u128, partial: bool) -> impl std::fmt::Display {
    std::fmt::from_fn(move |f| match (tenths, partial) {
        (0, true) => f.write_str("<0,1"),
        (1000, true) => f.write_str(">99,9"),
        (n, _) if n % 10 == 0 => write!(f, "{}", n / 10),
        (n, _) => write!(f, "{},{}", n / 10, n % 10),
    })
}

fn add_count(total: &mut Option<i64>, count: Option<i64>) {
    if let Some(count) = count {
        *total = Some(total.unwrap_or(0).saturating_add(count));
    }
}

pub fn summarize(requests: &[Value]) -> Totals {
    let mut total = Totals {
        requests: requests.len(),
        ..Default::default()
    };
    let mut recent_tariffs = [None; 2];
    for (index, request) in requests.iter().enumerate() {
        let usage = request.at("usage");
        let count = |field| usage.i64(field).filter(|count| *count >= 0);
        let (input, output) = (count("input_tokens"), count("output_tokens"));
        add_count(&mut total.input, input);
        add_count(&mut total.output, output);
        // Totals above stand on their own; both cache share and pricing need valid input.
        let raw_cached = count("cached_input_tokens");
        // Confirmed zero input cannot affect the weighted rate. Missing
        // input or an unusable cache counter on positive input can.
        match (input, raw_cached) {
            (Some(0), _) => {}
            (Some(input), Some(cached)) if cached <= input => {}
            _ => total.cache_unmeasured += 1,
        }
        let Some(input) = input else { continue };
        if let Some(cached) = raw_cached {
            if cached > input {
                continue;
            }
            total.cache_input += input as u128;
            total.cache_hits += cached as u128;
            if input > 0 {
                let ratio = cached as f64 / input as f64;
                total.mean.add(ratio);
                if requests.len() - index <= WINDOW {
                    total.recent.add(ratio);
                }
                if index + 1 == requests.len() {
                    total.last = Some(ratio);
                }
            }
        }
        let Some(output) = output else { continue };
        // A legacy ledger can interleave the main model and a helper.
        // Reuse two borrowed lookups (including unknown models), but keep
        // pricing each row separately in the original summation order.
        let model = request.at("model").str("model");
        let rate = match recent_tariffs {
            [Some((name, rate)), _] if name == model => rate,
            [_, Some((name, rate))] if name == model => {
                recent_tariffs.swap(0, 1);
                rate
            }
            _ => {
                let rate = tariff(model);
                recent_tariffs = [Some((model, rate)), recent_tariffs[0]];
                rate
            }
        };
        if let Some(cost) = price(
            rate,
            input,
            output,
            raw_cached.unwrap_or(0),
            || count("cache_creation_input_tokens").unwrap_or(0),
        ) {
            let estimate = total.cost.get_or_insert_with(EstimatedCost::default);
            estimate.amount += cost;
            estimate.requests += 1;
        }
    }
    total
}

fn tariff(model: &str) -> Option<&'static [f64; 4]> {
    #[cfg(test)]
    TARIFF_LOOKUPS.set(TARIFF_LOOKUPS.get() + 1);
    RATES.iter().find_map(|(name, rate)| (*name == model).then_some(rate))
}

fn price(
    rate: Option<&[f64; 4]>,
    input: i64,
    output: i64,
    cached: i64,
    written: impl FnOnce() -> i64,
) -> Option<f64> {
    let rate = rate?;
    // This field is only used for pricing. Unknown models still contribute
    // displayed token totals without examining their cache-write counter.
    let written = written();
    let fresh = input.checked_sub(cached)?.checked_sub(written)?;
    if fresh < 0 {
        return None;
    }
    Some(group_price(
        rate,
        input > SPLIT,
        fresh,
        cached,
        written,
        output,
    ))
}

fn group_price(
    rate: &[f64; 4],
    long: bool,
    fresh: i64,
    cached: i64,
    written: i64,
    output: i64,
) -> f64 {
    let (input_factor, output_factor) = if long { (2., 1.5) } else { (1., 1.) };
    let input = (fresh as f64 * rate[0] + cached as f64 * rate[1] + written as f64 * rate[2])
        * input_factor
        / 1e6;
    let output = output as f64 * rate[3] * output_factor / 1e6;
    input + output
}

#[derive(Deserialize)]
struct Group<'a> {
    model: &'a str,
    long: bool,
    requests: usize,
    fresh: i64,
    cached: i64,
    written: i64,
    output: i64,
}

// Core groups token counts, never currency. Apply the same tariff as for
// individual requests, including the per-request long-input threshold.
pub fn summary(snapshot: &Value) -> Result<Totals> {
    let mut total = Totals::deserialize(snapshot)?;
    if !total.mean.valid()
        || !total.recent.valid()
        || total.mean.n > total.requests
        || total.cache_unmeasured > total.requests - total.mean.n
        || total.recent.n > WINDOW.min(total.mean.n)
        || total.cache_hits > total.cache_input
        || total.cache_input > u64::MAX as u128
        || total.input.is_some_and(|n| n < 0)
        || total.output.is_some_and(|n| n < 0)
        || total.last.is_some_and(|n| !(0.0..=1.0).contains(&n))
    {
        bail!("invalid usage totals");
    }
    let Some(groups) = snapshot["groups"]
        .as_array()
        .filter(|v| v.len() <= RATES.len() * 2)
    else {
        bail!("invalid usage groups");
    };
    // Core emits one bucket per (model, long input). A replayed bucket
    // can pass the total request bound when other requests are unpriced.
    let mut seen = [[false; 2]; RATES.len()];
    for group in groups {
        let g = Group::deserialize(group)?;
        let Some((index, (_, rate))) = RATES
            .iter()
            .enumerate()
            .find(|(_, (name, _))| *name == g.model)
        else {
            bail!("unrequested usage model");
        };
        if std::mem::replace(&mut seen[index][usize::from(g.long)], true) {
            bail!("duplicate usage group");
        }
        let estimate = total.cost.get_or_insert_with(EstimatedCost::default);
        if g.requests == 0
            || g.requests > total.requests - estimate.requests
            || [g.fresh, g.cached, g.written, g.output]
                .iter()
                .any(|&v| v < 0)
        {
            bail!("invalid usage group");
        }
        estimate.amount += group_price(rate, g.long, g.fresh, g.cached, g.written, g.output);
        estimate.requests += g.requests;
    }
    Ok(total)
}

fn money(value: f64) -> String {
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

    fn percent(total: &Totals) -> Option<String> {
        total.cache_hit_percent().map(|n| n.to_string())
    }

    #[test]
    fn compact_summary_rejects_impossible_measured_cache_averages() {
        let baseline = json!({
            "requests":2,"input":100,"output":3,"cache_input":100,"cache_hits":75,
            "cache_unmeasured":0,"last":1,
            "mean":{"n":2,"sum":1.5},"recent":{"n":1,"sum":1},"groups":[]
        });
        let valid = summary(&baseline).unwrap();
        assert_eq!(valid.mean.percent(), "75 %");
        assert_eq!(valid.recent.percent(), "100 %");
        for (field, average) in [
            ("mean", json!({"n":2,"sum":2.5})),
            ("mean", json!({"n":2,"sum":-1})),
            ("recent", json!({"n":1,"sum":1.5})),
            ("recent", json!({"n":0,"sum":0.5})),
        ] {
            let mut snapshot = baseline.clone();
            snapshot[field] = average;
            assert!(summary(&snapshot).is_err(), "accepted inconsistent {field}: {snapshot}");
        }
    }

    #[test]
    fn compact_summary_rejects_duplicated_tariff_buckets_without_merging_long_and_short() {
        let group = |model, long, fresh| json!({
            "model":model, "long":long, "requests":1,
            "fresh":fresh, "cached":0, "written":0, "output":7
        });
        let mut snapshot = json!({
            "requests":4, "input":1_300_000, "output":28,
            "cache_input":0, "cache_hits":0, "cache_unmeasured":4, "last":null,
            "mean":{"n":0,"sum":0}, "recent":{"n":0,"sum":0}, "groups":[
                group("gpt-6-astra", false, 1000),
                group("gpt-5.6", false, 2000),
                group("gpt-6-astra", true, 300_000)
            ]
        });
        let valid = summary(&snapshot).unwrap().cost.unwrap();
        assert_eq!(valid.requests, 3);
        assert_eq!(valid.display(), "$6.019015");
        for duplicate in [
            group("gpt-6-astra", false, 1000),
            group("gpt-6-astra", true, 300_000),
        ] {
            snapshot["groups"].as_array_mut().unwrap().push(duplicate);
            assert!(summary(&snapshot).is_err(), "accepted a replayed pricing bucket");
            snapshot["groups"].as_array_mut().unwrap().pop();
        }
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
        let estimate = total.cost.unwrap();
        assert_eq!(estimate.display(), "$0.0056");
        assert_eq!((estimate.requests, total.requests), (1, 4));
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
            money(price(tariff("gpt-6-astra"), 300_000, 100, 0, || 0).unwrap()),
            "$6.0075"
        );
        assert_eq!(price(tariff("gpt-6-astra"), 5, 1, 6, || 0), None);
        assert_eq!(price(tariff("gpt-6-astra"), 5, 1, 4, || 2), None);
    }
}

#[cfg(test)]
#[test]
fn compact_totals_price_the_same_requests_as_the_full_report() {
    use proteus_extension::json;
    let rows = json!([
        {"model":{"model":"gpt-6-astra"}, "usage":{"input_tokens":272000,"output_tokens":20,"cached_input_tokens":200000,"cache_creation_input_tokens":500}},
        {"model":{"model":"gpt-6-astra"}, "usage":{"input_tokens":272001,"output_tokens":32,"cached_input_tokens":1000}},
        {"model":{"model":"gpt-6-astra"}, "usage":{"input_tokens":500,"output_tokens":40}},
        {"model":{"model":"unknown"}, "usage":{"input_tokens":1,"output_tokens":10,"cached_input_tokens":2}},
        {"model":{"model":"gpt-5.6"}, "usage":{"input_tokens":8000,"output_tokens":35,"cached_input_tokens":1234}},
        {"usage":null}
    ]);
    let reference = summarize(rows.as_array().unwrap());
    let average = json!({"n":3,"sum":200000.0/272000.0+1000.0/272001.0+1234.0/8000.0});
    let snapshot = json!({
        "requests":6,"input":552502,"output":137,"cache_input":552001,"cache_hits":202234,
        "cache_unmeasured":3,"last":null,"mean":average,"recent":average,
        "groups":[
            {"model":"gpt-6-astra","long":false,"requests":2,"fresh":72000,"cached":200000,"written":500,"output":60},
            {"model":"gpt-6-astra","long":true,"requests":1,"fresh":271001,"cached":1000,"written":0,"output":32},
            {"model":"gpt-5.6","long":false,"requests":1,"fresh":6766,"cached":1234,"written":0,"output":35}
        ]
    });
    let total = summary(&snapshot).unwrap();
    assert_eq!(super::popup(&total), super::popup(&reference));
    assert_eq!(total.cache_coverage(), reference.cache_coverage());
}

#[cfg(test)]
thread_local! {
    static TARIFF_LOOKUPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
#[test]
fn long_legacy_ledger_reuses_consecutive_tariff_lookups() {
    let mut rows = Vec::new();
    for model in ["gpt-5.6-luna", "external-unknown", "gpt-6-astra"] {
        rows.extend((0..1024).map(|_| proteus_extension::json!({"model":{"model":model},
            "usage":{"input_tokens":120,"cached_input_tokens":20,"output_tokens":10}})));
    }
    TARIFF_LOOKUPS.set(0);
    let totals = summarize(&rows);
    assert_eq!(totals.requests, rows.len());
    assert_eq!(totals.input, Some(120 * 3072));
    assert_eq!(totals.output, Some(10 * 3072));
    assert_eq!(totals.cost.unwrap().requests, 2048);
    let lookups = TARIFF_LOOKUPS.get();
    eprintln!("3072 legacy ledger rows: {lookups} tariff table scans");
    assert_eq!(lookups, 3);
}

#[cfg(test)]
#[test]
fn interleaved_legacy_model_rows_only_resolve_each_recurrent_tariff_once() {
    // A main chat and a helper can alternate entries in the same ledger.
    let (first, first_rate) = RATES[0];
    let (second, second_rate) = RATES[4];
    for model in [Some((second, &second_rate)), None] {
        let other = model.map_or("external-unknown", |(name, _)| name);
        let mut expected = 0.;
        let mut rows = Vec::new();
        for index in 0..4096 {
            let (name, rate) = if index % 2 == 0 {
                (first, Some(&first_rate))
            } else {
                (other, model.map(|(_, rate)| rate))
            };
            let input = if index % 3 == 0 { SPLIT + 29 } else { 193 };
            let output = 10 + (index % 11) as i64;
            if let Some(cost) = price(rate, input, output, 9, || 2) {
                expected += cost;
            }
            rows.push(proteus_extension::json!({"model":{"model":name},"usage":{
                "input_tokens":input,"output_tokens":output,"cached_input_tokens":9,
                "cache_creation_input_tokens":2,
            }}));
        }

        TARIFF_LOOKUPS.set(0);
        let totals = summarize(&rows);
        let cost = totals.cost.unwrap();
        assert_eq!(totals.requests, rows.len());
        assert_eq!(cost.requests, if model.is_some() { 4096 } else { 2048 });
        assert_eq!(cost.amount.to_bits(), expected.to_bits(), "price order changed");
        let lookups = TARIFF_LOOKUPS.get();
        eprintln!("4096 alternating legacy rows: {lookups} tariff scans");
        assert_eq!(lookups, 2);
    }
}
