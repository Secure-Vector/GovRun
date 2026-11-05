pub mod cart;
pub mod invoice;
pub mod report;
pub mod util;

/// Total of the default basket.
pub fn basket_total() -> u64 {
    util::calc_total(&[120, 80, 45])
}
