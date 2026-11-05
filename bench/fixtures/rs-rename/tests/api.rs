use rs_rename::audit::{large_entries, never_overdrawn};
use rs_rename::report::{richest, summary};
use rs_rename::Ledger;

fn sample() -> Vec<Ledger> {
    let mut a = Ledger::open("ana");
    a.post(50_000);
    a.post(-20_000);
    let mut b = Ledger::open("bo");
    b.post(1_000);
    b.post(-3_000);
    vec![a, b]
}

#[test]
fn ledger_keeps_a_balance() {
    let all = sample();
    assert_eq!(all[0].balance(), 30_000);
    assert_eq!(all[1].balance(), -2_000);
}

#[test]
fn audit_works_on_ledgers() {
    let all = sample();
    assert_eq!(large_entries(&all[0], 10_000), vec![50_000, -20_000]);
    assert!(never_overdrawn(&all[0]));
    assert!(!never_overdrawn(&all[1]));
}

#[test]
fn report_lists_ledgers() {
    let all = sample();
    assert_eq!(summary(&all), "ana: 30000 (2 large)\nbo: -2000 (0 large)\n");
    assert_eq!(richest(&all).unwrap().owner, "ana");
}
