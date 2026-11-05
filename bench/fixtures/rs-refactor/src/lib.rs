/// Shipping fee in cents for a parcel of `grams`.
pub fn fee(grams: u32) -> u64 {
    if grams <= 100 {
        299
    } else if grams <= 500 {
        499
    } else if grams <= 1_000 {
        799
    } else if grams <= 2_000 {
        1_199
    } else if grams <= 5_000 {
        1_899
    } else {
        2_999
    }
}

/// Total fee for a batch of parcels.
pub fn batch_fee(parcels: &[u32]) -> u64 {
    parcels.iter().map(|g| fee(*g)).sum()
}
