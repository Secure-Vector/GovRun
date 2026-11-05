/// A measured value.
#[derive(Debug, Clone, PartialEq)]
pub struct Reading {
    pub value: f64,
}

impl Reading {
    pub fn new(value: f64) -> Self {
        Self { value }
    }
}
