//! Describes one homogeneous numeric population: count, mean, sample deviation, quantiles, and at most ten bins.

use indexmap::IndexMap;
use serde::Serialize;

use crate::json_utils::serialize_js_number;
use crate::number_utils::{number_to_string, to_fixed, to_number, to_precision};

const AUTO_BIN_LIMIT: f64 = 10.0;

/// Serializes as the JSON object the statistics print as, fields and bins in this order.
#[derive(Debug, Clone, Serialize)]
pub struct NumericStats {
    pub count: usize,
    #[serde(serialize_with = "serialize_js_number")]
    pub mean: f64,
    #[serde(serialize_with = "serialize_js_number")]
    pub std: f64,
    #[serde(serialize_with = "serialize_js_number")]
    pub min: f64,
    #[serde(serialize_with = "serialize_js_number")]
    pub p25: f64,
    #[serde(serialize_with = "serialize_js_number")]
    pub p50: f64,
    #[serde(serialize_with = "serialize_js_number")]
    pub p75: f64,
    #[serde(serialize_with = "serialize_js_number")]
    pub p90: f64,
    #[serde(serialize_with = "serialize_js_number")]
    pub max: f64,
    pub bins: IndexMap<String, usize>,
}

/// Drops non-finite values, interpolates quantiles linearly as pandas does, rounds mean, std, and quantiles to two decimals, and returns zeros with empty bins for an empty population.
///
/// Sturges-sized bins are inclusive ranges for integer populations and half-open intervals otherwise, the last one closed: `[1, 2, 3, 4, 5]` → `{"1-2": 2, "3-4": 2, "5-5": 1}` and `[0.5, 1.5, 2.5]` → `{"[0.5,1.16667)": 1, "[1.16667,1.83333)": 1, "[1.83333,2.5]": 1}`.
pub fn describe_numbers(values: &[f64]) -> NumericStats {
    let mut sorted: Vec<f64> = values
        .iter()
        .copied()
        .filter(|value| value.is_finite())
        .collect();
    sorted.sort_by(|left, right| left.partial_cmp(right).unwrap());
    let (Some(&min), Some(&max)) = (sorted.first(), sorted.last()) else {
        return NumericStats {
            count: 0,
            mean: 0.0,
            std: 0.0,
            min: 0.0,
            p25: 0.0,
            p50: 0.0,
            p75: 0.0,
            p90: 0.0,
            max: 0.0,
            bins: IndexMap::new(),
        };
    };

    let bins = if min == max {
        let label = bin_label(min);
        IndexMap::from([(format!("{label}-{label}"), sorted.len())])
    } else {
        let target_count = AUTO_BIN_LIMIT.min(((sorted.len() as f64).log2() + 1.0).ceil());
        let integers = sorted.iter().all(|value| value.fract() == 0.0);
        let inclusive = if integers { 1.0 } else { 0.0 };
        let span = max - min + inclusive;
        let width = if integers {
            (span / target_count).ceil()
        } else {
            span / target_count
        };
        let bin_count = if integers {
            (span / width).ceil() as usize
        } else {
            target_count as usize
        };
        let mut counts = vec![0; bin_count];
        for value in &sorted {
            counts[(bin_count - 1).min(((value - min) / width).floor() as usize)] += 1;
        }
        counts
            .into_iter()
            .enumerate()
            .map(|(index, count)| {
                let last = index == bin_count - 1;
                let start = min + index as f64 * width;
                let end = if last { max } else { start + width - inclusive };
                let start_label = bin_label(start);
                let end_label = bin_label(end);
                let label = if integers {
                    format!("{start_label}-{end_label}")
                } else {
                    format!("[{start_label},{end_label}{}", if last { "]" } else { ")" })
                };
                (label, count)
            })
            .collect()
    };

    let count = sorted.len() as f64;
    let mean = sorted.iter().fold(0.0, |total, value| total + value) / count;
    let variance = if sorted.len() == 1 {
        0.0
    } else {
        sorted
            .iter()
            .fold(0.0, |total, value| total + (value - mean) * (value - mean))
            / (count - 1.0)
    };
    NumericStats {
        count: sorted.len(),
        mean: two_decimals(mean),
        std: two_decimals(variance.sqrt()),
        min,
        p25: two_decimals(percentile(&sorted, 0.25)),
        p50: two_decimals(percentile(&sorted, 0.5)),
        p75: two_decimals(percentile(&sorted, 0.75)),
        p90: two_decimals(percentile(&sorted, 0.9)),
        max,
        bins,
    }
}

fn bin_label(value: f64) -> String {
    number_to_string(to_number(&to_precision(value, 6)))
}

fn two_decimals(value: f64) -> f64 {
    to_number(&to_fixed(value, 2))
}

fn percentile(sorted: &[f64], fraction: f64) -> f64 {
    let position = (sorted.len() - 1) as f64 * fraction;
    let lower = position.floor();
    let lower_value = sorted[lower as usize];
    let upper_value = sorted[position.ceil() as usize];
    lower_value + (upper_value - lower_value) * (position - lower)
}
