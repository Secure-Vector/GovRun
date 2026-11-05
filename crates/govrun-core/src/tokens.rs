//! Token counts for people, one formatter for every screen.

/// A token count: `850` (exact under a thousand), `8k`, `200k`, `1M`,
/// `1.1M`.
pub fn tokens_text(tokens: u64) -> String {
    if tokens < 1000 {
        return tokens.to_string();
    }
    tokens_k(tokens)
}

/// [`tokens_text`] in thousands even under a thousand (`0k`, `82k`,
/// `200k`, `1M`): the context line's `<used> of <window>`.
pub fn tokens_k(tokens: u64) -> String {
    let k = tokens.saturating_add(500) / 1000;
    if k < 1000 {
        return format!("{k}k");
    }
    let tenths = tokens.saturating_add(50_000) / 100_000;
    if tenths % 10 == 0 {
        format!("{}M", tenths / 10)
    } else {
        format!("{}.{}M", tenths / 10, tenths % 10)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_read_as_k_and_m_rounded() {
        assert_eq!(tokens_text(850), "850");
        assert_eq!(tokens_text(8_000), "8k");
        assert_eq!(tokens_text(82_400), "82k");
        assert_eq!(tokens_text(200_000), "200k");
        assert_eq!(tokens_text(999_600), "1M");
        assert_eq!(tokens_text(1_000_000), "1M");
        assert_eq!(tokens_text(1_048_576), "1M");
        assert_eq!(tokens_text(1_050_000), "1.1M");
        assert_eq!(tokens_k(0), "0k");
        assert_eq!(tokens_k(1_000_000), "1M");
        assert!(tokens_text(u64::MAX).ends_with('M'), "no overflow");
    }
}
