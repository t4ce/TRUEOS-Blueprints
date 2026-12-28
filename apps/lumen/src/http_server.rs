//! Localhost OpenAI Responses API server backed by `LumenWorker` using Axum.
//!
//! Serves `POST /v1/responses` (streaming SSE and non-streaming JSON),
//! `GET /v1/models`, and `GET /healthz` on `127.0.0.1:11435` (overridable via
//! `LUMEN_HTTP_PORT`).

use std::convert::Infallible;
use std::net::Ipv4Addr;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::thread;
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::StatusCode;
use axum::response::sse::Event;
use axum::response::{IntoResponse, Response, Sse};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_core::Stream;
use serde_json::{Value, json};
use tokio::sync::{mpsc as tokio_mpsc, oneshot};

use crate::engine::{
    ChatMessage, ChatRole, ResponsesStreamEvent, ResponsesTurnRequest, WorkerCommand,
};

pub const DEFAULT_HTTP_PORT: u16 = 11_435;
const MAX_REQUEST_BYTES: usize = 4 * 1024 * 1024;
const MAX_TOOL_DESCRIPTION_CHARS: usize = 160;
const MAX_TOOL_OUTPUT_CHARS: usize = 6_000;
const DEFAULT_MAX_OUTPUT_TOKENS: usize = 512;
const MODEL_ID: &str = "lfm2.5-350m";
const SSE_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(5);
const PROMPT_PREVIEW_CHARS: usize = 60;

const TOOL_PROMPT_STYLE_NAMES: &str = "names";
const TOOL_PROMPT_STYLE_NAME_DESC: &str = "name_desc";
const TOOL_PROMPT_STYLE_JSON: &str = "json";

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn emit_api_log(log_tx: &Sender<String>, line: String) {
    #[cfg(any(target_os = "trueos", target_os = "zkvm"))]
    {
        let _ = trueos::logl::log_record(trueos::logl::level::INFO, "lumen-api", line.as_str());
    }
    let _ = log_tx.send(line);
}

fn dump_responses_request(req_seq: u64, body: &[u8], log_tx: &Sender<String>) {
    let dir = crate::engine::model_root();
    let seq_path = dir.join(format!("responses_req_{req_seq}.json"));
    match std::fs::write(&seq_path, body) {
        Ok(()) => emit_api_log(
            log_tx,
            format!(
                "lumen-api: req#{req_seq} saved {} ({}B)",
                seq_path.display(),
                body.len()
            ),
        ),
        Err(error) => emit_api_log(
            log_tx,
            format!(
                "lumen-api: req#{req_seq} save failed {}: {error}",
                seq_path.display()
            ),
        ),
    }
    let latest_path = dir.join("last_responses_request.json");
    if let Err(error) = std::fs::write(&latest_path, body) {
        emit_api_log(
            log_tx,
            format!(
                "lumen-api: req#{req_seq} save failed {}: {error}",
                latest_path.display()
            ),
        );
    }
}

fn sse_event(event_name: &str, payload: &Value) -> Event {
    Event::default().event(event_name).data(payload.to_string())
}

fn in_progress_event(resp_id: &str) -> Event {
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

fn tool_prompt_style() -> &'static str {
    match std::env::var("LUMEN_TOOL_PROMPT_STYLE") {
        Ok(value) if value.trim() == TOOL_PROMPT_STYLE_NAMES => TOOL_PROMPT_STYLE_NAMES,
        Ok(value) if value.trim() == TOOL_PROMPT_STYLE_JSON => TOOL_PROMPT_STYLE_JSON,
        _ => TOOL_PROMPT_STYLE_JSON,
    }
}

#[derive(Clone)]
struct AppState {
    worker_tx: Sender<WorkerCommand>,
    log_tx: Sender<String>,
}

pub struct LumenHttpServer {
    port: u16,
    shutdown_tx: Option<oneshot::Sender<()>>,
    handle: Option<thread::JoinHandle<()>>,
}

impl LumenHttpServer {
    pub fn start(
        worker_tx: Sender<WorkerCommand>,
        log_tx: Sender<String>,
        port: u16,
    ) -> Result<Self, String> {
        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<u16, String>>();

        let handle = thread::Builder::new()
            .name(String::from("lumen-http"))
            .spawn(move || run_server(worker_tx, log_tx, port, shutdown_rx, ready_tx))
            .map_err(|error| format!("spawn lumen-http thread: {error}"))?;

        let bound_port = ready_rx
            .recv()
            .map_err(|_| String::from("lumen-http thread exited before binding"))??;

        Ok(Self {
            port: bound_port,
            shutdown_tx: Some(shutdown_tx),
            handle: Some(handle),
        })
    }

    pub const fn port(&self) -> u16 {
        self.port
    }

    pub fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for LumenHttpServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn run_server(
    worker_tx: Sender<WorkerCommand>,
    log_tx: Sender<String>,
    port: u16,
    shutdown_rx: oneshot::Receiver<()>,
    ready_tx: Sender<Result<u16, String>>,
) {
    let rt = match tokio::runtime::Builder::new_current_thread()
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
        let listener = match tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await {
            Ok(listener) => listener,
            Err(error) => {
                let _ = ready_tx.send(Err(format!("bind 127.0.0.1:{port}: {error}")));
                return;
            }
        };
        let bound_port = listener.local_addr().map(|addr| addr.port()).unwrap_or(port);
        let _ = ready_tx.send(Ok(bound_port));

        let app = Router::new()
            .route("/healthz", get(handle_healthz))
            .route("/v1/models", get(handle_models))
            .route("/models", get(handle_models))
            .route("/v1/responses", post(handle_responses))
            .route("/responses", post(handle_responses))
            .layer(DefaultBodyLimit::max(MAX_REQUEST_BYTES))
            .with_state(AppState {
                worker_tx,
                log_tx: log_tx.clone(),
            });

        if let Err(error) = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = shutdown_rx.await;
            })
            .await
        {
            emit_api_log(&log_tx, format!("lumen-api: server exited: {error}"));
        }
    });
}

async fn handle_healthz(State(state): State<AppState>) -> Json<Value> {
    let req_seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    emit_api_log(
        &state.log_tx,
        format!("lumen-api: req#{req_seq} GET /healthz"),
    );
    Json(json!({"status": "ok", "model": MODEL_ID}))
}

async fn handle_models(State(state): State<AppState>) -> Json<Value> {
    let req_seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    emit_api_log(
        &state.log_tx,
        format!("lumen-api: req#{req_seq} GET /v1/models"),
    );
    Json(models_list_value())
}

struct SseChannelStream {
    rx: tokio_mpsc::Receiver<Result<Event, Infallible>>,
    cancel: Arc<AtomicBool>,
    log_tx: Sender<String>,
    req_seq: u64,
    completed: Arc<AtomicBool>,
}

impl Stream for SseChannelStream {
    type Item = Result<Event, Infallible>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.rx.poll_recv(cx)
    }
}

impl Drop for SseChannelStream {
    fn drop(&mut self) {
        if !self.completed.load(Ordering::Acquire) {
            self.cancel.store(true, Ordering::Release);
            emit_api_log(
                &self.log_tx,
                format!("lumen-api: req#{} client disconnected", self.req_seq),
            );
        }
    }
}

async fn handle_responses(State(state): State<AppState>, body: Bytes) -> Response {
    let req_seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    dump_responses_request(req_seq, &body, &state.log_tx);
    let (parsed_req, declared_tools, want_stream, summary) = match parse_responses_request(&body) {
        Ok(parsed) => parsed,
        Err(error) => {
            emit_api_log(
                &state.log_tx,
                format!("lumen-api: req#{req_seq} 400 POST /v1/responses: {error}"),
            );
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": {"message": error}})),
            )
                .into_response();
        }
    };

    emit_api_log(
        &state.log_tx,
        format!(
            "lumen-api: req#{req_seq} POST /v1/responses body={}B msgs={} (inst={}B dev={}B system={}B dedup={}B usr={}B asst={}B tool={}B) tools={}({}B) stream={} prompt=\"{}\"",
            summary.body_bytes,
            summary.msg_count,
            summary.inst_bytes,
            summary.dev_bytes,
            summary.system_bytes,
            summary.deduped_system_bytes,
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
    if state
        .worker_tx
        .send(WorkerCommand::RunResponses(ResponsesTurnRequest {
            messages: parsed_req.messages,
            max_output_tokens: parsed_req.max_output_tokens,
            stream_tx,
            cancel: Arc::clone(&cancel),
        }))
        .is_err()
    {
        emit_api_log(
            &state.log_tx,
            format!("lumen-api: req#{req_seq} 503 lumen worker unavailable"),
        );
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error": {"message": "lumen worker unavailable"}})),
        )
            .into_response();
    }

    let turn_start = Instant::now();
    let resp_id = next_id("resp");
    let log_tx = state.log_tx.clone();

    if want_stream {
        let (tx, rx) = tokio_mpsc::channel::<Result<Event, Infallible>>(32);
        let completed = Arc::new(AtomicBool::new(false));
        let task_cancel = Arc::clone(&cancel);
        let task_completed = Arc::clone(&completed);
        let task_log_tx = log_tx.clone();

        tokio::spawn(async move {
            let mut last_heartbeat = Instant::now();
            if tx
                .send(Ok(sse_event(
                    "response.created",
                    &json!({
                        "type": "response.created",
                        "response": {"id": resp_id, "status": "in_progress"}
                    }),
                )))
                .await
                .is_err()
            {
                task_cancel.store(true, Ordering::Release);
                return;
            }
            loop {
                match stream_rx.try_recv() {
                    Ok(ResponsesStreamEvent::Started {
                        input_tokens,
                        cached_tokens,
                        raw_tokens,
                    }) => {
                        let uncached = input_tokens.saturating_sub(cached_tokens);
                        emit_api_log(
                            &task_log_tx,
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
                            &task_log_tx,
                            format!(
                                "lumen-api: req#{req_seq} prefill {done}/{total} ({tps:.1} tok/s, {elapsed_s:.1}s)"
                            ),
                        );
                        if tx.send(Ok(in_progress_event(&resp_id))).await.is_err() {
                            task_cancel.store(true, Ordering::Release);
                            break;
                        }
                        last_heartbeat = Instant::now();
                    }
                    Ok(ResponsesStreamEvent::TextDelta(delta)) => {
                        if tx
                            .send(Ok(sse_event(
                                "response.output_text.delta",
                                &json!({"type": "response.output_text.delta", "delta": delta}),
                            )))
                            .await
                            .is_err()
                        {
                            task_cancel.store(true, Ordering::Release);
                            break;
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
                        task_completed.store(true, Ordering::Release);
                        let total_ms =
                            u64::try_from(turn_start.elapsed().as_millis()).unwrap_or(u64::MAX);
                        emit_api_log(
                            &task_log_tx,
                            format!(
                                "lumen-api: req#{req_seq} done in={input_tokens} cached={cached_tokens} out={output_tokens} total={total_ms}ms tool={}",
                                u8::from(is_tool_call)
                            ),
                        );
                        for item in build_output_items(&full_text, is_tool_call, &declared_tools) {
                            if tx
                                .send(Ok(sse_event(
                                    "response.output_item.done",
                                    &json!({"type": "response.output_item.done", "item": item}),
                                )))
                                .await
                                .is_err()
                            {
                                break;
                            }
                        }
                        let _ = tx
                            .send(Ok(sse_event(
                                "response.completed",
                                &completed_payload(
                                    &resp_id,
                                    input_tokens,
                                    cached_tokens,
                                    output_tokens,
                                ),
                            )))
                            .await;
                        break;
                    }
                    Ok(ResponsesStreamEvent::Error(error)) => {
                        task_completed.store(true, Ordering::Release);
                        emit_api_log(
                            &task_log_tx,
                            format!("lumen-api: req#{req_seq} error: {error}"),
                        );
                        let _ = tx
                            .send(Ok(sse_event(
                                "error",
                                &json!({"type": "error", "error": {"message": error}}),
                            )))
                            .await;
                        break;
                    }
                    Err(mpsc::TryRecvError::Empty) => {
                        if tx.is_closed() {
                            task_cancel.store(true, Ordering::Release);
                            break;
                        }
                        if last_heartbeat.elapsed() >= SSE_HEARTBEAT_INTERVAL {
                            last_heartbeat = Instant::now();
                            if tx.send(Ok(in_progress_event(&resp_id))).await.is_err() {
                                task_cancel.store(true, Ordering::Release);
                                break;
                            }
                        }
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        task_completed.store(true, Ordering::Release);
                        emit_api_log(
                            &task_log_tx,
                            format!("lumen-api: req#{req_seq} error: worker stream closed"),
                        );
                        let _ = tx
                            .send(Ok(sse_event(
                                "error",
                                &json!({
                                    "type": "error",
                                    "error": {"message": "worker stream closed"}
                                }),
                            )))
                            .await;
                        break;
                    }
                }
            }
        });

        let stream = SseChannelStream {
            rx,
            cancel,
            log_tx,
            req_seq,
            completed,
        };
        Sse::new(stream).into_response()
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
                    let total_ms =
                        u64::try_from(turn_start.elapsed().as_millis()).unwrap_or(u64::MAX);
                    emit_api_log(
                        &log_tx,
                        format!(
                            "lumen-api: req#{req_seq} done in={input_tokens} cached={cached_tokens} out={output_tokens} total={total_ms}ms tool={}",
                            u8::from(is_tool_call)
                        ),
                    );
                    done = Some((
                        full_text,
                        is_tool_call,
                        input_tokens,
                        cached_tokens,
                        output_tokens,
                    ));
                    break;
                }
                Ok(ResponsesStreamEvent::Error(error)) => {
                    emit_api_log(&log_tx, format!("lumen-api: req#{req_seq} error: {error}"));
                    err_msg = Some(error);
                    break;
                }
                Ok(_) => {}
                Err(mpsc::TryRecvError::Empty) => {
                    tokio::time::sleep(Duration::from_millis(5)).await;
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
            (
                StatusCode::OK,
                Json(non_streaming_response_value(
                    &resp_id,
                    &full_text,
                    is_tool_call,
                    &declared_tools,
                    input_tokens,
                    cached_tokens,
                    output_tokens,
                )),
            )
                .into_response()
        } else {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": {"message": err_msg.unwrap_or_default()}})),
            )
                .into_response()
        }
    }
}

fn next_id(prefix: &str) -> String {
    let seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}_{seq}")
}

fn models_list_value() -> Value {
    json!({
        "object": "list",
        "data": [{
            "id": MODEL_ID,
            "object": "model",
            "owned_by": "trueos-lumen"
        }]
    })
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

fn non_streaming_response_value(
    resp_id: &str,
    full_text: &str,
    is_tool_call: bool,
    declared_tools: &[String],
    input_tokens: usize,
    cached_tokens: usize,
    output_tokens: usize,
) -> Value {
    let items = build_output_items(full_text, is_tool_call, declared_tools);
    json!({
        "id": resp_id,
        "object": "response",
        "status": "completed",
        "model": MODEL_ID,
        "output": items,
        "usage": {
            "input_tokens": input_tokens,
            "input_tokens_details": { "cached_tokens": cached_tokens },
            "output_tokens": output_tokens,
            "output_tokens_details": { "reasoning_tokens": 0 },
            "total_tokens": input_tokens + output_tokens
        }
    })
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

/// Drop byte-identical system/developer blocks so the leading prompt stays
/// stable across turns. Codex re-injects the same `<skills_instructions>` (and
/// other developer text) on every user turn; keeping only the first copy both
/// shrinks prefill and lets the persistent prefix cache hit instead of
/// recomputing the whole history.
fn dedupe_system_parts(parts: Vec<String>) -> Vec<String> {
    let mut kept: Vec<String> = Vec::with_capacity(parts.len());
    for part in parts {
        let trimmed = part.trim();
        if trimmed.is_empty()
            || trimmed.contains("<skills_instructions>")
            || kept.iter().any(|existing| existing == trimmed)
        {
            continue;
        }
        kept.push(trimmed.to_string());
    }
    kept
}

struct RequestSummary {
    body_bytes: usize,
    msg_count: usize,
    inst_bytes: usize,
    dev_bytes: usize,
    system_bytes: usize,
    deduped_system_bytes: usize,
    user_bytes: usize,
    asst_bytes: usize,
    tool_msg_bytes: usize,
    tool_count: usize,
    tools_bytes: usize,
    prompt_preview: String,
}

struct ToolEntry {
    name: String,
    desc: String,
    params_json: String,
}

fn collect_tool_entries(value: &Value, out: &mut Vec<ToolEntry>) {
    if value.get("type").and_then(Value::as_str) == Some("namespace") {
        if let Some(tools) = value.get("tools").and_then(Value::as_array) {
            for tool in tools {
                collect_tool_entries(tool, out);
            }
        }
        return;
    }

    let name = value
        .get("name")
        .or_else(|| value.get("function").and_then(|f| f.get("name")))
        .and_then(Value::as_str);
    let Some(name) = name else {
        return;
    };
    let desc = value
        .get("description")
        .or_else(|| value.get("function").and_then(|f| f.get("description")))
        .and_then(Value::as_str)
        .unwrap_or("");
    let params = value
        .get("parameters")
        .or_else(|| value.get("function").and_then(|f| f.get("parameters")))
        .cloned()
        .unwrap_or_else(|| json!({"type": "object", "properties": {}}));

    out.push(ToolEntry {
        name: name.to_string(),
        desc: truncate_chars(desc, MAX_TOOL_DESCRIPTION_CHARS),
        params_json: format_compact_parameters(&params),
    });
}

fn render_tool_prompt(entries: &[ToolEntry], style: &str) -> String {
    let parts = entries
        .iter()
        .map(|entry| {
            let name_json =
                serde_json::to_string(&entry.name).unwrap_or_else(|_| String::from("\"\""));
            match style {
                TOOL_PROMPT_STYLE_NAME_DESC => {
                    let desc_json = serde_json::to_string(&entry.desc)
                        .unwrap_or_else(|_| String::from("\"\""));
                    format!("{{\"name\":{name_json},\"description\":{desc_json}}}")
                }
                TOOL_PROMPT_STYLE_JSON => {
                    let desc_json = serde_json::to_string(&entry.desc)
                        .unwrap_or_else(|_| String::from("\"\""));
                    format!(
                        "{{\"type\":\"function\",\"function\":{{\"name\":{name_json},\"description\":{desc_json},\"parameters\":{}}}}}",
                        entry.params_json
                    )
                }
                _ => name_json,
            }
        })
        .collect::<Vec<_>>();
    format!("[{}]", parts.join(","))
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

    let mut tool_entries = Vec::new();
    if let Some(tools) = root.get("tools").and_then(Value::as_array) {
        for tool in tools {
            collect_tool_entries(tool, &mut tool_entries);
        }
    }
    let declared_tools = tool_entries
        .iter()
        .map(|entry| entry.name.clone())
        .collect::<Vec<_>>();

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

    let tool_count = tool_entries.len();
    let mut tools_bytes = 0usize;
    if !tool_entries.is_empty() {
        let tools_json = render_tool_prompt(&tool_entries, tool_prompt_style());
        tools_bytes = tools_json.len();
        system_parts.push(format!(
            "Only call tools using exactly <|tool_call_start|>[name(arg=\"value\")]<|tool_call_end|>, with no surrounding text. List of tools: {tools_json}\n"
        ));
    }

    let raw_system_bytes = system_parts.iter().map(String::len).sum::<usize>()
        + system_parts.len().saturating_sub(1);
    let system_parts = dedupe_system_parts(system_parts);
    let system_text = system_parts.join(" ");
    let system_bytes = system_text.len();
    let mut messages = Vec::with_capacity(convo.len() + usize::from(!system_parts.is_empty()));
    if !system_parts.is_empty() {
        messages.push(ChatMessage {
            role: ChatRole::System,
            content: system_text,
        });
    }
    messages.extend(convo);

    let summary = RequestSummary {
        body_bytes: body.len(),
        msg_count: messages.len(),
        inst_bytes,
        dev_bytes,
        system_bytes,
        deduped_system_bytes: raw_system_bytes.saturating_sub(system_bytes),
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

fn build_output_items(full_text: &str, is_tool_call: bool, declared_tools: &[String]) -> Vec<Value> {
    if is_tool_call
        && let Some(calls) = parse_lfm_tool_calls(full_text)
    {
        let calls: Vec<_> = calls
            .into_iter()
            .filter(|(name, _)| {
                declared_tools.is_empty() || declared_tools.iter().any(|tool| tool == name)
            })
            .collect();
        if !calls.is_empty() {
            return calls
                .into_iter()
                .map(|(name, arguments)| {
                    json!({
                        "type": "function_call",
                        "id": next_id("fc"),
                        "status": "completed",
                        "call_id": next_id("call"),
                        "name": name,
                        "arguments": arguments
                    })
                })
                .collect();
        }
    }

    vec![json!({
        "type": "message",
        "id": next_id("msg"),
        "status": "completed",
        "role": "assistant",
        "content": [{
            "type": "output_text",
            "text": full_text
        }]
    })]
}

fn parse_lfm_tool_calls(raw: &str) -> Option<Vec<(String, String)>> {
    const START: &str = "<|tool_call_start|>";
    const END: &str = "<|tool_call_end|>";
    let trimmed = raw.trim();
    let start_idx = trimmed.find(START)?;
    let after_start = &trimmed[start_idx + START.len()..];
    let end_idx = after_start.find(END)?;
    let inner = after_start[..end_idx].trim();
    let bracket = inner.strip_prefix('[')?.strip_suffix(']')?.trim();
    let mut calls = Vec::new();
    for call in split_top_level_commas(bracket) {
        calls.push(parse_lfm_single_call(call.trim())?);
    }
    if calls.is_empty() {
        None
    } else {
        Some(calls)
    }
}

fn parse_lfm_single_call(call: &str) -> Option<(String, String)> {
    let open = call.find('(')?;
    let close = call.rfind(')')?;
    if close <= open {
        return None;
    }
    let name = call[..open].trim();
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return None;
    }
    let args_raw = call[open + 1..close].trim();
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

#[cfg(test)]
mod tests {
    use super::dedupe_system_parts;

    #[test]
    fn dedupe_keeps_first_unique_system_block_and_drops_exact_repeats() {
        let blocks = vec![
            String::from("<skills_instructions>alpha</skills_instructions>"),
            String::from("<skills_instructions>alpha</skills_instructions>"),
            String::from("<skills_instructions>beta</skills_instructions>"),
            String::from("  "),
        ];
        let kept = dedupe_system_parts(blocks);
        assert_eq!(
            kept,
            vec![
                String::from("<skills_instructions>alpha</skills_instructions>"),
                String::from("<skills_instructions>beta</skills_instructions>"),
            ]
        );
    }
}
