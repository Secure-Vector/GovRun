use ms_core::Reading;

/// One reading as display text.
pub fn show(r: &Reading) -> String {
    format!("{:.1}", r.value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_value_and_unit() {
        assert_eq!(show(&Reading::new(21.5, "C")), "21.5 C");
    }
}
