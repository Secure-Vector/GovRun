//! Prints the supersampled Guardian as ANSI text, for PNG proofs.
//! `cargo run -p govrun-mascot --example smooth_ansi -- <truecolor|256|16|mono> <welcome|compact|large> <mood> <tick>...`

use govrun_mascot::{ColorDepth, Mood, Scale, render_frame};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let depth = match args.first().map(String::as_str) {
        Some("256") => ColorDepth::Ansi256,
        Some("16") => ColorDepth::Ansi16,
        Some("mono") => ColorDepth::Mono,
        _ => ColorDepth::TrueColor,
    };
    let scale = match args.get(1).map(String::as_str) {
        Some("compact") => Scale::Compact,
        Some("large") => Scale::Large,
        _ => Scale::Welcome,
    };
    let mood = match args.get(2).map(String::as_str) {
        Some("working") => Mood::Working,
        Some("alert") => Mood::Alert,
        Some("happy") => Mood::Happy,
        _ => Mood::Idle,
    };
    let ticks: Vec<u32> = args.iter().skip(3).filter_map(|t| t.parse().ok()).collect();
    for tick in if ticks.is_empty() { vec![0] } else { ticks } {
        println!("tick {tick}");
        for row in render_frame(mood, tick, depth, scale).rows {
            println!("{row}");
        }
        println!();
    }
}
