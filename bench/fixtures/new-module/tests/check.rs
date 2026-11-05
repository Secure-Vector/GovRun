use new_module::shape::Rect;

#[test]
fn rect_area_and_perimeter() {
    let r = Rect::new(3.0, 4.0);
    assert_eq!(r.area(), 12.0);
    assert_eq!(r.perimeter(), 14.0);
}
