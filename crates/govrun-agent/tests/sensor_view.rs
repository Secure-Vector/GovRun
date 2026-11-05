//! The row a sensor leaves on screen and in the audit.

use std::time::Duration;

use govrun_agent::harness::{in_process_view, sensor_view};
use govrun_sense::{Sensor, SensorReport};

fn report(exit: Option<i32>) -> SensorReport {
    SensorReport {
        sensor: Sensor::Structure,
        command: String::new(),
        exit,
        duration: Duration::from_millis(0),
        findings: Vec::new(),
        more: 0,
        timed_out: false,
    }
}

#[test]
fn an_in_process_sensor_with_no_findings_passes() {
    // The structure rules run inside the harness: no process, no exit code.
    let view = in_process_view("structure", &report(None));
    assert!(view.ok, "no findings and not cut: it passed");
    assert!(view.first_line.is_empty());
}

#[test]
fn a_command_without_an_exit_code_still_fails() {
    let view = sensor_view("cargo check", &report(None));
    assert!(!view.ok);
    assert_eq!(view.first_line, "failed");
}

#[test]
fn an_in_process_sensor_that_was_cut_does_not_pass() {
    let mut r = report(None);
    r.timed_out = true;
    assert!(!in_process_view("structure", &r).ok);
}
