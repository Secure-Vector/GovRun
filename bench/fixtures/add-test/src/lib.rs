/// A percentage clamped to 0..=100.
pub fn clamp_pct(v: i64) -> u8 {
    v.clamp(0, 100) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_values_in_range() {
        assert_eq!(clamp_pct(42), 42);
    }
}
