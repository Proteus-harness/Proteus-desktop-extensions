//! Usage calculations moved out of the client; the pinned tariff table is kept.

use std::borrow::Cow;
use std::cmp::{Ordering, Reverse};

use indexmap::{IndexMap, IndexSet};
use proteus_extension::{Result, Value, ValueExt, bail};

pub use proteus_extension::exact;

const RATES: [(&str, [f64; 4]); 5] = [
    ("gpt-6-astra", [10., 1., 12.5, 50.]),
    ("gpt-5.6-sol", [4., 0.4, 5., 20.]),
    ("gpt-5.6", [4., 0.4, 5., 20.]),
    ("gpt-5.6-terra", [2., 0.2, 2.5, 12.]),
    ("gpt-5.6-luna", [0.2, 0.02, 0.25, 1.2]),
];
pub const PRICE_DATE: &str = "2026-09-10";
pub const PRICE_SOURCE: &str = "https://developers.openai.com/api/docs/pricing";

/// Label and tone of a request status.
pub fn status(status: &str) -> Option<(&'static str, &'static str)> {
    Some(match status {
        "completed" => ("Готово", "success"),
        "error" => ("Ошибка", "danger"),
        "canceled" => ("Отменён", "danger"),
        "timeout" => ("Таймаут", "danger"),
        "unfinished" => ("Нет результата", "warning"),
        _ => return None,
    })
}

pub fn finish(reason: &str) -> Option<&'static str> {
    Some(match reason {
        "Stop" => "Остановка (Stop)",
        "ToolCalls" => "Вызов инструментов (ToolCalls)",
        "Length" => "Лимит длины (Length)",
        "ContentFilter" => "Фильтр контента (ContentFilter)",
        "Error" => "Ошибка (Error)",
        "Unknown" => "Неизвестно (Unknown)",
        _ => return None,
    })
}

/// Price in USD of a request's input and output; `long` marks the long-context tariff.
pub struct Price {
    pub input: f64,
    pub output: f64,
    pub long: bool,
}

/// The price, or the reason the request is not priced.
pub fn price(request: &Value) -> std::result::Result<Price, &'static str> {
    let usage = request.at("usage");
    if usage.is_null() {
        return Err("Нет данных о токенах");
    }
    let rate = tariff(request.at("model").str("model"))?;
    price_tokens(
        rate,
        usage.i64("input_tokens").unwrap_or(0),
        usage.i64("output_tokens").unwrap_or(0),
        usage.i64("cached_input_tokens").unwrap_or(0),
        usage.i64("cache_creation_input_tokens").unwrap_or(0),
    )
}

fn tariff(model: &str) -> std::result::Result<&'static [f64; 4], &'static str> {
    RATES
        .iter()
        .find_map(|(name, rate)| (*name == model).then_some(rate))
        .ok_or("Тариф не задан")
}

fn price_tokens(
    rate: &[f64; 4],
    input: i64,
    output: i64,
    cached: i64,
    written: i64,
) -> std::result::Result<Price, &'static str> {
    if cached + written > input {
        return Err("Некорректная разбивка токенов");
    }
    let fresh = input - cached - written;
    let long = input > 272000;
    let (input_factor, output_factor) = if long { (2., 1.5) } else { (1., 1.) };
    let input = (fresh as f64 * rate[0] + cached as f64 * rate[1] + written as f64 * rate[2])
        * input_factor
        / 1e6;
    let output = output as f64 * rate[3] * output_factor / 1e6;
    Ok(Price {
        input,
        output,
        long,
    })
}

pub fn cost(request: &Value) -> Option<f64> {
    price(request).ok().map(|price| price.input + price.output)
}

/// US dollars with two to six fraction digits.
pub fn money(value: f64) -> String {
    let mut text = format!("{value:.6}");
    let point = text.find('.').unwrap_or(text.len());
    while text.ends_with('0') && text.len() > point + 3 {
        text.pop();
    }
    format!("${text}")
}

fn model_parts(request: &Value) -> (&str, &str) {
    let model = request.at("model");
    (model.str("provider"), model.str("model"))
}

fn model_key(parts: (&str, &str)) -> String {
    let mut key = String::with_capacity(parts.0.len() + 1 + parts.1.len());
    write_model_key(&mut key, parts);
    key
}

fn write_model_key(key: &mut String, (provider, name): (&str, &str)) {
    key.clear();
    key.reserve(provider.len() + 1 + name.len());
    key.push_str(provider);
    key.push('/');
    key.push_str(name);
}

/// Compare the display key exactly, including aliases that contain slashes.
fn same_model_key(key: &str, (provider, name): (&str, &str)) -> bool {
    key.strip_prefix(provider)
        .and_then(|rest| rest.strip_prefix('/'))
        == Some(name)
}

/// Both pickers describe the unfiltered requests in first-seen order.
pub fn picker_options(requests: &[Value]) -> (IndexSet<&str>, Vec<String>) {
    let mut turns = IndexSet::new();
    let mut models: Vec<String> = Vec::new();
    let mut previous = None;
    for request in requests {
        let id = request.str("turn_id");
        if !id.is_empty() {
            turns.insert(id);
        }
        let parts = model_parts(request);
        // Stable model runs need no new lookup. Different pairs can still be
        // aliases of the same display key and follow the ordinary comparison.
        if previous.replace(parts) == Some(parts) {
            continue;
        }
        if !models.iter().any(|key| same_model_key(key, parts)) {
            models.push(model_key(parts));
        }
    }
    (turns, models)
}

pub fn duration(request: &Value) -> i64 {
    let start = request.i64("started_at_ms").unwrap_or(0);
    request
        .i64("finished_at_ms")
        .map(|end| (end - start).max(0))
        .unwrap_or(0)
}

pub fn seconds(request: &Value) -> String {
    if request.at("finished_at_ms").is_null() {
        return "—".to_owned();
    }
    let mut text = format!("{:.1} с", duration(request) as f64 / 1000.);
    if let Some(point) = text.find('.') {
        text.replace_range(point..point + 1, ",");
    }
    text
}

/// Input plus output tokens; `None` when the provider reported nothing.
pub fn used(request: &Value) -> Option<i64> {
    let usage = request.at("usage");
    let reported = usage.as_object().is_some_and(|usage| !usage.is_empty());
    reported
        .then(|| usage.i64("input_tokens").unwrap_or(0) + usage.i64("output_tokens").unwrap_or(0))
}

/// Keep the original order and representation of a complete chat. Only an
/// explicitly selected turn or model needs its own list of references.
pub enum RequestScope<'a> {
    All(&'a [Value]),
    Subset(Vec<&'a Value>),
}

impl<'a> RequestScope<'a> {
    pub fn len(&self) -> usize {
        self.rows().len()
    }

    fn rows(&self) -> RequestRows<'_, 'a> {
        match self {
            Self::All(rows) => RequestRows::All(rows),
            Self::Subset(rows) => RequestRows::Subset(rows),
        }
    }
}

pub fn scoped<'a>(snapshot: &'a Value, period: &str, model: Option<&str>) -> RequestScope<'a> {
    let requests = snapshot.list("requests");
    if period == "all" && model.is_none() {
        return RequestScope::All(requests);
    }
    let turn = match period {
        "all" => None,
        "latest" => match snapshot.opt_str("latest_turn_id") {
            Some(id) if !id.is_empty() => Some(id),
            _ => return RequestScope::Subset(Vec::new()),
        },
        turn => Some(turn),
    };
    RequestScope::Subset(
        requests
            .iter()
            .filter(|request| turn.is_none_or(|id| request.opt_str("turn_id") == Some(id)))
            .filter(|request| model.is_none_or(|model| same_model_key(model, model_parts(request))))
            .collect(),
    )
}

#[derive(Clone, Copy)]
enum RequestRows<'s, 'a> {
    All(&'a [Value]),
    Subset(&'s [&'a Value]),
}

impl<'s, 'a> RequestRows<'s, 'a> {
    fn len(self) -> usize {
        match self {
            Self::All(rows) => rows.len(),
            Self::Subset(rows) => rows.len(),
        }
    }

    fn iter(self) -> impl Iterator<Item = &'a Value> + use<'s, 'a> {
        let (all, subset) = match self {
            Self::All(rows) => (rows, &[][..]),
            Self::Subset(rows) => (&[][..], rows),
        };
        all.iter().chain(subset.iter().copied())
    }

    fn at(self, index: usize) -> &'a Value {
        match self {
            Self::All(rows) => &rows[index],
            Self::Subset(rows) => rows[index],
        }
    }

    fn page(self, start: usize, end: usize) -> Cow<'s, [&'a Value]> {
        match self {
            Self::All(rows) => Cow::Owned(rows[start..end].iter().collect()),
            Self::Subset(rows) => Cow::Borrowed(&rows[start..end]),
        }
    }
}

/// Every whitespace-separated word occurs in the ids or the model.
fn matches(request: &Value, mut terms: std::str::SplitWhitespace<'_>) -> bool {
    let model = request.at("model");
    let fields = [
        request.str("exchange_id"),
        request.str("turn_id"),
        model.str("provider"),
        model.str("model"),
    ];
    if fields.iter().all(|field| {
        field
            .bytes()
            .all(|byte| byte.is_ascii() && !byte.is_ascii_uppercase())
    }) {
        // Search terms are split on whitespace and cannot span a joining space.
        // Already-lowercase ASCII fields need neither a join nor Unicode casing.
        return terms.all(|term| fields.iter().any(|field| field.contains(term)));
    }
    let haystack = fields.join(" ").to_lowercase();
    terms.all(|term| haystack.contains(term))
}

pub struct RequestPage<'s, 'a> {
    pub rows: Cow<'s, [&'a Value]>,
    pub total: usize,
    pub pages: i64,
}

fn page_bounds(total: usize, page: &mut i64, size: usize) -> (usize, usize, i64) {
    let pages = total.div_ceil(size).max(1) as i64;
    *page = (*page).min(pages - 1);
    let start = (*page).max(0) as usize * size;
    (start, start.saturating_add(size).min(total), pages)
}

#[cfg(test)]
pub fn filtered_page<'s, 'a>(
    requests: &'s [&'a Value],
    status: &str,
    query: &str,
    order: &str,
    page: &mut i64,
    size: usize,
) -> Result<RequestPage<'s, 'a>> {
    select_page(
        RequestRows::Subset(requests),
        status,
        query,
        order,
        page,
        size,
        None,
    )
}

/// Keep totals for the full scope; list filters apply only to the ranked rows.
pub fn page_and_summary<'s, 'a>(
    requests: &'s RequestScope<'a>,
    status: &str,
    query: &str,
    order: &str,
    page: &mut i64,
    size: usize,
    grouped: bool,
) -> Result<(RequestPage<'s, 'a>, SummaryTotals)> {
    let requests = requests.rows();
    let mut totals = Summary::new(grouped);
    let cost_order = order == "cost";
    let page = select_page(
        requests,
        status,
        query,
        order,
        page,
        size,
        cost_order.then_some(&mut totals),
    )?;
    if !cost_order {
        for request in requests.iter() {
            totals.add(request);
        }
    }
    Ok((page, totals.finish()))
}

fn select_page<'s, 'a>(
    requests: RequestRows<'s, 'a>,
    status: &str,
    query: &str,
    order: &str,
    page: &mut i64,
    size: usize,
    summary: Option<&mut Summary<'a>>,
) -> Result<RequestPage<'s, 'a>> {
    let blank_query = query.trim().is_empty();
    if order == "oldest" && status == "all" && blank_query {
        let total = requests.len();
        let (start, end, pages) = page_bounds(total, page, size);
        return Ok(RequestPage {
            rows: requests.page(start, end),
            total,
            pages,
        });
    }
    let mut lowered = None;
    let mut matches_filter = |request: &Value| {
        (status != "problems" || request.str("status") != "completed")
            && (status != "missing" || request.at("usage").is_null())
            && (blank_query || {
                let query = lowered.get_or_insert_with(|| query.to_lowercase());
                matches(request, query.split_whitespace())
            })
    };
    let eligible = requests.iter().enumerate();
    let key: fn(&Value) -> Option<f64> = match order {
        "oldest" => {
            let limit = usize::try_from((*page).max(0))
                .unwrap_or(usize::MAX)
                .saturating_add(1)
                .saturating_mul(size);
            let mut eligible = eligible.filter(|&(_, request)| matches_filter(request));
            let mut rows = Vec::new();
            let mut total = 0;
            // Reuse the last page until the requested one arrives. If it
            // does not, this is already the page we will clamp to.
            for (_, request) in eligible.by_ref().take(limit) {
                if rows.len() == size {
                    rows.clear();
                }
                rows.push(request);
                total += 1;
            }
            total += eligible.count();
            let (_, _, pages) = page_bounds(total, page, size);
            return Ok(RequestPage {
                rows: Cow::Owned(rows),
                total,
                pages,
            });
        }
        "newest" => |request| request.f64("started_at_ms"),
        "longest" => |request| {
            request
                .at("finished_at_ms")
                .as_f64()
                .map(|_| duration(request) as f64)
        },
        "tokens" => |request| used(request).map(|tokens| tokens as f64),
        "cost" => cost,
        other => bail!("'{other}'"),
    };
    // Compute each metric once. The input position supplies the same tie
    // breaker as a stable sort while we select and sort just one page.
    let mut ranked = Vec::with_capacity(if status == "all" && blank_query {
        requests.len()
    } else {
        0
    });
    if let Some(summary) = summary {
        ranked.extend(eligible.filter_map(|(position, request)| {
            let price = summary.add(request);
            matches_filter(request).then_some((price, position))
        }));
    } else {
        ranked.extend(eligible.filter_map(|(position, request)| {
            matches_filter(request).then(|| (key(request), position))
        }));
    }
    let total = ranked.len();
    let (start, end, pages) = page_bounds(total, page, size);
    let compare = |(a, ai): &(Option<f64>, usize), (b, bi): &(Option<f64>, usize)| {
        (match (a, b) {
            (Some(a), Some(b)) => b.total_cmp(a),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        })
        .then_with(|| ai.cmp(bi))
    };
    if start != 0 {
        ranked.select_nth_unstable_by(start, compare);
    }
    let tail = &mut ranked[start..];
    let width = end - start;
    if width < tail.len() {
        tail.select_nth_unstable_by(width, compare);
    }
    let shown = &mut tail[..width];
    shown.sort_unstable_by(compare);
    Ok(RequestPage {
        rows: Cow::Owned(shown.iter().map(|(_, index)| requests.at(*index)).collect()),
        total,
        pages,
    })
}

#[derive(Debug, Default)]
pub struct Totals {
    pub input: i64,
    pub output: i64,
    pub cached: Option<i64>,
    pub written: Option<i64>,
    pub reasoning: Option<i64>,
    pub requests: usize,
    pub reported: usize,
    pub cost: f64,
    pub priced: usize,
    pub auxiliary: usize,
    pub unfinished: usize,
    pub errors: usize,
}

impl Totals {
    /// Decode each row once, retaining the original accumulation order in both totals.
    fn add(&mut self, group: Option<&mut Self>, request: &Value, model: &str) -> Option<f64> {
        let auxiliary = usize::from(request.str("origin") == "auxiliary");
        let (unfinished, errors) = match request.str("status") {
            "unfinished" => (1, 0),
            "error" | "canceled" | "timeout" => (0, 1),
            _ => (0, 0),
        };
        let usage = request.at("usage");
        let counts = (!usage.is_null()).then(|| {
            // As before, present but malformed optional counts contribute zero.
            let optional = |field: &str| {
                usage
                    .i64(field)
                    .or_else(|| (!usage.at(field).is_null()).then_some(0))
            };
            let input = usage.i64("input_tokens").unwrap_or(0);
            let output = usage.i64("output_tokens").unwrap_or(0);
            let cached = optional("cached_input_tokens");
            let written = optional("cache_creation_input_tokens");
            let reasoning = optional("reasoning_output_tokens");
            let price = tariff(model)
                .and_then(|rate| {
                    price_tokens(
                        rate,
                        input,
                        output,
                        cached.unwrap_or(0),
                        written.unwrap_or(0),
                    )
                })
                .ok()
                .map(|price| price.input + price.output);
            (input, output, cached, written, reasoning, price)
        });
        for totals in std::iter::once(self).chain(group) {
            totals.requests += 1;
            totals.auxiliary += auxiliary;
            totals.unfinished += unfinished;
            totals.errors += errors;
            if let Some((input, output, cached, written, reasoning, price)) = counts {
                totals.reported += 1;
                totals.input += input;
                totals.output += output;
                let add_optional = |total: &mut Option<i64>, count: Option<i64>| {
                    if let Some(count) = count {
                        *total.get_or_insert(0) += count;
                    }
                };
                add_optional(&mut totals.cached, cached);
                add_optional(&mut totals.written, written);
                add_optional(&mut totals.reasoning, reasoning);
                if let Some(price) = price {
                    totals.priced += 1;
                    totals.cost += price;
                }
            }
        }
        counts.and_then(|(_, _, _, _, _, price)| price)
    }
}

pub type SummaryTotals = (Totals, Vec<(String, Totals)>);

struct Summary<'a> {
    total: Totals,
    parts: Option<IndexMap<String, Totals>>,
    key: String,
    previous_group: Option<((&'a str, &'a str), usize)>,
}

impl<'a> Summary<'a> {
    fn new(grouped: bool) -> Self {
        Self {
            total: Totals::default(),
            parts: grouped.then(IndexMap::new),
            key: String::new(),
            previous_group: None,
        }
    }

    fn add(&mut self, request: &'a Value) -> Option<f64> {
        let model = request.at("model");
        let name = model.str("model");
        if let Some(parts) = &mut self.parts {
            let model = (model.str("provider"), name);
            // The group index is stable until finish. Adjacent requests for
            // the same model need neither a rebuilt display key nor hashing.
            let index = match self.previous_group {
                Some((previous, index)) if previous == model => index,
                _ => {
                    write_model_key(&mut self.key, model);
                    if let Some((index, _, group)) = parts.get_full_mut(self.key.as_str()) {
                        self.previous_group = Some((model, index));
                        return self.total.add(Some(group), request, name);
                    }
                    let (index, _) =
                        parts.insert_full(self.key.as_str().to_owned(), Totals::default());
                    self.previous_group = Some((model, index));
                    index
                }
            };
            let (_, group) = parts
                .get_index_mut(index)
                .expect("summary group was inserted");
            self.total.add(Some(group), request, name)
        } else {
            self.total.add(None, request, name)
        }
    }

    fn finish(self) -> SummaryTotals {
        // Insertion order breaks ties for equal aggregate token counts.
        let mut groups: Vec<_> = self.parts.unwrap_or_default().into_iter().collect();
        groups.sort_by_key(|(_, part)| Reverse(part.input + part.output));
        (self.total, groups)
    }
}

#[cfg(test)]
pub fn summarize(requests: &[&Value], grouped: bool) -> SummaryTotals {
    let mut summary = Summary::new(grouped);
    for request in requests {
        summary.add(request);
    }
    summary.finish()
}

#[cfg(test)]
#[test]
fn summary_prices_match_card_prices_for_legacy_fields() {
    use proteus_extension::json;

    let requests = [
        json!({"model":{"provider":"sample","model":"gpt-6-astra"},"usage":{"input_tokens":10000.5,"output_tokens":50.2,"cached_input_tokens":2000,"cache_creation_input_tokens":"bad"}}),
        json!({"model":{"provider":"sample","model":"gpt-6-astra"},"usage":{"input_tokens":5,"cached_input_tokens":6}}),
        json!({"model":{"provider":"sample","model":"gpt-5.6-luna"},"usage":{"input_tokens":280000,"output_tokens":3,"reasoning_output_tokens":"bad"}}),
        json!({"model":{"provider":"sample","model":"gpt-5.6-luna"},"usage":false}),
        json!({"model":{"provider":"sample","model":"gpt-5.6-luna"},"usage":null}),
        json!({"model":{"provider":"sample","model":"missing"},"usage":{}}),
    ];
    let known: Vec<_> = requests.iter().filter_map(cost).collect();
    let expected = known.iter().copied().sum::<f64>();
    let inputs: Vec<_> = requests.iter().collect();
    for groups in [false, true] {
        let (total, _) = summarize(&inputs, groups);
        assert_eq!(total.reported, 5);
        assert_eq!(total.priced, known.len());
        assert_eq!(total.cost.to_bits(), expected.to_bits());
        assert_eq!(total.cached, Some(2006));
        assert_eq!(total.written, Some(0));
        assert_eq!(total.reasoning, Some(0));
    }
}
