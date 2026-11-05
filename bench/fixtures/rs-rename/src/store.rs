/// A running balance in cents, with the entries that built it.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Account {
    pub owner: String,
    pub entries: Vec<i64>,
}

impl Account {
    pub fn open(owner: &str) -> Account {
        Account {
            owner: owner.to_string(),
            entries: Vec::new(),
        }
    }

    pub fn post(&mut self, cents: i64) {
        self.entries.push(cents);
    }

    pub fn balance(&self) -> i64 {
        self.entries.iter().sum()
    }
}
