use crate::audit::large_entries;
use crate::store::Account;

/// One line per account: owner, balance, count of large entries.
pub fn summary(accounts: &[Account]) -> String {
    let mut out = String::new();
    for a in accounts {
        out.push_str(&format!(
            "{}: {} ({} large)\n",
            a.owner,
            a.balance(),
            large_entries(a, 10_000).len()
        ));
    }
    out
}

pub fn richest(accounts: &[Account]) -> Option<&Account> {
    accounts.iter().max_by_key(|a| a.balance())
}
