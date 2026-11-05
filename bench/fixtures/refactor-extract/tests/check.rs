#[test]
fn report_is_unchanged() {
    let r = refactor_extract::render_report(&[1, 2, 0, 0, 0, 0, 0, 0, 0, 3]);
    assert!(r.starts_with("alpha: 1 x 10 = 10\nbravo: 2 x 11 = 22\n"), "{r}");
    assert!(r.contains("juliet: 3 x 19 = 57\n"), "{r}");
    assert!(r.ends_with("total = 89\n"), "{r}");
}
