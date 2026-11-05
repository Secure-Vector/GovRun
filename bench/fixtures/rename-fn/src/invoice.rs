pub fn invoice_line(prices: &[u64]) -> String {
    format!("amount due: {}", crate::util::calc_total(prices))
}
