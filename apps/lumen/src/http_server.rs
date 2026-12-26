//! Minimal localhost OpenAI Responses API server backed by `LumenWorker`.
//!
//! Serves `POST /v1/responses` (streaming SSE and non-streaming JSON),
//! `GET /v1/models`, and `GET /healthz` on `127.0.0.1:11435` (overridable via
//! `LUMEN_HTTP_PORT`). Uses `trueos::tokio::net::TcpListener` on TRUEOS and
//! `std::net::TcpListener` on host so parity tests run without Tokio patches.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::engine::{ChatMessage, ChatRole, ResponsesStreamEvent, ResponsesTurnRequest, WorkerCommand};

pub const DEFAULT_HTTP_PORT: u16 = 11_435;
const MAX_REQUEST_BYTES: usize = 4 * 1024 * 1024;
const MAX_TOOL_DESCRIPTION_CHARS: usize = 160;
const MAX_TOOL_OUTPUT_CHARS: usize = 6_000;
const DEFAULT_MAX_OUTPUT_TOKENS: usize = 512;
const MODEL_ID: &str = "lfm2.5-350m";

const SSE_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(5);
const PROMPT_PREVIEW_CHARS: usize = 60;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn emit_api_log(log_tx: &Sender<String>, line: String) {
    #[cfg(any(target_os = "trueos", target_os = "zkvm"))]
    {
        let _ = trueos::logl::log_record(trueos::logl::level::INFO, "lumen-api", line.as_str());
    }
    let _ = log_tx.send(line);
}

fn in_progress_sse(resp_id: &str) -> String {
    sse_event(
        "response.in_progress",
        &json!({
            "type": "response.in_progress",
            "response": {"id": resp_id, "status": "in_progress"}
        }),
    )
}

fn sanitize_preview(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut count = 0usize;
    let mut truncated = false;
    let mut last_space = false;
    for ch in text.chars() {
        let normalized = if ch.is_control() || ch == '\r' || ch == '\n' || ch == '\t' {
            ' '
        } else {
            ch
        };
        if normalized == ' ' {
            if out.is_empty() || last_space {
                continue;
            }
            last_space = true;
        } else {
            last_space = false;
        }
        if count >= max_chars {
            truncated = true;
            break;
        }
        out.push(normalized);
        count += 1;
    }
    let trimmed = out.trim_end();
    if truncated {
        format!("{trimmed}...")
    } else {
        trimmed.to_string()
    }
}

pub fn configured_port() -> u16 {
    std::env::var("LUMEN_HTTP_PORT")
        .ok()
        .and_then(|raw| raw.trim().parse::<u16>().ok())
        .filter(|&port| port > 0)
        .unwrap_or(DEFAULT_HTTP_PORT)
}

pub struct LumenHttpServer {
    port: u16,
    shutdown: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl LumenHttpServer {
    pub fn start(
        worker_tx: Sender<WorkerCommand>,
        log_tx: Sender<String>,
        port: u16,
    ) -> Result<Self, String> {
        let shutdown = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = mpsc::channel::<Result<u16, String>>();
        let thread_shutdown = Arc::clone(&shutdown);

        let handle = thread::Builder::new()
            .name(String::from("lumen-http"))
            .spawn(move || {
                #[cfg(any(target_os = "trueos", target_os = "zkvm"))]
                run_trueos_server(worker_tx, log_tx, port, thread_shutdown, ready_tx);
                #[cfg(not(any(target_os = "trueos", target_os = "zkvm")))]
                run_host_server(worker_tx, log_tx, port, thread_shutdown, ready_tx);
            })
            .map_err(|error| format!("spawn lumen-http thread: {error}"))?;

        let bound_port = ready_rx
            .recv()
            .map_err(|_| String::from("lumen-http thread exited before binding"))??;

        Ok(Self {
            port: bound_port,
            shutdown,
            handle: Some(handle),
        })
    }

    pub const fn port(&self) -> u16 {
        self.port
    }

    pub fn shutdown(mut self) {
        self.shutdown.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for LumenHttpServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(any(target_os = "trueos", target_os = "zkvm"))]
fn run_trueos_server(
    worker_tx: Sender<WorkerCommand>,
    log_tx: Sender<String>,
    port: u16,
    shutdown: Arc<AtomicBool>,
    ready_tx: Sender<Result<u16, String>>,
) {
    let rt = match trueos::tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(error) => {
            let _ = ready_tx.send(Err(format!("build tokio runtime: {error}")));
            return;
        }
    };
    rt.block_on(async move {
        let listener = match trueos::tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
            Ok(listener) => listener,
            Err(error) => {
                let _ = ready_tx.send(Err(format!("bind 127.0.0.1:{port}: {error}")));
                return;
            }
        };
        let bound_port = listener.local_addr().map(|addr| addr.port()).unwrap_or(port);
        let _ = ready_tx.send(Ok(bound_port));

        while !shutdown.load(Ordering::Acquire) {
            let accept = trueos::tokio::time::timeout(
                Duration::from_millis(50),
                listener.accept(),
            )
            .await;
            let stream = match accept {
                Ok(Ok((stream, _))) => stream,
                Ok(Err(_)) => continue,
                Err(_) => continue,
            };
            let tx = worker_tx.clone();
            let ltx = log_tx.clone();
            let _ = trueos::tokio::spawn(async move {
                if let Err(error) = handle_trueos_connection(stream, tx, ltx.clone()).await {
                    emit_api_log(&ltx, format!("lumen-api: connection error: {error}"));
                }
            });
        }
    });
}

#[cfg(any(target_os = "trueos", target_os = "zkvm"))]
async fn handle_trueos_connection(
    mut stream: trueos::tokio::net::TcpStream,
    worker_tx: Sender<WorkerCommand>,
    log_tx: Sender<String>,
) -> Result<(), String> {
    use trueos::tokio::io::{AsyncReadExt, AsyncWriteExt};

    let req_seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    let header_end = loop {
        let n = stream
            .read(&mut buf)
            .await
            .map_err(|error| format!("req#{req_seq} read header: {error}"))?;
        if n == 0 {
            return Ok(());
        }
        raw.extend_from_slice(&buf[..n]);
        if raw.len() > MAX_REQUEST_BYTES {
            emit_api_log(
                &log_tx,
                format!("lumen-api: req#{req_seq} 413 header too large bytes={}", raw.len()),
            );
            let _ = write_trueos_simple(&mut stream, "413 Payload Too Large", "application/json", r#"{"error":"request too large"}"#).await;
            return Ok(());
        }
        if let Some(pos) = find_header_end(&raw) {
            break pos;
        }
    };

    let headers_str = String::from_utf8_lossy(&raw[..header_end]).into_owned();
    let (method, path, content_length, is_chunked) = parse_request_headers(&headers_str);
    while !is_chunked && raw.len() < header_end + content_length {
        let n = stream
            .read(&mut buf)
            .await
            .map_err(|error| format!("req#{req_seq} read body: {error}"))?;
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&buf[..n]);
        if raw.len() > MAX_REQUEST_BYTES {
            emit_api_log(
                &log_tx,
                format!("lumen-api: req#{req_seq} 413 body too large bytes={}", raw.len()),
            );
            let _ = write_trueos_simple(&mut stream, "413 Payload Too Large", "application/json", r#"{"error":"request too large"}"#).await;
            return Ok(());
        }
    }
    if is_chunked {
        while !chunked_complete(&raw[header_end..]) {
            let n = stream
                .read(&mut buf)
                .await
                .map_err(|error| format!("req#{req_seq} read chunked body: {error}"))?;
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&buf[..n]);
            if raw.len() > MAX_REQUEST_BYTES {
                emit_api_log(
                    &log_tx,
                    format!("lumen-api: req#{req_seq} 413 chunked body too large bytes={}", raw.len()),
                );
                let _ = write_trueos_simple(&mut stream, "413 Payload Too Large", "application/json", r#"{"error":"request too large"}"#).await;
                return Ok(());
            }
        }
    }

    let body = if is_chunked {
        decode_chunked_body(&raw[header_end..])
    } else {
        raw[header_end..raw.len().min(header_end + content_length)].to_vec()
    };

    let clean_path = path.split('?').next().unwrap_or(path.as_str());
    match (method.as_str(), clean_path) {
        ("GET", "/healthz") => {
            emit_api_log(&log_tx, format!("lumen-api: req#{req_seq} GET {clean_path}"));
            let payload = json!({"status": "ok", "model": MODEL_ID}).to_string();
            write_trueos_simple(&mut stream, "200 OK", "application/json", &payload).await?;
        }
        ("GET", "/v1/models") | ("GET", "/models") => {
            emit_api_log(&log_tx, format!("lumen-api: req#{req_seq} GET {clean_path}"));
            let payload = models_list_json();
            write_trueos_simple(&mut stream, "200 OK", "application/json", &payload).await?;
        }
        ("POST", "/v1/responses") | ("POST", "/responses") => {
            let (parsed_req, declared_tools, want_stream, summary) =
                match parse_responses_request(&body) {
                    Ok(parsed) => parsed,
                    Err(error) => {
                        emit_api_log(
                            &log_tx,
                            format!("lumen-api: req#{req_seq} 400 POST {clean_path}: {error}"),
                        );
                        let payload = json!({"error": {"message": error}}).to_string();
                        write_trueos_simple(&mut stream, "400 Bad Request", "application/json", &payload).await?;
                        return Ok(());
                    }
                };
            emit_api_log(
                &log_tx,
                format!(
                    "lumen-api: req#{req_seq} POST {clean_path} body={}B msgs={} (inst={}B dev={}B usr={}B asst={}B tool={}B) tools={}({}B) stream={} prompt=\"{}\"",
                    summary.body_bytes,
                    summary.msg_count,
                    summary.inst_bytes,
                    summary.dev_bytes,
                    summary.user_bytes,
                    summary.asst_bytes,
                    summary.tool_msg_bytes,
                    summary.tool_count,
                    summary.tools_bytes,
                    u8::from(want_stream),
                    summary.prompt_preview,
                ),
            );
            let cancel = Arc::new(AtomicBool::new(false));
            let (stream_tx, stream_rx) = mpsc::channel();
            if worker_tx
                .send(WorkerCommand::RunResponses(ResponsesTurnRequest {
                    messages: parsed_req.messages,
                    max_output_tokens: parsed_req.max_output_tokens,
                    stream_tx,
                    cancel: Arc::clone(&cancel),
                }))
                .is_err()
            {
                emit_api_log(
                    &log_tx,
                    format!("lumen-api: req#{req_seq} 503 lumen worker unavailable"),
                );
                let payload = json!({"error": {"message": "lumen worker unavailable"}}).to_string();
                write_trueos_simple(&mut stream, "503 Service Unavailable", "application/json", &payload).await?;
                return Ok(());
            }
            let turn_start = Instant::now();
            let mut last_heartbeat = Instant::now();
            let resp_id = next_id("resp");
            if want_stream {
                let header = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
                if let Err(error) = stream.write_all(header.as_bytes()).await {
                    cancel.store(true, Ordering::Release);
                    emit_api_log(
                        &log_tx,
                        format!("lumen-api: req#{req_seq} client disconnected writing headers: {error}"),
                    );
                    return Ok(());
                }
                if let Err(error) = stream.flush().await {
                    cancel.store(true, Ordering::Release);
                    emit_api_log(
                        &log_tx,
                        format!("lumen-api: req#{req_seq} client disconnected flushing headers: {error}"),
                    );
                    return Ok(());
                }
                if write_trueos_chunk(
                    &mut stream,
                    &sse_event("response.created", &json!({"type": "response.created", "response": {"id": resp_id, "status": "in_progress"}})),
                )
                .await
                .is_err()
                {
                    cancel.store(true, Ordering::Release);
                    emit_api_log(
                        &log_tx,
                        format!("lumen-api: req#{req_seq} client disconnected on response.created"),
                    );
                    return Ok(());
                }
                last_heartbeat = Instant::now();
                loop {
                    match stream_rx.try_recv() {
                        Ok(ResponsesStreamEvent::Started {
                            input_tokens,
                            cached_tokens,
                            raw_tokens,
                        }) => {
                            let uncached = input_tokens.saturating_sub(cached_tokens);
                            emit_api_log(
                                &log_tx,
                                format!(
                                    "lumen-api: req#{req_seq} prefill 0/{uncached} (in={input_tokens} cached={cached_tokens} raw={raw_tokens})"
                                ),
                            );
                        }
                        Ok(ResponsesStreamEvent::PrefillProgress {
                            done,
                            total,
                            elapsed_ms,
                        }) => {
                            let elapsed_s = elapsed_ms as f64 / 1000.0;
                            let tps = done as f64 / (elapsed_ms.max(1) as f64 / 1000.0);
                            emit_api_log(
                                &log_tx,
                                format!(
                                    "lumen-api: req#{req_seq} prefill {done}/{total} ({tps:.1} tok/s, {elapsed_s:.1}s)"
                                ),
                            );
                            if write_trueos_chunk(&mut stream, &in_progress_sse(&resp_id))
                                .await
                                .is_err()
                            {
                                cancel.store(true, Ordering::Release);
                                emit_api_log(
                                    &log_tx,
                                    format!("lumen-api: req#{req_seq} client disconnected during prefill"),
                                );
                                return Ok(());
                            }
                            last_heartbeat = Instant::now();
                        }
                        Ok(ResponsesStreamEvent::TextDelta(delta)) => {
                            if write_trueos_chunk(
                                &mut stream,
                                &sse_event("response.output_text.delta", &json!({"type": "response.output_text.delta", "delta": delta})),
                            )
                            .await
                            .is_err()
                            {
                                cancel.store(true, Ordering::Release);
                                emit_api_log(
                                    &log_tx,
                                    format!("lumen-api: req#{req_seq} client disconnected during stream"),
                                );
                                return Ok(());
                            }
                            last_heartbeat = Instant::now();
                        }
                        Ok(ResponsesStreamEvent::Completed {
                            full_text,
                            is_tool_call,
                            input_tokens,
                            cached_tokens,
                            output_tokens,
                        }) => {
                            let total_ms = u64::try_from(turn_start.elapsed().as_millis()).unwrap_or(u64::MAX);
                            emit_api_log(
                                &log_tx,
                                format!(
                                    "lumen-api: req#{req_seq} done in={input_tokens} cached={cached_tokens} out={output_tokens} total={total_ms}ms tool={}",
                                    u8::from(is_tool_call)
                                ),
                            );
                            let item = build_output_item(&full_text, is_tool_call, &declared_tools);
                            write_trueos_chunk(
                                &mut stream,
                                &sse_event("response.output_item.done", &json!({"type": "response.output_item.done", "item": item})),
                            )
                            .await?;
                            write_trueos_chunk(
                                &mut stream,
                                &sse_event("response.completed", &completed_payload(&resp_id, input_tokens, cached_tokens, output_tokens)),
                            )
                            .await?;
                            break;
                        }
                        Ok(ResponsesStreamEvent::Error(error)) => {
                            emit_api_log(
                                &log_tx,
                                format!("lumen-api: req#{req_seq} error: {error}"),
                            );
                            let _ = write_trueos_chunk(
                                &mut stream,
                                &sse_event("error", &json!({"type": "error", "error": {"message": error}})),
                            )
                            .await;
                            break;
                        }
                        Err(mpsc::TryRecvError::Empty) => {
                            if last_heartbeat.elapsed() >= SSE_HEARTBEAT_INTERVAL {
                                last_heartbeat = Instant::now();
                                if write_trueos_chunk(&mut stream, &in_progress_sse(&resp_id))
                                    .await
                                    .is_err()
                                {
                                    cancel.store(true, Ordering::Release);
                                    emit_api_log(
                                        &log_tx,
                                        format!("lumen-api: req#{req_seq} client disconnected while waiting"),
                                    );
                                    return Ok(());
                                }
                            }
                            trueos::tokio::time::sleep(Duration::from_millis(5)).await;
                        }
                        Err(mpsc::TryRecvError::Disconnected) => {
                            emit_api_log(
                                &log_tx,
                                format!("lumen-api: req#{req_seq} error: worker stream closed"),
                            );
                            let _ = write_trueos_chunk(
                                &mut stream,
                                &sse_event("error", &json!({"type": "error", "error": {"message": "worker stream closed"}})),
                            )
                            .await;
                            break;
                        }
                    }
                }
                stream.write_all(b"0\r\n\r\n").await.map_err(|e| format!("write sse end: {e}"))?;
                stream.flush().await.map_err(|e| format!("flush sse end: {e}"))?;
            } else {
                let mut err_msg = None;
                let mut done = None;
                loop {
                    match stream_rx.try_recv() {
                        Ok(ResponsesStreamEvent::Started {
                            input_tokens,
                            cached_tokens,
                            raw_tokens,
                        }) => {
                            let uncached = input_tokens.saturating_sub(cached_tokens);
                            emit_api_log(
                                &log_tx,
                                format!(
                                    "lumen-api: req#{req_seq} prefill 0/{uncached} (in={input_tokens} cached={cached_tokens} raw={raw_tokens})"
                                ),
                            );
                        }
                        Ok(ResponsesStreamEvent::PrefillProgress {
                            done,
                            total,
                            elapsed_ms,
                        }) => {
                            let elapsed_s = elapsed_ms as f64 / 1000.0;
                            let tps = done as f64 / (elapsed_ms.max(1) as f64 / 1000.0);
                            emit_api_log(
                                &log_tx,
                                format!(
                                    "lumen-api: req#{req_seq} prefill {done}/{total} ({tps:.1} tok/s, {elapsed_s:.1}s)"
                                ),
                            );
                        }
                        Ok(ResponsesStreamEvent::Completed {
                            full_text,
                            is_tool_call,
                            input_tokens,
                            cached_tokens,
                            output_tokens,
                        }) => {
                            let total_ms = u64::try_from(turn_start.elapsed().as_millis()).unwrap_or(u64::MAX);
                            emit_api_log(
                                &log_tx,
                                format!(
                                    "lumen-api: req#{req_seq} done in={input_tokens} cached={cached_tokens} out={output_tokens} total={total_ms}ms tool={}",
                                    u8::from(is_tool_call)
                                ),
                            );
                            done = Some((full_text, is_tool_call, input_tokens, cached_tokens, output_tokens));
                            break;
                        }
                        Ok(ResponsesStreamEvent::Error(error)) => {
                            emit_api_log(
                                &log_tx,
                                format!("lumen-api: req#{req_seq} error: {error}"),
                            );
                            err_msg = Some(error);
                            break;
                        }
                        Ok(_) => {}
                        Err(mpsc::TryRecvError::Empty) => {
                            trueos::tokio::time::sleep(Duration::from_millis(5)).await;
                        }
                        Err(mpsc::TryRecvError::Disconnected) => {
                            emit_api_log(
                                &log_tx,
                                format!("lumen-api: req#{req_seq} error: worker stream closed"),
                            );
                            err_msg = Some(String::from("worker stream closed"));
                            break;
                        }
                    }
                }
                if let Some((full_text, is_tool_call, input_tokens, cached_tokens, output_tokens)) = done {
                    let payload = non_streaming_response(&resp_id, &full_text, is_tool_call, &declared_tools, input_tokens, cached_tokens, output_tokens);
                    write_trueos_simple(&mut stream, "200 OK", "application/json", &payload).await?;
                } else {
                    let payload = json!({"error": {"message": err_msg.unwrap_or_default()}}).to_string();
                    write_trueos_simple(&mut stream, "500 Internal Server Error", "application/json", &payload).await?;
                }
            }
        }
        _ => {
            emit_api_log(
                &log_tx,
                format!("lumen-api: req#{req_seq} 404 {method} {clean_path}"),
            );
            write_trueos_simple(&mut stream, "404 Not Found", "application/json", r#"{"error":"not found"}"#).await?;
        }
    }
    Ok(())
}

#[cfg(any(target_os = "trueos", target_os = "zkvm"))]
async fn write_trueos_simple(
    stream: &mut trueos::tokio::net::TcpStream,
    status: &str,
    content_type: &str,
    body: &str,
) -> Result<(), String> {
    use trueos::tokio::io::AsyncWriteExt;
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(resp.as_bytes()).await.map_err(|e| format!("write resp: {e}"))?;
    stream.flush().await.map_err(|e| format!("flush resp: {e}"))
}

#[cfg(any(target_os = "trueos", target_os = "zkvm"))]
async fn write_trueos_chunk(
    stream: &mut trueos::tokio::net::TcpStream,
    data: &str,
) -> Result<(), String> {
    use trueos::tokio::io::AsyncWriteExt;
    let chunk = format!("{:x}\r\n{data}\r\n", data.len());
    stream.write_all(chunk.as_bytes()).await.map_err(|e| format!("write chunk: {e}"))?;
    stream.flush().await.map_err(|e| format!("flush chunk: {e}"))
}

#[cfg(not(any(target_os = "trueos", target_os = "zkvm")))]
fn run_host_server(
    worker_tx: Sender<WorkerCommand>,
    log_tx: Sender<String>,
    port: u16,
    shutdown: Arc<AtomicBool>,
    ready_tx: Sender<Result<u16, String>>,
) {
    use std::io;
    use std::net::TcpListener;

    let listener = match TcpListener::bind(("127.0.0.1", port)) {
        Ok(listener) => listener,
        Err(error) => {
            let _ = ready_tx.send(Err(format!("bind 127.0.0.1:{port}: {error}")));
            return;
        }
    };
    if let Err(error) = listener.set_nonblocking(true) {
        let _ = ready_tx.send(Err(format!("set_nonblocking: {error}")));
        return;
    }
    let bound_port = listener.local_addr().map(|addr| addr.port()).unwrap_or(port);
    let _ = ready_tx.send(Ok(bound_port));

    while !shutdown.load(Ordering::Acquire) {
        match listener.accept() {
            Ok((stream, _)) => {
                let tx = worker_tx.clone();
                let ltx = log_tx.clone();
                let _ = thread::spawn(move || {
                    if let Err(error) = handle_host_connection(stream, tx, ltx.clone()) {
                        emit_api_log(&ltx, format!("lumen-api: connection error: {error}"));
                    }
                });
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

#[cfg(not(any(target_os = "trueos", target_os = "zkvm")))]
fn handle_host_connection(
    mut stream: std::net::TcpStream,
    worker_tx: Sender<WorkerCommand>,
    log_tx: Sender<String>,
) -> Result<(), String> {
    use std::io::{Read, Write};

    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));

    let req_seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut buf).map_err(|e| format!("req#{req_seq} read header: {e}"))?;
        if n == 0 {
            return Ok(());
        }
        raw.extend_from_slice(&buf[..n]);
        if let Some(pos) = find_header_end(&raw) {
            break pos;
        }
    };
    let headers_str = String::from_utf8_lossy(&raw[..header_end]).into_owned();
    let (method, path, content_length, is_chunked) = parse_request_headers(&headers_str);
    while !is_chunked && raw.len() < header_end + content_length {
        let n = stream.read(&mut buf).map_err(|e| format!("req#{req_seq} read body: {e}"))?;
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&buf[..n]);
    }
    if is_chunked {
        while !chunked_complete(&raw[header_end..]) {
            let n = stream.read(&mut buf).map_err(|e| format!("req#{req_seq} read chunked: {e}"))?;
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&buf[..n]);
        }
    }
    let body = if is_chunked {
        decode_chunked_body(&raw[header_end..])
    } else {
        raw[header_end..raw.len().min(header_end + content_length)].to_vec()
    };

    let clean_path = path.split('?').next().unwrap_or(path.as_str());
    match (method.as_str(), clean_path) {
        ("GET", "/healthz") => {
            emit_api_log(&log_tx, format!("lumen-api: req#{req_seq} GET {clean_path}"));
            let payload = json!({"status": "ok", "model": MODEL_ID}).to_string();
            write_host_simple(&mut stream, "200 OK", "application/json", &payload)?;
        }
        ("GET", "/v1/models") | ("GET", "/models") => {
            emit_api_log(&log_tx, format!("lumen-api: req#{req_seq} GET {clean_path}"));
            let payload = models_list_json();
            write_host_simple(&mut stream, "200 OK", "application/json", &payload)?;
        }
        ("POST", "/v1/responses") | ("POST", "/responses") => {
            let (parsed_req, declared_tools, want_stream, summary) =
                match parse_responses_request(&body) {
                    Ok(parsed) => parsed,
                    Err(error) => {
                        emit_api_log(
                            &log_tx,
                            format!("lumen-api: req#{req_seq} 400 POST {clean_path}: {error}"),
                        );
                        let payload = json!({"error": {"message": error}}).to_string();
                        write_host_simple(&mut stream, "400 Bad Request", "application/json", &payload)?;
                        return Ok(());
                    }
                };
            emit_api_log(
                &log_tx,
                format!(
                    "lumen-api: req#{req_seq} POST {clean_path} body={}B msgs={} (inst={}B dev={}B usr={}B asst={}B tool={}B) tools={}({}B) stream={} prompt=\"{}\"",
                    summary.body_bytes,
                    summary.msg_count,
                    summary.inst_bytes,
                    summary.dev_bytes,
                    summary.user_bytes,
                    summary.asst_bytes,
                    summary.tool_msg_bytes,
                    summary.tool_count,
                    summary.tools_bytes,
                    u8::from(want_stream),
                    summary.prompt_preview,
                ),
            );
            let cancel = Arc::new(AtomicBool::new(false));
            let (stream_tx, stream_rx) = mpsc::channel();
            if worker_tx
                .send(WorkerCommand::RunResponses(ResponsesTurnRequest {
                    messages: parsed_req.messages,
                    max_output_tokens: parsed_req.max_output_tokens,
                    stream_tx,
                    cancel: Arc::clone(&cancel),
                }))
                .is_err()
            {
                emit_api_log(
                    &log_tx,
                    format!("lumen-api: req#{req_seq} 503 lumen worker unavailable"),
                );
                let payload = json!({"error": {"message": "lumen worker unavailable"}}).to_string();
                write_host_simple(&mut stream, "503 Service Unavailable", "application/json", &payload)?;
                return Ok(());
            }
            let turn_start = Instant::now();
            let resp_id = next_id("resp");
            if want_stream {
                let header = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
                if let Err(error) = stream.write_all(header.as_bytes()).and_then(|()| stream.flush()) {
                    cancel.store(true, Ordering::Release);
                    emit_api_log(
                        &log_tx,
                        format!("lumen-api: req#{req_seq} client disconnected writing headers: {error}"),
                    );
                    return Ok(());
                }
                if write_host_chunk(
                    &mut stream,
                    &sse_event("response.created", &json!({"type": "response.created", "response": {"id": resp_id, "status": "in_progress"}})),
                )
                .is_err()
                {
                    cancel.store(true, Ordering::Release);
                    emit_api_log(
                        &log_tx,
                        format!("lumen-api: req#{req_seq} client disconnected on response.created"),
                    );
                    return Ok(());
                }
                loop {
                    match stream_rx.recv_timeout(SSE_HEARTBEAT_INTERVAL) {
                        Ok(ResponsesStreamEvent::Started {
                            input_tokens,
                            cached_tokens,
                            raw_tokens,
                        }) => {
                            let uncached = input_tokens.saturating_sub(cached_tokens);
                            emit_api_log(
                                &log_tx,
                                format!(
                                    "lumen-api: req#{req_seq} prefill 0/{uncached} (in={input_tokens} cached={cached_tokens} raw={raw_tokens})"
                                ),
                            );
                        }
                        Ok(ResponsesStreamEvent::PrefillProgress {
                            done,
                            total,
                            elapsed_ms,
                        }) => {
                            let elapsed_s = elapsed_ms as f64 / 1000.0;
                            let tps = done as f64 / (elapsed_ms.max(1) as f64 / 1000.0);
                            emit_api_log(
                                &log_tx,
                                format!(
                                    "lumen-api: req#{req_seq} prefill {done}/{total} ({tps:.1} tok/s, {elapsed_s:.1}s)"
                                ),
                            );
                            if write_host_chunk(&mut stream, &in_progress_sse(&resp_id)).is_err() {
                                cancel.store(true, Ordering::Release);
                                emit_api_log(
                                    &log_tx,
                                    format!("lumen-api: req#{req_seq} client disconnected during prefill"),
                                );
                                return Ok(());
                            }
                        }
                        Ok(ResponsesStreamEvent::TextDelta(delta)) => {
                            if write_host_chunk(
                                &mut stream,
                                &sse_event("response.output_text.delta", &json!({"type": "response.output_text.delta", "delta": delta})),
                            )
                            .is_err()
                            {
                                cancel.store(true, Ordering::Release);
                                emit_api_log(
                                    &log_tx,
                                    format!("lumen-api: req#{req_seq} client disconnected during stream"),
                                );
                                return Ok(());
                            }
                        }
                        Ok(ResponsesStreamEvent::Completed {
                            full_text,
                            is_tool_call,
                            input_tokens,
                            cached_tokens,
                            output_tokens,
                        }) => {
                            let total_ms = u64::try_from(turn_start.elapsed().as_millis()).unwrap_or(u64::MAX);
                            emit_api_log(
                                &log_tx,
                                format!(
                                    "lumen-api: req#{req_seq} done in={input_tokens} cached={cached_tokens} out={output_tokens} total={total_ms}ms tool={}",
                                    u8::from(is_tool_call)
                                ),
                            );
                            let item = build_output_item(&full_text, is_tool_call, &declared_tools);
                            write_host_chunk(
                                &mut stream,
                                &sse_event("response.output_item.done", &json!({"type": "response.output_item.done", "item": item})),
                            )?;
                            write_host_chunk(
                                &mut stream,
                                &sse_event("response.completed", &completed_payload(&resp_id, input_tokens, cached_tokens, output_tokens)),
                            )?;
                            break;
                        }
                        Ok(ResponsesStreamEvent::Error(error)) => {
                            emit_api_log(
                                &log_tx,
                                format!("lumen-api: req#{req_seq} error: {error}"),
                            );
                            let _ = write_host_chunk(
                                &mut stream,
                                &sse_event("error", &json!({"type": "error", "error": {"message": error}})),
                            );
                            break;
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            if write_host_chunk(&mut stream, &in_progress_sse(&resp_id)).is_err() {
                                cancel.store(true, Ordering::Release);
                                emit_api_log(
                                    &log_tx,
                                    format!("lumen-api: req#{req_seq} client disconnected while waiting"),
                                );
                                return Ok(());
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => {
                            emit_api_log(
                                &log_tx,
                                format!("lumen-api: req#{req_seq} error: worker stream closed"),
                            );
                            let _ = write_host_chunk(
                                &mut stream,
                                &sse_event("error", &json!({"type": "error", "error": {"message": "worker stream closed"}})),
                            );
                            break;
                        }
                    }
                }
                stream.write_all(b"0\r\n\r\n").map_err(|e| format!("write sse end: {e}"))?;
                stream.flush().map_err(|e| format!("flush sse end: {e}"))?;
            } else {
                let mut err_msg = None;
                let mut done = None;
                while let Ok(evt) = stream_rx.recv() {
                    match evt {
                        ResponsesStreamEvent::Started {
                            input_tokens,
                            cached_tokens,
                            raw_tokens,
                        } => {
                            let uncached = input_tokens.saturating_sub(cached_tokens);
                            emit_api_log(
                                &log_tx,
                                format!(
                                    "lumen-api: req#{req_seq} prefill 0/{uncached} (in={input_tokens} cached={cached_tokens} raw={raw_tokens})"
                                ),
                            );
                        }
                        ResponsesStreamEvent::PrefillProgress {
                            done,
                            total,
                            elapsed_ms,
                        } => {
                            let elapsed_s = elapsed_ms as f64 / 1000.0;
                            let tps = done as f64 / (elapsed_ms.max(1) as f64 / 1000.0);
                            emit_api_log(
                                &log_tx,
                                format!(
                                    "lumen-api: req#{req_seq} prefill {done}/{total} ({tps:.1} tok/s, {elapsed_s:.1}s)"
                                ),
                            );
                        }
                        ResponsesStreamEvent::Completed {
                            full_text,
                            is_tool_call,
                            input_tokens,
                            cached_tokens,
                            output_tokens,
                        } => {
                            let total_ms = u64::try_from(turn_start.elapsed().as_millis()).unwrap_or(u64::MAX);
                            emit_api_log(
                                &log_tx,
                                format!(
                                    "lumen-api: req#{req_seq} done in={input_tokens} cached={cached_tokens} out={output_tokens} total={total_ms}ms tool={}",
                                    u8::from(is_tool_call)
                                ),
                            );
                            done = Some((full_text, is_tool_call, input_tokens, cached_tokens, output_tokens));
                            break;
                        }
                        ResponsesStreamEvent::Error(error) => {
                            emit_api_log(
                                &log_tx,
                                format!("lumen-api: req#{req_seq} error: {error}"),
                            );
                            err_msg = Some(error);
                            break;
                        }
                        _ => {}
                    }
                }
                if let Some((full_text, is_tool_call, input_tokens, cached_tokens, output_tokens)) = done {
                    let payload = non_streaming_response(&resp_id, &full_text, is_tool_call, &declared_tools, input_tokens, cached_tokens, output_tokens);
                    write_host_simple(&mut stream, "200 OK", "application/json", &payload)?;
                } else {
                    let payload = json!({"error": {"message": err_msg.unwrap_or_default()}}).to_string();
                    write_host_simple(&mut stream, "500 Internal Server Error", "application/json", &payload)?;
                }
            }
        }
        _ => {
            emit_api_log(
                &log_tx,
                format!("lumen-api: req#{req_seq} 404 {method} {clean_path}"),
            );
            write_host_simple(&mut stream, "404 Not Found", "application/json", r#"{"error":"not found"}"#)?;
        }
    }
    Ok(())
}

#[cfg(not(any(target_os = "trueos", target_os = "zkvm")))]
fn write_host_simple(
    stream: &mut std::net::TcpStream,
    status: &str,
    content_type: &str,
    body: &str,
) -> Result<(), String> {
    use std::io::Write;
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(resp.as_bytes()).map_err(|e| format!("write resp: {e}"))?;
    stream.flush().map_err(|e| format!("flush resp: {e}"))
}

#[cfg(not(any(target_os = "trueos", target_os = "zkvm")))]
fn write_host_chunk(stream: &mut std::net::TcpStream, data: &str) -> Result<(), String> {
    use std::io::Write;
    let chunk = format!("{:x}\r\n{data}\r\n", data.len());
    stream.write_all(chunk.as_bytes()).map_err(|e| format!("write chunk: {e}"))?;
    stream.flush().map_err(|e| format!("flush chunk: {e}"))
}

fn next_id(prefix: &str) -> String {
    let seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}_{seq}")
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n").map(|pos| pos + 4)
}

fn parse_request_headers(headers: &str) -> (String, String, usize, bool) {
    let mut lines = headers.lines();
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let path = parts.next().unwrap_or("/").to_string();
    let mut content_length = 0usize;
    let mut is_chunked = false;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                if let Ok(len) = value.trim().parse::<usize>() {
                    content_length = len;
                }
            } else if name.eq_ignore_ascii_case("transfer-encoding")
                && value.to_ascii_lowercase().contains("chunked")
            {
                is_chunked = true;
            }
        }
    }
    (method, path, content_length, is_chunked)
}

fn chunked_complete(buf: &[u8]) -> bool {
    buf.windows(5).any(|w| w == b"0\r\n\r\n")
}

fn decode_chunked_body(mut buf: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(pos) = buf.windows(2).position(|w| w == b"\r\n") {
        let size_line = String::from_utf8_lossy(&buf[..pos]);
        let size_str = size_line.split(';').next().unwrap_or("").trim();
        let Ok(size) = usize::from_str_radix(size_str, 16) else {
            break;
        };
        if size == 0 {
            break;
        }
        let start = pos + 2;
        let end = start + size;
        if end > buf.len() {
            break;
        }
        out.extend_from_slice(&buf[start..end]);
        buf = if end + 2 <= buf.len() {
            &buf[end + 2..]
        } else {
            &[]
        };
    }
    out
}

fn models_list_json() -> String {
    json!({
        "object": "list",
        "data": [{
            "id": MODEL_ID,
            "object": "model",
            "owned_by": "trueos-lumen"
        }]
    })
    .to_string()
}

fn sse_event(event_name: &str, payload: &Value) -> String {
    format!("event: {event_name}\ndata: {payload}\n\n")
}

fn completed_payload(
    resp_id: &str,
    input_tokens: usize,
    cached_tokens: usize,
    output_tokens: usize,
) -> Value {
    json!({
        "type": "response.completed",
        "response": {
            "id": resp_id,
            "status": "completed",
            "usage": {
                "input_tokens": input_tokens,
                "input_tokens_details": {
                    "cached_tokens": cached_tokens
                },
                "output_tokens": output_tokens,
                "output_tokens_details": {
                    "reasoning_tokens": 0
                },
                "total_tokens": input_tokens + output_tokens
            }
        }
    })
}

fn non_streaming_response(
    resp_id: &str,
    full_text: &str,
    is_tool_call: bool,
    declared_tools: &[String],
    input_tokens: usize,
    cached_tokens: usize,
    output_tokens: usize,
) -> String {
    let item = build_output_item(full_text, is_tool_call, declared_tools);
    json!({
        "id": resp_id,
        "object": "response",
        "status": "completed",
        "model": MODEL_ID,
        "output": [item],
        "usage": {
            "input_tokens": input_tokens,
            "input_tokens_details": { "cached_tokens": cached_tokens },
            "output_tokens": output_tokens,
            "output_tokens_details": { "reasoning_tokens": 0 },
            "total_tokens": input_tokens + output_tokens
        }
    })
    .to_string()
}

struct ParsedResponses {
    messages: Vec<ChatMessage>,
    max_output_tokens: usize,
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let truncated: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{truncated}...")
    } else {
        truncated
    }
}

fn extract_content_text(value: Option<&Value>) -> String {
    let Some(value) = value else {
        return String::new();
    };
    match value {
        Value::String(s) => s.clone(),
        Value::Array(items) => {
            let mut parts = Vec::new();
            for item in items {
                if let Some(text) = item.get("text").and_then(Value::as_str) {
                    parts.push(text.to_string());
                } else if let Some(s) = item.as_str() {
                    parts.push(s.to_string());
                }
            }
            parts.join("\n")
        }
        other => other.to_string(),
    }
}

struct RequestSummary {
    body_bytes: usize,
    msg_count: usize,
    inst_bytes: usize,
    dev_bytes: usize,
    user_bytes: usize,
    asst_bytes: usize,
    tool_msg_bytes: usize,
    tool_count: usize,
    tools_bytes: usize,
    prompt_preview: String,
}

fn parse_responses_request(
    body: &[u8],
) -> Result<(ParsedResponses, Vec<String>, bool, RequestSummary), String> {
    let root: Value =
        serde_json::from_slice(body).map_err(|error| format!("invalid JSON: {error}"))?;
    let want_stream = root.get("stream").and_then(Value::as_bool).unwrap_or(true);
    let max_output_tokens = root
        .get("max_output_tokens")
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or(DEFAULT_MAX_OUTPUT_TOKENS)
        .clamp(1, 1_024);

    let mut inst_bytes = 0usize;
    let mut dev_bytes = 0usize;
    let mut user_bytes = 0usize;
    let mut asst_bytes = 0usize;
    let mut tool_msg_bytes = 0usize;
    let mut last_user_prompt = String::new();

    let mut system_parts = Vec::new();
    if let Some(inst) = root.get("instructions").and_then(Value::as_str)
        && !inst.trim().is_empty()
    {
        let trimmed = inst.trim();
        inst_bytes = trimmed.len();
        system_parts.push(trimmed.to_string());
    }

    let mut declared_tools = Vec::new();
    let mut compact_tools_json = Vec::new();
    if let Some(tools) = root.get("tools").and_then(Value::as_array) {
        for tool in tools {
            let name = tool
                .get("name")
                .or_else(|| tool.get("function").and_then(|f| f.get("name")))
                .and_then(Value::as_str);
            let Some(name) = name else {
                continue;
            };
            declared_tools.push(name.to_string());
            let desc = tool
                .get("description")
                .or_else(|| tool.get("function").and_then(|f| f.get("description")))
                .and_then(Value::as_str)
                .unwrap_or("");
            let params = tool
                .get("parameters")
                .or_else(|| tool.get("function").and_then(|f| f.get("parameters")))
                .cloned()
                .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
            let desc_short = truncate_chars(desc, MAX_TOOL_DESCRIPTION_CHARS);
            let name_json = serde_json::to_string(name).unwrap_or_else(|_| "\"\"".into());
            let desc_json = serde_json::to_string(&desc_short).unwrap_or_else(|_| "\"\"".into());
            let params_json = format_compact_parameters(&params);
            compact_tools_json.push(format!(
                "{{\"type\":\"function\",\"function\":{{\"name\":{name_json},\"description\":{desc_json},\"strict\":true,\"parameters\":{params_json}}}}}"
            ));
        }
    }

    let mut convo = Vec::new();
    if let Some(input_str) = root.get("input").and_then(Value::as_str) {
        user_bytes += input_str.len();
        last_user_prompt = input_str.to_string();
        convo.push(ChatMessage {
            role: ChatRole::User,
            content: input_str.to_string(),
        });
    } else if let Some(items) = root.get("input").and_then(Value::as_array) {
        for item in items {
            let item_type = item.get("type").and_then(Value::as_str).unwrap_or("message");
            match item_type {
                "message" => {
                    let role = item.get("role").and_then(Value::as_str).unwrap_or("user");
                    let text = extract_content_text(item.get("content"));
                    if text.is_empty() {
                        continue;
                    }
                    match role {
                        "system" => {
                            inst_bytes += text.len();
                            system_parts.push(text);
                        }
                        "developer" => {
                            dev_bytes += text.len();
                            system_parts.push(text);
                        }
                        "assistant" => {
                            asst_bytes += text.len();
                            convo.push(ChatMessage {
                                role: ChatRole::Assistant,
                                content: text,
                            });
                        }
                        _ => {
                            user_bytes += text.len();
                            last_user_prompt = text.clone();
                            convo.push(ChatMessage {
                                role: ChatRole::User,
                                content: text,
                            });
                        }
                    }
                }
                "function_call" => {
                    let name = item.get("name").and_then(Value::as_str).unwrap_or("tool");
                    let args = item.get("arguments").and_then(Value::as_str).unwrap_or("{}");
                    let formatted = format!("<|tool_call_start|>[{name}({args})]<|tool_call_end|>");
                    asst_bytes += formatted.len();
                    convo.push(ChatMessage {
                        role: ChatRole::Assistant,
                        content: formatted,
                    });
                }
                "function_call_output" | "custom_tool_call_output" => {
                    let out_text = truncate_chars(
                        &extract_content_text(item.get("output")),
                        MAX_TOOL_OUTPUT_CHARS,
                    );
                    tool_msg_bytes += out_text.len();
                    convo.push(ChatMessage {
                        role: ChatRole::Tool,
                        content: out_text,
                    });
                }
                "custom_tool_call" => {
                    let name = item.get("name").and_then(Value::as_str).unwrap_or("tool");
                    let input = item.get("input").and_then(Value::as_str).unwrap_or("");
                    let formatted = format!("<|tool_call_start|>[{name}({input})]<|tool_call_end|>");
                    asst_bytes += formatted.len();
                    convo.push(ChatMessage {
                        role: ChatRole::Assistant,
                        content: formatted,
                    });
                }
                _ => {}
            }
        }
    }

    let tool_count = compact_tools_json.len();
    let mut tools_bytes = 0usize;
    if !compact_tools_json.is_empty() {
        let tools_json = format!("[{}]", compact_tools_json.join(","));
        tools_bytes = tools_json.len();
        system_parts.push(format!(
            "Only call tools using exactly <|tool_call_start|>[name(arguments)]<|tool_call_end|>, with no surrounding text. List of tools: {tools_json}\n"
        ));
    }

    let mut messages = Vec::with_capacity(convo.len() + usize::from(!system_parts.is_empty()));
    if !system_parts.is_empty() {
        messages.push(ChatMessage {
            role: ChatRole::System,
            content: system_parts.join(" "),
        });
    }
    messages.extend(convo);

    let summary = RequestSummary {
        body_bytes: body.len(),
        msg_count: messages.len(),
        inst_bytes,
        dev_bytes,
        user_bytes,
        asst_bytes,
        tool_msg_bytes,
        tool_count,
        tools_bytes,
        prompt_preview: sanitize_preview(&last_user_prompt, PROMPT_PREVIEW_CHARS),
    };

    Ok((
        ParsedResponses {
            messages,
            max_output_tokens,
        },
        declared_tools,
        want_stream,
        summary,
    ))
}

fn format_compact_parameters(params: &Value) -> String {
    let Some(obj) = params.as_object() else {
        return String::from("{\"type\":\"object\",\"properties\":{},\"required\":[],\"additionalProperties\":false}");
    };
    let type_json = obj
        .get("type")
        .and_then(|v| serde_json::to_string(v).ok())
        .unwrap_or_else(|| String::from("\"object\""));
    let props_json = obj
        .get("properties")
        .and_then(|v| serde_json::to_string(v).ok())
        .unwrap_or_else(|| String::from("{}"));
    let req_json = obj
        .get("required")
        .and_then(|v| serde_json::to_string(v).ok())
        .unwrap_or_else(|| String::from("[]"));
    let addl_json = obj
        .get("additionalProperties")
        .and_then(|v| serde_json::to_string(v).ok())
        .unwrap_or_else(|| String::from("false"));
    format!(
        "{{\"type\":{type_json},\"properties\":{props_json},\"required\":{req_json},\"additionalProperties\":{addl_json}}}"
    )
}

fn build_output_item(full_text: &str, is_tool_call: bool, declared_tools: &[String]) -> Value {
    if is_tool_call
        && let Some((name, arguments)) = parse_lfm_tool_call(full_text)
        && (declared_tools.is_empty() || declared_tools.iter().any(|t| t == &name))
    {
        return json!({
            "type": "function_call",
            "id": next_id("fc"),
            "status": "completed",
            "call_id": next_id("call"),
            "name": name,
            "arguments": arguments
        });
    }

    json!({
        "type": "message",
        "id": next_id("msg"),
        "status": "completed",
        "role": "assistant",
        "content": [{
            "type": "output_text",
            "text": full_text
        }]
    })
}

fn parse_lfm_tool_call(raw: &str) -> Option<(String, String)> {
    const START: &str = "<|tool_call_start|>";
    const END: &str = "<|tool_call_end|>";
    let trimmed = raw.trim();
    let after_start = trimmed.strip_prefix(START)?;
    let inner = after_start.strip_suffix(END).unwrap_or(after_start).trim();
    let bracket = inner.strip_prefix('[')?.strip_suffix(']')?.trim();
    let open = bracket.find('(')?;
    let close = bracket.rfind(')')?;
    if close <= open {
        return None;
    }
    let name = bracket[..open].trim();
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return None;
    }
    let args_raw = bracket[open + 1..close].trim();
    if args_raw.is_empty() {
        return Some((name.to_string(), String::from("{}")));
    }
    if let Ok(val) = serde_json::from_str::<Value>(args_raw)
        && val.is_object()
    {
        return Some((name.to_string(), val.to_string()));
    }
    // Parse Pythonic keyword arguments: key=value, key2="value2"
    let mut map = serde_json::Map::new();
    for pair in split_top_level_commas(args_raw) {
        let (key, val_raw) = pair.split_once('=')?;
        let key = key.trim().trim_matches('"').trim_matches('\'');
        if key.is_empty() {
            return None;
        }
        let val_str = val_raw.trim();
        let val = if let Ok(v) = serde_json::from_str::<Value>(val_str) {
            v
        } else if let Some(s) = val_str
            .strip_prefix('\'')
            .and_then(|s| s.strip_suffix('\''))
        {
            Value::String(s.to_string())
        } else if val_str.eq_ignore_ascii_case("true") {
            Value::Bool(true)
        } else if val_str.eq_ignore_ascii_case("false") {
            Value::Bool(false)
        } else if val_str.eq_ignore_ascii_case("none") || val_str.eq_ignore_ascii_case("null") {
            Value::Null
        } else {
            Value::String(val_str.to_string())
        };
        map.insert(key.to_string(), val);
    }
    Some((name.to_string(), Value::Object(map).to_string()))
}

fn split_top_level_commas(input: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut depth = 0usize;
    let mut in_quote: Option<char> = None;
    let mut escape = false;

    for (idx, ch) in input.char_indices() {
        if escape {
            escape = false;
            continue;
        }
        if let Some(q) = in_quote {
            if ch == '\\' {
                escape = true;
            } else if ch == q {
                in_quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => in_quote = Some(ch),
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(&input[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    if start < input.len() {
        parts.push(&input[start..]);
    }
    parts
}
