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

/// A limit in micro-dollars as exact text: at least two decimals, more
/// only as needed (`$0.05`, `$0.014`, `$4.00`), so a cap reads as set.
pub fn usd_exact(micro_usd: u64) -> String {
    let whole = micro_usd / 1_000_000;
    let frac = format!("{:06}", micro_usd % 1_000_000);
    let frac = frac.trim_end_matches('0');
    let frac = if frac.len() < 2 {
        format!("{frac:0<2}")
    } else {
        frac.to_string()
    };
    format!("${whole}.{frac}")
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
    fn a_limit_reads_exactly() {
        assert_eq!(usd_exact(14_000), "$0.014");
        assert_eq!(usd_exact(2_000), "$0.002");
        assert_eq!(usd_exact(50_000), "$0.05");
        assert_eq!(usd_exact(4_000_000), "$4.00");
        assert_eq!(usd_exact(1), "$0.000001");
        assert_eq!(usd_exact(0), "$0.00");
    }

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
