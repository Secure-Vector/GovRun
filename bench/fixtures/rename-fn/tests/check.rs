#[test]
fn renamed_function_is_used_everywhere() {
    assert_eq!(rename_fn::util::sum_prices(&[1, 2, 3]), 6);
    assert_eq!(rename_fn::basket_total(), 245);
    assert_eq!(rename_fn::cart::Cart { items: vec![5, 5] }.total(), 10);
    assert_eq!(rename_fn::invoice::invoice_line(&[7]), "amount due: 7");
    assert_eq!(rename_fn::report::weekly(&[vec![1], vec![2, 3]]), 6);
}
