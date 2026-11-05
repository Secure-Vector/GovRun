use rs_refactor::{batch_fee, fee};

#[test]
fn every_tier_boundary() {
    let cases = [
        (0, 299),
        (100, 299),
        (101, 499),
        (500, 499),
        (501, 799),
        (1_000, 799),
        (1_001, 1_199),
        (2_000, 1_199),
        (2_001, 1_899),
        (5_000, 1_899),
        (5_001, 2_999),
        (u32::MAX, 2_999),
    ];
    for (grams, cents) in cases {
        assert_eq!(fee(grams), cents, "{grams} g");
    }
}

#[test]
fn batches_add_up() {
    assert_eq!(batch_fee(&[]), 0);
    assert_eq!(batch_fee(&[50, 600, 9_000]), 299 + 799 + 2_999);
}
