//! Spend in dollars for people, one formatter for every screen and every
//! command, so the status line, the drawer, `/cost`, `govrun agents`,
//! `govrun summary` and the exit lines never disagree.

/// A spend in micro-dollars as text: `$0.00` for nothing, four decimals
/// under a cent (`$0.0012`) so a cheap session never reads as free, two
/// decimals from a cent up (`$0.12`, `$3.40`, `$120.00`).
pub fn usd_text(micro_usd: u64) -> String {
    if micro_usd == 0 {
        return "$0.00".to_string();
    }
    let usd = micro_usd as f64 / 1_000_000.0;
    if micro_usd < 10_000 {
        format!("${usd:.4}")
    } else {
        format!("${usd:.2}")
    }
}

/// [`usd_text`] for a spend already in dollars (audit files carry
/// `cost_usd` as a float); negative or non-finite reads as nothing.
pub fn usd_text_f64(usd: f64) -> String {
    if !usd.is_finite() || usd <= 0.0 {
        return "$0.00".to_string();
    }
    usd_text((usd * 1_000_000.0).round() as u64)
}

/// Dollars as micro-dollars, rounded; negative or non-finite is 0.
pub fn micro_of(usd: f64) -> u64 {
    if !usd.is_finite() || usd <= 0.0 {
        return 0;
    }
    (usd * 1_000_000.0).round() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spend_reads_the_same_everywhere() {
        assert_eq!(usd_text(0), "$0.00");
        assert_eq!(usd_text(1_160), "$0.0012");
        assert_eq!(usd_text(9_999), "$0.0100");
        assert_eq!(usd_text(10_000), "$0.01");
        assert_eq!(usd_text(123_456), "$0.12");
        assert_eq!(usd_text(3_400_000), "$3.40");
        assert_eq!(usd_text(120_000_000), "$120.00");
        assert_eq!(usd_text_f64(0.00116), "$0.0012");
        assert_eq!(usd_text_f64(0.0), "$0.00");
        assert_eq!(usd_text_f64(f64::NAN), "$0.00");
        assert_eq!(usd_text_f64(-1.0), "$0.00");
    }
}
