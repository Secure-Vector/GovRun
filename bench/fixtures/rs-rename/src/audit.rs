use crate::store::Account;

/// Entries that moved more than `limit` cents either way.
pub fn large_entries(account: &Account, limit: i64) -> Vec<i64> {
    account
        .entries
        .iter()
        .copied()
        .filter(|e| e.abs() > limit)
        .collect()
}

/// True when `account` has never gone below zero.
pub fn never_overdrawn(account: &Account) -> bool {
    let mut running = 0;
    for e in &account.entries {
        running += e;
        if running < 0 {
            return false;
        }
    }
    true
}
