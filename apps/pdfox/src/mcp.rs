//! Newline-delimited JSON-RPC MCP server over stdio (same framing as robomcp).
use crate::docs::Doc;
use serde_json::{Value, json};
use std::io::{self, BufRead, BufReader, Read, Write};

const MAX_MESSAGE_BYTES: u64 = 64 * 1024;
const MAX_OUT: usize = 256 * 1024;

fn error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

fn tool(name: &str, desc: &str, extra: Value, required: &[&str]) -> Value {
    let mut props = json!({"path": {"type": "string", "description": "Path to a PDF file"}});
    if let (Some(p), Some(x)) = (props.as_object_mut(), extra.as_object()) {
        p.extend(x.clone());
    }
    let mut req = vec!["path"];
    req.extend_from_slice(required);
    json!({"name": name, "description": desc,
        "inputSchema": {"type": "object", "properties": props, "required": req, "additionalProperties": false},
        "annotations": {"readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false}})
}

fn tools() -> Value {
    let page = json!({"page": {"type": "integer", "minimum": 0, "description": "Zero-based page index (default 0)"}});
    json!([
        tool("pdf_info", "Page count of a PDF.", json!({}), &[]),
        tool("pdf_text", "Plain text of one page.", page.clone(), &[]),
        tool("pdf_markdown", "Markdown of one page.", page.clone(), &[]),
        tool("pdf_html", "HTML of one page (or all pages if `page` omitted and `all` true).",
            json!({"page": page["page"], "all": {"type": "boolean"}, "layout": {"type": "boolean", "description": "Preserve absolute layout"}}), &[]),
        tool("pdf_search", "Case-insensitive search; returns page:line: text.",
            json!({"query": {"type": "string"}, "limit": {"type": "integer", "minimum": 1, "maximum": 200}}), &["query"]),
    ])
}

fn call(name: &str, a: &Value) -> Result<String, String> {
    let path = a.get("path").and_then(Value::as_str).ok_or("path is required")?;
    let doc = Doc::open(path)?;
    let page = a.get("page").and_then(Value::as_u64).unwrap_or(0) as usize;
    let flag = |k: &str| a.get(k).and_then(Value::as_bool).unwrap_or(false);
    let mut s = match name {
        "pdf_info" => format!("pages: {}", doc.pages),
        "pdf_text" => doc.text(page)?,
        "pdf_markdown" => doc.markdown(page)?,
        "pdf_html" if flag("all") => doc.html_all(flag("layout"))?,
        "pdf_html" => doc.html(page, flag("layout"))?,
        "pdf_search" => {
            let q = a.get("query").and_then(Value::as_str).ok_or("query is required")?;
            let limit = a.get("limit").and_then(Value::as_u64).unwrap_or(50).min(200) as usize;
            doc.search(q, limit).iter().map(|(p, l, t)| format!("{p}:{l}: {t}")).collect::<Vec<_>>().join("\n")
        }
        _ => return Err("Unknown tool".into()),
    };
    if s.len() > MAX_OUT {
        let mut cut = MAX_OUT;
        while !s.is_char_boundary(cut) { cut -= 1; }
        s.truncate(cut);
        s.push_str("\n[truncated]");
    }
    Ok(s)
}

fn dispatch(request: Value) -> Option<Value> {
    let id = request.get("id").cloned();
    let method = request.get("method").and_then(Value::as_str);
    if request.get("jsonrpc").and_then(Value::as_str) != Some("2.0") || method.is_none() {
        return Some(error(Value::Null, -32600, "Invalid Request"));
    }
    let id = id?;
    let result = match method.unwrap() {
        "initialize" => {
            let v = request.pointer("/params/protocolVersion").and_then(Value::as_str);
            let v = match v {
                Some(v @ ("2024-11-05" | "2025-03-26" | "2025-06-18")) => v,
                Some(_) => "2025-06-18",
                None => return Some(error(id, -32602, "protocolVersion is required")),
            };
            json!({"protocolVersion": v, "capabilities": {"tools": {}},
                "serverInfo": {"name": "pdfox", "version": env!("CARGO_PKG_VERSION")},
                "instructions": "Read-only PDF tools: info, text, markdown, html, search. Pages are zero-based."})
        }
        "ping" => json!({}),
        "tools/list" => json!({"tools": tools()}),
        "tools/call" => {
            let Some(name) = request.pointer("/params/name").and_then(Value::as_str) else {
                return Some(error(id, -32602, "name is required"));
            };
            let args = request.pointer("/params/arguments").cloned().unwrap_or(json!({}));
            match call(name, &args) {
                Ok(t) => json!({"content": [{"type": "text", "text": t}], "isError": false}),
                Err(m) if m == "Unknown tool" => return Some(error(id, -32602, &m)),
                Err(m) => json!({"content": [{"type": "text", "text": m}], "isError": true}),
            }
        }
        _ => return Some(error(id, -32601, "Method not found")),
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

pub fn serve(input: impl Read, mut output: impl Write) -> io::Result<()> {
    let mut input = BufReader::new(input);
    loop {
        let mut line = Vec::new();
        let n = input.by_ref().take(MAX_MESSAGE_BYTES + 1).read_until(b'\n', &mut line)?;
        if n == 0 { return Ok(()); }
        if n as u64 > MAX_MESSAGE_BYTES {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "MCP message exceeds 64 KiB"));
        }
        let resp = match serde_json::from_slice(&line) {
            Ok(r) => dispatch(r),
            Err(_) => Some(error(Value::Null, -32700, "Parse error")),
        };
        if let Some(r) = resp {
            serde_json::to_writer(&mut output, &r).map_err(io::Error::other)?;
            output.write_all(b"\n")?;
            output.flush()?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lists_tools() {
        let r = dispatch(json!({"jsonrpc":"2.0","id":1,"method":"tools/list"})).unwrap();
        assert_eq!(r["result"]["tools"].as_array().unwrap().len(), 5);
    }
    #[test]
    fn missing_file_is_tool_error() {
        let r = dispatch(json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":"pdf_info","arguments":{"path":"/nonexistent.pdf"}}})).unwrap();
        assert_eq!(r["result"]["isError"], true);
    }
}
