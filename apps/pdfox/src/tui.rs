//! Minimal ratatui viewer: page list | page content, status bar, search, help.
use crate::docs::Doc;
use crossterm::{
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    execute,
    terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    Frame, Terminal,
    backend::CrosstermBackend,
    layout::{Constraint, Layout},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, List, ListState, Paragraph, Wrap},
};
use std::{io, time::Duration};

#[derive(PartialEq)]
enum Mode { Normal, Search, Help }
#[derive(Clone, Copy, PartialEq)]
enum View { Text, Markdown, Html }

struct App {
    doc: Doc,
    name: String,
    page: usize,
    scroll: u16,
    view: View,
    mode: Mode,
    query: String,
    hits: Vec<(usize, usize, String)>,
    hit: usize,
    body: String,
    status: String,
}

impl App {
    fn load(&mut self) {
        let r = match self.view {
            View::Text => self.doc.text(self.page),
            View::Markdown => self.doc.markdown(self.page),
            View::Html => self.doc.html(self.page, false),
        };
        self.body = r.unwrap_or_else(|e| format!("error: {e}"));
        self.scroll = 0;
    }
    fn goto(&mut self, p: usize) {
        let p = p.min(self.doc.pages.saturating_sub(1));
        if p != self.page { self.page = p; self.load(); }
    }
    fn key(&mut self, code: KeyCode, mods: KeyModifiers) -> bool {
        match self.mode {
            Mode::Help => self.mode = Mode::Normal,
            Mode::Search => match code {
                KeyCode::Esc => self.mode = Mode::Normal,
                KeyCode::Enter => {
                    self.hits = self.doc.search(&self.query, 500);
                    self.hit = 0;
                    self.status = format!("{} hits", self.hits.len());
                    if let Some(h) = self.hits.first() { let p = h.0; self.goto(p); }
                    self.mode = Mode::Normal;
                }
                KeyCode::Backspace => { self.query.pop(); }
                KeyCode::Char(c) => self.query.push(c),
                _ => {}
            },
            Mode::Normal => match code {
                KeyCode::Char('q') | KeyCode::Esc => return true,
                KeyCode::Char('c') if mods.contains(KeyModifiers::CONTROL) => return true,
                KeyCode::Char('?') => self.mode = Mode::Help,
                KeyCode::Char('/') => { self.query.clear(); self.mode = Mode::Search }
                KeyCode::Char('n') if !self.hits.is_empty() => {
                    self.hit = (self.hit + 1) % self.hits.len();
                    let p = self.hits[self.hit].0; self.goto(p);
                }
                KeyCode::Char('t') => { self.view = View::Text; self.load() }
                KeyCode::Char('m') => { self.view = View::Markdown; self.load() }
                KeyCode::Char('h') => { self.view = View::Html; self.load() }
                KeyCode::Right | KeyCode::PageDown | KeyCode::Char('l') => self.goto(self.page + 1),
                KeyCode::Left | KeyCode::PageUp | KeyCode::Char('p') => self.goto(self.page.saturating_sub(1)),
                KeyCode::Home | KeyCode::Char('g') => self.goto(0),
                KeyCode::End | KeyCode::Char('G') => self.goto(usize::MAX),
                KeyCode::Down | KeyCode::Char('j') => self.scroll = self.scroll.saturating_add(1),
                KeyCode::Up | KeyCode::Char('k') => self.scroll = self.scroll.saturating_sub(1),
                KeyCode::Char(' ') => self.scroll = self.scroll.saturating_add(20),
                KeyCode::Char('b') => self.scroll = self.scroll.saturating_sub(20),
                _ => {}
            },
        }
        false
    }
}

fn draw(f: &mut Frame, a: &App) {
    let rows = Layout::vertical([Constraint::Min(3), Constraint::Length(1)]).split(f.area());
    let cols = Layout::horizontal([Constraint::Length(14), Constraint::Min(10)]).split(rows[0]);
    let items: Vec<String> = (0..a.doc.pages).map(|i| format!(" Page {}", i + 1)).collect();
    let mut st = ListState::default().with_selected(Some(a.page));
    f.render_stateful_widget(
        List::new(items)
            .block(Block::default().borders(Borders::ALL).title("Pages"))
            .highlight_style(Style::default().add_modifier(Modifier::REVERSED)),
        cols[0], &mut st);
    let v = match a.view { View::Text => "text", View::Markdown => "markdown", View::Html => "html" };
    f.render_widget(
        Paragraph::new(a.body.as_str()).wrap(Wrap { trim: false }).scroll((a.scroll, 0))
            .block(Block::default().borders(Borders::ALL).title(format!("{} [{}]", a.name, v))),
        cols[1]);
    let bar = match a.mode {
        Mode::Search => Line::from(vec![Span::styled("/", Style::default().fg(Color::Yellow)), Span::raw(a.query.as_str())]),
        _ => Line::from(format!(" {}/{}  {}  ?:help q:quit", a.page + 1, a.doc.pages, a.status)),
    };
    f.render_widget(Paragraph::new(bar).style(Style::default().bg(Color::DarkGray)), rows[1]);
    if a.mode == Mode::Help {
        let r = f.area().centered(Constraint::Length(44), Constraint::Length(12));
        f.render_widget(Clear, r);
        f.render_widget(Paragraph::new(
            "←/→ p/l  page      ↑/↓ j/k  scroll\nspace/b  scroll 20  g/G  first/last\nt/m/h  text/markdown/html view\n/  search   n  next hit\nq  quit")
            .block(Block::default().borders(Borders::ALL).title("Help")), r);
    }
}

pub fn run(path: &str) -> Result<(), String> {
    let doc = Doc::open(path)?;
    let mut app = App {
        name: path.rsplit('/').next().unwrap_or(path).to_string(),
        doc, page: 0, scroll: 0, view: View::Text, mode: Mode::Normal,
        query: String::new(), hits: vec![], hit: 0, body: String::new(), status: String::new(),
    };
    app.load();
    let e = |x: io::Error| x.to_string();
    terminal::enable_raw_mode().map_err(e)?;
    execute!(io::stdout(), EnterAlternateScreen).map_err(e)?;
    let mut term = Terminal::new(CrosstermBackend::new(io::stdout())).map_err(e)?;
    let res = (|| -> io::Result<()> {
        loop {
            term.draw(|f| draw(f, &app))?;
            if event::poll(Duration::from_millis(250))?
                && let Event::Key(k) = event::read()?
                && k.kind != KeyEventKind::Release
                && app.key(k.code, k.modifiers)
            {
                return Ok(());
            }
        }
    })();
    terminal::disable_raw_mode().ok();
    execute!(io::stdout(), LeaveAlternateScreen).ok();
    res.map_err(e)
}

/// File picker used when pdfox is launched without arguments.
/// Returns the chosen PDF path, or None if the user quit.
pub fn pick(start: &str) -> Result<Option<String>, String> {
    let e = |x: io::Error| x.to_string();
    let mut dir = std::path::PathBuf::from(start);
    let mut sel = ListState::default();
    let list = |d: &std::path::Path| -> Vec<(String, bool)> {
        let mut v: Vec<(String, bool)> = std::fs::read_dir(d)
            .map(|r| r.flatten().filter_map(|x| {
                let dir = x.file_type().ok()?.is_dir();
                let n = x.file_name().to_string_lossy().into_owned();
                (dir || n.to_lowercase().ends_with(".pdf")).then_some((n, dir))
            }).collect())
            .unwrap_or_default();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.to_lowercase().cmp(&b.0.to_lowercase())));
        v.insert(0, ("..".into(), true));
        v
    };
    let mut items = list(&dir);
    sel.select(Some(0));
    terminal::enable_raw_mode().map_err(e)?;
    execute!(io::stdout(), EnterAlternateScreen).map_err(e)?;
    let mut term = Terminal::new(CrosstermBackend::new(io::stdout())).map_err(e)?;
    let res = (|| -> io::Result<Option<String>> {
        loop {
            term.draw(|f| {
                let rows = Layout::vertical([Constraint::Min(3), Constraint::Length(1)]).split(f.area());
                let names: Vec<String> = items.iter().map(|(n, d)| if *d { format!("{n}/") } else { n.clone() }).collect();
                f.render_stateful_widget(
                    List::new(names)
                        .block(Block::default().borders(Borders::ALL).title(format!("pdfox - {}", dir.display())))
                        .highlight_style(Style::default().add_modifier(Modifier::REVERSED)),
                    rows[0], &mut sel);
                f.render_widget(Paragraph::new(" ↑/↓ select  Enter open  Backspace up  q quit")
                    .style(Style::default().bg(Color::DarkGray)), rows[1]);
            })?;
            if !event::poll(Duration::from_millis(250))? { continue; }
            let Event::Key(k) = event::read()? else { continue };
            if k.kind == KeyEventKind::Release { continue; }
            let i = sel.selected().unwrap_or(0);
            match k.code {
                KeyCode::Char('q') | KeyCode::Esc => return Ok(None),
                KeyCode::Down | KeyCode::Char('j') => sel.select(Some((i + 1).min(items.len() - 1))),
                KeyCode::Up | KeyCode::Char('k') => sel.select(Some(i.saturating_sub(1))),
                KeyCode::Backspace | KeyCode::Left => { dir.push(".."); items = list(&dir); sel.select(Some(0)); }
                KeyCode::Enter | KeyCode::Right => {
                    let (n, d) = items[i].clone();
                    dir.push(&n);
                    if d { items = list(&dir); sel.select(Some(0)); }
                    else { return Ok(Some(dir.to_string_lossy().into_owned())); }
                }
                _ => {}
            }
        }
    })();
    terminal::disable_raw_mode().ok();
    execute!(io::stdout(), LeaveAlternateScreen).ok();
    res.map_err(e)
}
