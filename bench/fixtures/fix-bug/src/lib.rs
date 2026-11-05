/// The last `n` items of `v` (all of them when `n` is larger).
pub fn last_n(v: &[i32], n: usize) -> Vec<i32> {
    let start = v.len().saturating_sub(n + 1);
    v[start..].to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_the_last_two() {
        assert_eq!(last_n(&[1, 2, 3, 4], 2), vec![3, 4]);
    }

    #[test]
    fn short_input_is_whole() {
        assert_eq!(last_n(&[1], 5), vec![1]);
    }
}
