use std::io::Read;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let opts = match rs_cli::parse_args(&args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(2);
        }
    };
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).unwrap();
    for line in rs_cli::render(&input, &opts) {
        println!("{line}");
    }
}
