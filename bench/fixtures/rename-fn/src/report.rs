use crate::util;

pub fn weekly(days: &[Vec<u64>]) -> u64 {
    days.iter().map(|d| util::calc_total(d)).sum()
}
