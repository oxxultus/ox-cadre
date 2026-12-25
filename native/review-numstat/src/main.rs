use cadre_review_numstat::{MAX_INPUT, parse};
use std::io::{self, BufWriter, Read, Write};
use std::process::ExitCode;
use std::time::Instant;

const PROTOCOL: &str = "review-numstat-v1";

fn run() -> Option<()> {
    let mut args = std::env::args().skip(1);
    if args.next()? != PROTOCOL {
        return None;
    }
    let id = args.next()?.parse::<u32>().ok()?;
    let length = args.next()?.parse::<usize>().ok()?;
    if length > MAX_INPUT || args.next().is_some() {
        return None;
    }
    let mut input = String::with_capacity(length);
    io::stdin()
        .lock()
        .take(length as u64 + 1)
        .read_to_string(&mut input)
        .ok()?;
    if input.len() != length {
        return None;
    }
    let start = Instant::now();
    let parsed = parse(&input).ok()?;
    let micros = start.elapsed().as_micros();
    let mut output = BufWriter::new(io::stdout().lock());
    serde_json::to_writer(&mut output, &(PROTOCOL, id, micros, parsed)).ok()?;
    output.flush().ok()
}

fn main() -> ExitCode {
    match run() {
        Some(()) => ExitCode::SUCCESS,
        None => ExitCode::FAILURE,
    }
}
