//! Shared document operations used by the CLI, MCP server and TUI.
//! Everything returns `String` errors so callers need no pdf_oxide types.
use pdf_oxide::PdfDocument;
use pdf_oxide::converters::ConversionOptions;

pub struct Doc {
    inner: PdfDocument,
    pub pages: usize,
}

fn e<T: std::fmt::Display>(x: T) -> String {
    x.to_string()
}

impl Doc {
    pub fn open(path: &str) -> Result<Self, String> {
        let inner = PdfDocument::open(path).map_err(e)?;
        let pages = inner.page_count().map_err(e)?;
        Ok(Self { inner, pages })
    }
    fn check(&self, page: usize) -> Result<(), String> {
        if page < self.pages { Ok(()) } else { Err(format!("page {page} out of range (0..{})", self.pages)) }
    }
    pub fn text(&self, page: usize) -> Result<String, String> {
        self.check(page)?;
        self.inner.to_plain_text(page, &ConversionOptions::default()).map_err(e)
    }
    pub fn markdown(&self, page: usize) -> Result<String, String> {
        self.check(page)?;
        self.inner.to_markdown(page, &ConversionOptions::default()).map_err(e)
    }
    /// Self-contained HTML for one page, for the Hull renderer.
    pub fn html(&self, page: usize, layout: bool) -> Result<String, String> {
        self.check(page)?;
        let o = ConversionOptions { preserve_layout: layout, ..Default::default() };
        self.inner.to_html(page, &o).map_err(e)
    }
    pub fn html_all(&self, layout: bool) -> Result<String, String> {
        let o = ConversionOptions { preserve_layout: layout, ..Default::default() };
        self.inner.to_html_all(&o).map_err(e)
    }
    /// Case-insensitive substring search: (page, line number, line).
    pub fn search(&self, needle: &str, limit: usize) -> Vec<(usize, usize, String)> {
        let n = needle.to_lowercase();
        let mut out = Vec::new();
        if n.is_empty() { return out; }
        for p in 0..self.pages {
            let Ok(t) = self.text(p) else { continue };
            for (i, l) in t.lines().enumerate() {
                if l.to_lowercase().contains(&n) {
                    out.push((p, i + 1, l.trim().to_string()));
                    if out.len() >= limit { return out; }
                }
            }
        }
        out
    }
}
