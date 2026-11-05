use crate::util::calc_total;

pub struct Cart {
    pub items: Vec<u64>,
}

impl Cart {
    pub fn total(&self) -> u64 {
        calc_total(&self.items)
    }
}
