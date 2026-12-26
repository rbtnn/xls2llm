use std::env;
use std::fs;
use std::io::Write as IoWrite;
use std::path::Path;
use std::process::exit;
use xls2llm_core::{render_workbook, Options};

const VERSION: &str = "xls2llm 0.5.1";
const DEFAULT_MAX_ROWS: usize = 500;
const DEFAULT_MAX_COLS: usize = 100;

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        usage();
        exit(2);
    }

    let mut opts = Options::default();
    let mut input: Option<String> = None;
    let mut output: Option<String> = None;
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "-h" | "--help" => {
                usage();
                return;
            }
            "-V" | "--version" => {
                println!("{}", VERSION);
                return;
            }
            "-o" | "--output" => {
                i += 1;
                match args.get(i) {
                    Some(v) => output = Some(v.clone()),
                    None => fail(2, "--output needs a value"),
                }
            }
            "--sheet" => {
                i += 1;
                match args.get(i) {
                    Some(v) => opts.sheet = Some(v.clone()),
                    None => fail(2, "--sheet needs a value"),
                }
            }
            "--range" => {
                i += 1;
                match args.get(i) {
                    Some(v) => opts.range = Some(v.clone()),
                    None => fail(2, "--range needs a value"),
                }
            }
            "--max-rows" => {
                i += 1;
                match args.get(i).and_then(|s| s.parse::<usize>().ok()) {
                    Some(n) if n > 0 => opts.max_rows = n,
                    _ => fail(2, "--max-rows needs a positive integer"),
                }
            }
            "--max-cols" => {
                i += 1;
                match args.get(i).and_then(|s| s.parse::<usize>().ok()) {
                    Some(n) if n > 0 => opts.max_cols = n,
                    _ => fail(2, "--max-cols needs a positive integer"),
                }
            }
            "--no-vba" => opts.include_vba = false,
            "--no-formulas" => opts.include_formulas = false,
            _ if a.starts_with('-') => fail(2, &format!("unknown option: {}", a)),
            _ => {
                if input.is_none() {
                    input = Some(a.to_string());
                } else {
                    fail(2, &format!("unexpected argument: {}", a));
                }
            }
        }
        i += 1;
    }

    let input = match input {
        Some(v) => v,
        None => fail(2, "missing input file"),
    };
    let data = match fs::read(&input) {
        Ok(v) => v,
        Err(e) => fail(1, &format!("{}: {}", input, e)),
    };
    let file_name = Path::new(&input)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(&input);

    match render_workbook(&data, file_name, &opts) {
        Ok(markdown) => {
            let bytes = markdown.as_bytes();
            let result = match output.as_deref() {
                Some("-") | None => std::io::stdout().write_all(bytes),
                Some(path) => fs::write(path, bytes),
            };
            if let Err(e) = result {
                eprintln!("xls2llm: {}", e);
                exit(1);
            }
        }
        Err(e) => {
            eprintln!("xls2llm: {}", e);
            exit(1);
        }
    }
}

fn fail(code: i32, msg: &str) -> ! {
    eprintln!("xls2llm: {}", msg);
    exit(code);
}

fn usage() {
    eprintln!("{}", VERSION);
    eprintln!("usage: xls2llm <file.xlsx|file.xlsm|file.xlsb|file.xls> [options]");
    eprintln!();
    eprintln!("  -o, --output FILE     write Markdown to FILE (default: stdout)");
    eprintln!("  --sheet NAME          only this sheet");
    eprintln!("  --range A1:D20|NAME   only this rectangle (or a defined name)");
    eprintln!(
        "  --max-rows N          limit grid rows (default: {})",
        DEFAULT_MAX_ROWS
    );
    eprintln!(
        "  --max-cols N          limit grid columns (default: {})",
        DEFAULT_MAX_COLS
    );
    eprintln!("  --no-vba              omit the VBA section");
    eprintln!("  --no-formulas         omit formulas (show cached values only)");
    eprintln!("  -V, --version         show version");
    eprintln!("  -h, --help            show this help");
}
