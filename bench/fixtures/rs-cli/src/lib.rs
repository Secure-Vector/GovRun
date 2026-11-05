/// What the command line asked for.
#[derive(Debug, Default, PartialEq)]
pub struct Options {
    pub limit: Option<usize>,
}

/// Parses the arguments after the program name.
pub fn parse_args(args: &[String]) -> Result<Options, String> {
    let mut opts = Options::default();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--limit" => {
                let v = it.next().ok_or("--limit needs a number")?;
                opts.limit = Some(v.parse().map_err(|_| format!("bad number: {v}"))?);
            }
            other => return Err(format!("unknown flag: {other}")),
        }
    }
    Ok(opts)
}

/// The lines to print for `input`, honouring `opts`.
pub fn render(input: &str, opts: &Options) -> Vec<String> {
    let lines = input.lines().map(str::to_string);
    match opts.limit {
        Some(n) => lines.take(n).collect(),
        None => lines.collect(),
    }
}
