//! pdfox: PDF → HTML/Markdown/text, MCP server and TUI viewer on the vendored
//! pdf_oxide core.
mod docs;
mod mcp;
mod tui;

use std::{fs, io, process::ExitCode};

const USAGE: &str = "pdfox [command]   (no command: file picker + viewer)
  html <file> [-o out.html] [--page N] [--layout]   PDF -> HTML (for Hull)
  text|markdown <file> [--page N]
  info <file>
  search <file> <pattern>
  tui <file>        interactive viewer
  mcp               MCP server on stdio";

fn run(args: Vec<String>) -> Result<(), String> {
    let flag = |f: &str| args.iter().any(|a| a == f);
    let opt = |f: &str| args.iter().position(|a| a == f).and_then(|i| args.get(i + 1)).cloned();
    let page = opt("--page").map(|p| p.parse::<usize>().map_err(|e| e.to_string())).transpose()?;
    let file = || args.get(1).filter(|a| !a.starts_with('-')).cloned().ok_or_else(|| USAGE.to_string());
    let emit = |s: String| -> Result<(), String> {
        match opt("-o") {
            Some(o) => fs::write(o, s).map_err(|e| e.to_string()),
            None => { println!("{s}"); Ok(()) }
        }
    };
    match args.first().map(String::as_str) {
        Some("mcp") => mcp::serve(io::stdin().lock(), io::stdout().lock()).map_err(|e| e.to_string()),
        Some("tui") => tui::run(&file()?),
        Some("info") => { println!("pages: {}", docs::Doc::open(&file()?)?.pages); Ok(()) }
        Some("html") => {
            let d = docs::Doc::open(&file()?)?;
            emit(match page { Some(p) => d.html(p, flag("--layout"))?, None => d.html_all(flag("--layout"))? })
        }
        Some("text") => emit(docs::Doc::open(&file()?)?.text(page.unwrap_or(0))?),
        Some("markdown") => emit(docs::Doc::open(&file()?)?.markdown(page.unwrap_or(0))?),
        Some("search") => {
            let d = docs::Doc::open(&file()?)?;
            let q = args.get(2).ok_or_else(|| USAGE.to_string())?;
            for (p, l, t) in d.search(q, 1000) { println!("{p}:{l}: {t}"); }
            Ok(())
        }
        None => match tui::pick(".")? {
            Some(f) => tui::run(&f),
            None => Ok(()),
        },
        _ => Err(USAGE.to_string()),
    }
}

fn main() -> ExitCode {
    match run(std::env::args().skip(1).collect()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => { eprintln!("{e}"); ExitCode::FAILURE }
    }
}
