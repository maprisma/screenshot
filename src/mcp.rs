//! Native Rust MCP (Model Context Protocol) JSON-RPC 2.0 stdio server (`maprisma-screenshot --mcp`).

use std::fs::OpenOptions;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;

use base64::Engine as _;
use serde_json::{Value, json};

use crate::capture::{CaptureMode, CaptureRequest, ScreenshotHistory};
use crate::ocr;

pub const SERVER_NAME: &str = "maprisma-screenshot";
pub const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2024-11-05", "2025-03-26", "2025-06-18"];
const MAX_LINE_BYTES: usize = 512 * 1024;
const MAX_BASE64_IMAGE_BYTES: u64 = 4 * 1024 * 1024;

const RESOURCE_HISTORY_URI: &str = "screenshot://history";
const RESOURCE_LATEST_URI: &str = "screenshot://latest";
const RESOURCE_SETTINGS_URI: &str = "screenshot://settings";

const ERR_PARSE: i64 = -32700;
const ERR_INVALID_REQUEST: i64 = -32600;
const ERR_METHOD_NOT_FOUND: i64 = -32601;
const ERR_INVALID_PARAMS: i64 = -32602;
const ERR_RESOURCE_NOT_FOUND: i64 = -32002;

/// Run the JSON-RPC 2.0 MCP server on stdin/stdout until EOF.
pub fn run_stdio_server() -> Result<(), Box<dyn std::error::Error>> {
    let stdin = io::stdin();
    let stdout = Arc::new(Mutex::new(io::stdout()));
    let mut reader = BufReader::new(stdin.lock());
    let mut workers: Vec<thread::JoinHandle<()>> = Vec::new();

    loop {
        workers.retain(|h| !h.is_finished());

        match read_bounded_line(&mut reader, MAX_LINE_BYTES)? {
            LineRead::Eof => break,
            LineRead::TooLong => {
                let err = jsonrpc_error(
                    Value::Null,
                    ERR_PARSE,
                    &format!("Request line exceeds maximum size of {MAX_LINE_BYTES} bytes"),
                );
                write_json_line_shared(&stdout, &err)?;
            }
            LineRead::Line(line) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let req: Value = match serde_json::from_str(trimmed) {
                    Ok(v) => v,
                    Err(e) => {
                        let err = jsonrpc_error(
                            Value::Null,
                            ERR_PARSE,
                            &format!("Invalid JSON: {e}"),
                        );
                        write_json_line_shared(&stdout, &err)?;
                        continue;
                    }
                };
                let out = Arc::clone(&stdout);
                workers.push(thread::spawn(move || {
                    if let Some(resp) = handle_request(&req) {
                        let _ = write_json_line_shared(&out, &resp);
                    }
                }));
            }
        }
    }

    for handle in workers {
        let _ = handle.join();
    }

    Ok(())
}

enum LineRead {
    Eof,
    TooLong,
    Line(String),
}

fn read_bounded_line<R: BufRead>(reader: &mut R, max_bytes: usize) -> io::Result<LineRead> {
    let mut buf = Vec::new();
    let mut total = 0usize;
    let mut too_long = false;

    loop {
        let avail = reader.fill_buf()?;
        if avail.is_empty() {
            if total == 0 {
                return Ok(LineRead::Eof);
            }
            break;
        }
        if let Some(pos) = avail.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if total.saturating_add(take) > max_bytes {
                too_long = true;
            } else {
                buf.extend_from_slice(&avail[..take]);
            }
            reader.consume(take);
            break;
        } else {
            let n = avail.len();
            if total.saturating_add(n) > max_bytes {
                too_long = true;
            } else {
                buf.extend_from_slice(avail);
            }
            total = total.saturating_add(n);
            reader.consume(n);
        }
    }

    if too_long {
        Ok(LineRead::TooLong)
    } else {
        Ok(LineRead::Line(String::from_utf8_lossy(&buf).into_owned()))
    }
}

fn write_json_line_shared(out: &Arc<Mutex<io::Stdout>>, value: &Value) -> io::Result<()> {
    let encoded = serde_json::to_string(value)
        .map_err(|e| io::Error::other(format!("JSON serialization failed: {e}")))?;
    let mut guard = out
        .lock()
        .map_err(|_| io::Error::other("stdout mutex poisoned"))?;
    guard.write_all(encoded.as_bytes())?;
    guard.write_all(b"\n")?;
    guard.flush()
}

fn jsonrpc_ok(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

fn jsonrpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message,
        }
    })
}

fn tool_text_result(payload: Value) -> Value {
    let text = serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_string());
    json!({
        "content": [
            {
                "type": "text",
                "text": text,
            }
        ],
        "isError": false,
    })
}

fn tool_error_result(message: &str) -> Value {
    json!({
        "content": [
            {
                "type": "text",
                "text": message,
            }
        ],
        "isError": true,
    })
}

/// Handle a single parsed JSON-RPC 2.0 request.
///
/// Returns `None` for notifications (messages without an `"id"` field, such as
/// `notifications/initialized`).
pub fn handle_request(req: &Value) -> Option<Value> {
    let Some(obj) = req.as_object() else {
        return Some(jsonrpc_error(
            Value::Null,
            ERR_INVALID_REQUEST,
            "Request must be a JSON object",
        ));
    };

    let id = obj.get("id").cloned();
    let Some(method) = obj.get("method").and_then(Value::as_str) else {
        return Some(jsonrpc_error(
            id.unwrap_or(Value::Null),
            ERR_INVALID_REQUEST,
            "Missing or invalid 'method' field",
        ));
    };

    // Notifications do not have an `id` and must not receive a response.
    let Some(id) = id else {
        return None;
    };
    let params = obj.get("params");

    match method {
        "initialize" => Some(handle_initialize(id, params)),
        "ping" => Some(jsonrpc_ok(id, json!({}))),
        "tools/list" => Some(jsonrpc_ok(id, json!({ "tools": tool_definitions() }))),
        "tools/call" => Some(handle_tools_call(id, params)),
        "resources/list" => Some(jsonrpc_ok(
            id,
            json!({ "resources": resource_definitions() }),
        )),
        "resources/read" => Some(handle_resources_read(id, params)),
        _ => Some(jsonrpc_error(
            id,
            ERR_METHOD_NOT_FOUND,
            &format!("Method not found: {method}"),
        )),
    }
}

fn handle_initialize(id: Value, params: Option<&Value>) -> Value {
    let requested = params
        .and_then(|p| p.get("protocolVersion"))
        .and_then(Value::as_str);
    let newest = SUPPORTED_PROTOCOL_VERSIONS
        .last()
        .copied()
        .unwrap_or("2025-06-18");
    let negotiated = requested
        .and_then(|v| SUPPORTED_PROTOCOL_VERSIONS.iter().copied().find(|&s| s == v))
        .unwrap_or(newest);

    jsonrpc_ok(
        id,
        json!({
            "protocolVersion": negotiated,
            "capabilities": {
                "tools": { "listChanged": false },
                "resources": { "subscribe": false, "listChanged": false },
            },
            "serverInfo": {
                "name": SERVER_NAME,
                "version": SERVER_VERSION,
            },
            "instructions": "Use screenshot_capture to take Wayland screenshots with optional local Tesseract OCR, screenshot_ocr to run OCR on an image or history item, and screenshot_list / screenshot_get_latest to inspect recent captures.",
        }),
    )
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "screenshot_capture",
            "description": "Capture a Wayland screenshot (full screen, interactive region, or active window) with optional local Tesseract OCR and clipboard copy.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "mode": {
                        "type": "string",
                        "enum": ["region", "full", "window"],
                        "default": "full",
                        "description": "Capture mode: 'full', 'region', or 'window'."
                    },
                    "delay_secs": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": 10,
                        "default": 0,
                        "description": "Optional delay in seconds (0..10) before capturing."
                    },
                    "run_ocr": {
                        "type": "boolean",
                        "default": true,
                        "description": "Whether to run local Tesseract OCR on the captured image."
                    },
                    "ocr_lang": {
                        "type": "string",
                        "description": "Optional Tesseract language spec (e.g. 'eng', 'eng+deu'). Defaults to user preference."
                    },
                    "copy_image": {
                        "type": "boolean",
                        "description": "Whether to copy the captured PNG image to the Wayland clipboard. Defaults to !run_ocr."
                    },
                    "copy_ocr_text": {
                        "type": "boolean",
                        "default": true,
                        "description": "Whether to copy the extracted OCR text to the Wayland clipboard."
                    },
                    "return_base64": {
                        "type": "boolean",
                        "default": false,
                        "description": "If true and the PNG file is <= 4 MiB, include an MCP image content block with base64 PNG data."
                    }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "screenshot_ocr",
            "description": "Run local Tesseract OCR on a specified image file path, a screenshot history entry ID, or the latest screenshot.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Path to an image file to OCR."
                    },
                    "id": {
                        "type": "string",
                        "description": "Screenshot history entry ID to OCR."
                    },
                    "lang": {
                        "type": "string",
                        "description": "Optional Tesseract language spec (e.g. 'eng', 'eng+deu')."
                    },
                    "copy_to_clipboard": {
                        "type": "boolean",
                        "default": true,
                        "description": "Whether to copy the extracted OCR text to the Wayland clipboard."
                    }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "screenshot_list",
            "description": "List recent screenshots from persistent history.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 100,
                        "default": 20,
                        "description": "Maximum number of entries to return (default 20, max 100)."
                    }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "screenshot_get_latest",
            "description": "Get metadata and full OCR text of the most recent screenshot.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        },
        {
            "name": "screenshot_copy_text",
            "description": "Copy provided text or the OCR text of a screenshot history entry to the Wayland clipboard.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "text": {
                        "type": "string",
                        "description": "Direct text to copy to the clipboard."
                    },
                    "id": {
                        "type": "string",
                        "description": "Screenshot history entry ID whose OCR text should be copied."
                    }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "screenshot_delete",
            "description": "Delete a screenshot entry from history, optionally removing its backing image file.",
            "inputSchema": {
                "type": "object",
                "required": ["id"],
                "properties": {
                    "id": {
                        "type": "string",
                        "description": "Screenshot history entry ID to delete."
                    },
                    "remove_file": {
                        "type": "boolean",
                        "default": false,
                        "description": "If true, also remove the backing image file from disk."
                    }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "screenshot_ocr_languages",
            "description": "List installed local Tesseract OCR language packs and availability status.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        }
    ])
}

fn resource_definitions() -> Value {
    json!([
        {
            "uri": RESOURCE_HISTORY_URI,
            "name": "Screenshot history",
            "description": "JSON list of recent screenshots and their OCR metadata.",
            "mimeType": "application/json"
        },
        {
            "uri": RESOURCE_LATEST_URI,
            "name": "Latest screenshot",
            "description": "JSON metadata and OCR text for the most recent screenshot.",
            "mimeType": "application/json"
        },
        {
            "uri": RESOURCE_SETTINGS_URI,
            "name": "Screenshot settings",
            "description": "Current persisted Maprisma Screenshot user preferences.",
            "mimeType": "application/json"
        }
    ])
}

fn handle_resources_read(id: Value, params: Option<&Value>) -> Value {
    let Some(uri) = params.and_then(|p| p.get("uri")).and_then(Value::as_str) else {
        return jsonrpc_error(id, ERR_INVALID_PARAMS, "Missing required string param 'uri'");
    };

    let payload = match uri {
        RESOURCE_HISTORY_URI => {
            let history = ScreenshotHistory::load();
            serde_json::to_string_pretty(&history.entries).unwrap_or_else(|_| "[]".into())
        }
        RESOURCE_LATEST_URI => {
            let history = ScreenshotHistory::load();
            serde_json::to_string_pretty(&history.latest()).unwrap_or_else(|_| "null".into())
        }
        RESOURCE_SETTINGS_URI => {
            let prefs = crate::load_prefs();
            serde_json::to_string_pretty(&prefs).unwrap_or_else(|_| "{}".into())
        }
        _ => {
            return jsonrpc_error(
                id,
                ERR_RESOURCE_NOT_FOUND,
                &format!("Resource not found: {uri}"),
            );
        }
    };

    jsonrpc_ok(
        id,
        json!({
            "contents": [
                {
                    "uri": uri,
                    "mimeType": "application/json",
                    "text": payload,
                }
            ]
        }),
    )
}

fn handle_tools_call(id: Value, params: Option<&Value>) -> Value {
    let Some(params_obj) = params.and_then(Value::as_object) else {
        return jsonrpc_error(id, ERR_INVALID_PARAMS, "Missing params object for tools/call");
    };
    let Some(name) = params_obj.get("name").and_then(Value::as_str) else {
        return jsonrpc_error(id, ERR_INVALID_PARAMS, "Missing string param 'name'");
    };

    let empty_args = serde_json::Map::new();
    let args = match params_obj.get("arguments") {
        None | Some(Value::Null) => &empty_args,
        Some(Value::Object(map)) => map,
        Some(_) => {
            return jsonrpc_error(
                id,
                ERR_INVALID_PARAMS,
                "'arguments' must be a JSON object",
            );
        }
    };

    let outcome = match name {
        "screenshot_capture" => tool_screenshot_capture(args),
        "screenshot_ocr" => tool_screenshot_ocr(args),
        "screenshot_list" => tool_screenshot_list(args),
        "screenshot_get_latest" => tool_screenshot_get_latest(),
        "screenshot_copy_text" => tool_screenshot_copy_text(args),
        "screenshot_delete" => tool_screenshot_delete(args),
        "screenshot_ocr_languages" => tool_screenshot_ocr_languages(),
        _ => Err((ERR_INVALID_PARAMS, format!("Unknown tool: {name}"))),
    };

    match outcome {
        Ok(result) => jsonrpc_ok(id, result),
        Err((code, msg)) => jsonrpc_error(id, code, &msg),
    }
}

fn opt_bool(args: &serde_json::Map<String, Value>, key: &str, default: bool) -> Result<bool, (i64, String)> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err((ERR_INVALID_PARAMS, format!("'{key}' must be a boolean"))),
    }
}

fn opt_str<'a>(args: &'a serde_json::Map<String, Value>, key: &str) -> Result<Option<&'a str>, (i64, String)> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(_) => Err((ERR_INVALID_PARAMS, format!("'{key}' must be a string"))),
    }
}

fn opt_u64(args: &serde_json::Map<String, Value>, key: &str, default: u64) -> Result<u64, (i64, String)> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => v
            .as_u64()
            .ok_or_else(|| (ERR_INVALID_PARAMS, format!("'{key}' must be a non-negative integer"))),
    }
}

fn tool_screenshot_capture(args: &serde_json::Map<String, Value>) -> Result<Value, (i64, String)> {
    let mode_str = opt_str(args, "mode")?.unwrap_or("full");
    let Some(mode) = CaptureMode::from_str_opt(mode_str) else {
        return Err((
            ERR_INVALID_PARAMS,
            format!("Invalid mode '{mode_str}'; expected 'region', 'full', or 'window'"),
        ));
    };

    let delay_u64 = opt_u64(args, "delay_secs", 0)?;
    if delay_u64 > 10 {
        return Err((
            ERR_INVALID_PARAMS,
            "Invalid 'delay_secs': must be between 0 and 10".into(),
        ));
    }
    let delay_secs = delay_u64 as u8;

    let run_ocr = opt_bool(args, "run_ocr", true)?;
    let copy_image = opt_bool(args, "copy_image", !run_ocr)?;
    let copy_ocr_text = opt_bool(args, "copy_ocr_text", true)?;
    let return_base64 = opt_bool(args, "return_base64", false)?;

    let prefs = crate::load_prefs();
    let ocr_lang = match opt_str(args, "ocr_lang")? {
        Some(lang) => {
            if !ocr::is_valid_lang_spec(lang) {
                return Err((
                    ERR_INVALID_PARAMS,
                    format!("Invalid 'ocr_lang' specification: {lang:?}"),
                ));
            }
            lang.to_string()
        }
        None => prefs.ocr_language.clone(),
    };

    let req = CaptureRequest {
        mode,
        delay_secs,
        run_ocr,
        ocr_lang,
        copy_image,
        copy_ocr_text,
        save_dir: prefs.effective_save_dir(),
    };

    let outcome = match crate::capture::capture_now(&req) {
        Ok(out) => out,
        Err(err) => return Ok(tool_error_result(&err)),
    };

    let mut image_b64: Option<String> = None;
    let mut base64_omitted_reason: Option<String> = None;
    if return_base64 {
        let img_path = PathBuf::from(&outcome.entry.path);
        match read_regular_file_bounded(&img_path, MAX_BASE64_IMAGE_BYTES) {
            Ok(bytes) => {
                image_b64 = Some(base64::engine::general_purpose::STANDARD.encode(bytes));
            }
            Err(e) => {
                base64_omitted_reason = Some(e.to_string());
            }
        }
    }

    let metadata = json!({
        "entry": outcome.entry,
        "image_copied": outcome.image_copied,
        "ocr_copied": outcome.ocr_copied,
        "ocr_error": outcome.ocr_error,
        "base64_included": image_b64.is_some(),
        "base64_omitted_reason": base64_omitted_reason,
    });

    let mut content = vec![json!({
        "type": "text",
        "text": serde_json::to_string_pretty(&metadata).unwrap_or_else(|_| "{}".into()),
    })];
    if let Some(data) = image_b64 {
        content.push(json!({
            "type": "image",
            "mimeType": "image/png",
            "data": data,
        }));
    }

    Ok(json!({
        "content": content,
        "isError": false,
    }))
}

fn tool_screenshot_ocr(args: &serde_json::Map<String, Value>) -> Result<Value, (i64, String)> {
    let path_arg = opt_str(args, "path")?;
    let id_arg = opt_str(args, "id")?;
    let copy_to_clipboard = opt_bool(args, "copy_to_clipboard", true)?;

    let prefs = crate::load_prefs();
    let lang = match opt_str(args, "lang")? {
        Some(l) => {
            if !ocr::is_valid_lang_spec(l) {
                return Err((
                    ERR_INVALID_PARAMS,
                    format!("Invalid 'lang' specification: {l:?}"),
                ));
            }
            l.to_string()
        }
        None => prefs.ocr_language.clone(),
    };

    if let Some(p) = path_arg
        && (p.trim().is_empty() || p.contains('\0'))
    {
        return Err((ERR_INVALID_PARAMS, "Invalid 'path' parameter".into()));
    }
    if let Some(i) = id_arg
        && i.trim().is_empty()
    {
        return Err((ERR_INVALID_PARAMS, "Invalid 'id' parameter".into()));
    }

    let history = ScreenshotHistory::load();
    let (target_path, matched_id): (PathBuf, Option<String>) = if let Some(p) = path_arg {
        let canon = std::fs::canonicalize(p).map_err(|_| {
            (
                ERR_INVALID_PARAMS,
                format!("Path does not exist or is not accessible: {p}"),
            )
        })?;
        let is_file = std::fs::metadata(&canon)
            .map(|m| m.is_file())
            .unwrap_or(false);
        if !is_file {
            return Err((
                ERR_INVALID_PARAMS,
                format!("Path is not a regular file: {p}"),
            ));
        }
        let matched = history
            .entries
            .iter()
            .find(|e| {
                std::fs::canonicalize(&e.path)
                    .map(|ep| ep == canon)
                    .unwrap_or(false)
            })
            .map(|e| e.id.clone());
        let allowed_roots = [
            prefs.effective_save_dir(),
            crate::default_pictures_dir(),
            crate::data_dir(),
        ];
        let in_allowed_dir = allowed_roots.iter().any(|root| {
            std::fs::canonicalize(root)
                .map(|canon_root| canon.starts_with(&canon_root))
                .unwrap_or(false)
        });
        if !in_allowed_dir && matched.is_none() {
            return Err((
                ERR_INVALID_PARAMS,
                "Path is outside allowed screenshot directories".into(),
            ));
        }
        (canon, matched)
    } else if let Some(id) = id_arg {
        let Some(entry) = history.get(id) else {
            return Ok(tool_error_result(&format!(
                "Screenshot entry not found: {id}"
            )));
        };
        (PathBuf::from(&entry.path), Some(entry.id.clone()))
    } else {
        let Some(latest) = history.latest() else {
            return Ok(tool_error_result("No screenshots in history"));
        };
        (PathBuf::from(&latest.path), Some(latest.id.clone()))
    };

    let result = match ocr::run_ocr(&target_path, &lang) {
        Ok(r) => r,
        Err(err) => return Ok(tool_error_result(&err)),
    };

    if let Some(ref entry_id) = matched_id {
        let text = result.text.clone();
        let language = result.language.clone();
        let _ = ScreenshotHistory::mutate(|h| {
            let _ = h.update_ocr(entry_id, text, language);
        });
    }

    let copied = if copy_to_clipboard && !result.text.is_empty() {
        crate::capture::copy_text_to_clipboard(&result.text).is_ok()
    } else {
        false
    };

    Ok(tool_text_result(json!({
        "id": matched_id,
        "path": target_path.to_string_lossy(),
        "text": result.text,
        "language": result.language,
        "duration_ms": result.duration_ms,
        "engine": result.engine,
        "copied": copied,
    })))
}

fn tool_screenshot_list(args: &serde_json::Map<String, Value>) -> Result<Value, (i64, String)> {
    let limit = opt_u64(args, "limit", 20)?;
    if limit == 0 || limit > 100 {
        return Err((
            ERR_INVALID_PARAMS,
            "Invalid 'limit': must be between 1 and 100".into(),
        ));
    }
    let history = ScreenshotHistory::load();
    let entries: Vec<_> = history.entries.into_iter().take(limit as usize).collect();
    Ok(tool_text_result(json!({
        "count": entries.len(),
        "entries": entries,
    })))
}

fn tool_screenshot_get_latest() -> Result<Value, (i64, String)> {
    let history = ScreenshotHistory::load();
    let latest = history.latest().cloned();
    Ok(tool_text_result(json!({
        "entry": latest,
    })))
}

fn tool_screenshot_copy_text(args: &serde_json::Map<String, Value>) -> Result<Value, (i64, String)> {
    let text_arg = opt_str(args, "text")?;
    let id_arg = opt_str(args, "id")?;

    let text_to_copy = if let Some(text) = text_arg {
        text.to_string()
    } else if let Some(id) = id_arg {
        if id.trim().is_empty() {
            return Err((ERR_INVALID_PARAMS, "Invalid 'id' parameter".into()));
        }
        let history = ScreenshotHistory::load();
        let Some(entry) = history.get(id) else {
            return Ok(tool_error_result(&format!(
                "Screenshot entry not found: {id}"
            )));
        };
        let Some(ocr_text) = entry.ocr_text.as_deref() else {
            return Ok(tool_error_result(&format!(
                "Screenshot entry '{id}' has no OCR text"
            )));
        };
        ocr_text.to_string()
    } else {
        return Err((
            ERR_INVALID_PARAMS,
            "Provide either 'text' or 'id' to copy".into(),
        ));
    };

    match crate::capture::copy_text_to_clipboard(&text_to_copy) {
        Ok(()) => Ok(tool_text_result(json!({
            "copied": true,
            "chars": text_to_copy.chars().count(),
        }))),
        Err(err) => Ok(tool_error_result(&err)),
    }
}

fn tool_screenshot_delete(args: &serde_json::Map<String, Value>) -> Result<Value, (i64, String)> {
    let Some(id) = opt_str(args, "id")? else {
        return Err((ERR_INVALID_PARAMS, "Missing required string param 'id'".into()));
    };
    if id.trim().is_empty() {
        return Err((ERR_INVALID_PARAMS, "'id' must not be empty".into()));
    }
    let remove_file = opt_bool(args, "remove_file", false)?;

    let mut deleted = false;
    if let Err(err) = ScreenshotHistory::mutate(|h| {
        deleted = h.delete(id, remove_file);
    }) {
        return Ok(tool_error_result(&format!(
            "Failed to update screenshot history: {err}"
        )));
    }

    Ok(tool_text_result(json!({
        "deleted": deleted,
        "id": id,
        "remove_file": remove_file,
    })))
}

fn tool_screenshot_ocr_languages() -> Result<Value, (i64, String)> {
    let installed = ocr::tesseract_installed();
    let languages = if installed {
        ocr::available_languages()
    } else {
        Vec::new()
    };
    let default_language = crate::load_prefs().ocr_language;

    Ok(tool_text_result(json!({
        "tesseract_installed": installed,
        "languages": languages,
        "default_language": default_language,
    })))
}

fn read_regular_file_bounded(path: &Path, max_bytes: u64) -> io::Result<Vec<u8>> {
    use std::os::unix::fs::OpenOptionsExt;

    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_CLOEXEC)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    if meta.len() > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("file exceeds {max_bytes} byte limit"),
        ));
    }
    let mut buf = Vec::with_capacity(meta.len() as usize);
    file.take(max_bytes + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("file exceeds {max_bytes} byte limit"),
        ));
    }
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn initialize_negotiates_supported_protocol_version() {
        let req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2025-06-18" }
        });
        let resp = handle_request(&req).expect("response expected");
        assert_eq!(resp["jsonrpc"], "2.0");
        assert_eq!(resp["id"], 1);
        assert_eq!(resp["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(resp["result"]["serverInfo"]["name"], SERVER_NAME);
        assert_eq!(resp["result"]["serverInfo"]["version"], SERVER_VERSION);

        // Unsupported version falls back to the newest supported version.
        let req_old = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "initialize",
            "params": { "protocolVersion": "1999-01-01" }
        });
        let resp_old = handle_request(&req_old).expect("response expected");
        assert_eq!(resp_old["result"]["protocolVersion"], "2025-06-18");
    }

    #[test]
    fn notifications_initialized_returns_none() {
        let notif = json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        });
        assert!(handle_request(&notif).is_none());
    }

    #[test]
    fn notification_with_id_returns_method_not_found() {
        let req = json!({
            "jsonrpc": "2.0",
            "id": 42,
            "method": "notifications/initialized"
        });
        let resp = handle_request(&req).expect("response expected when id is present");
        assert_eq!(resp["id"], 42);
        assert_eq!(resp["error"]["code"], ERR_METHOD_NOT_FOUND);
    }

    #[test]
    fn ping_returns_empty_result() {
        let req = json!({
            "jsonrpc": "2.0",
            "id": "ping-1",
            "method": "ping"
        });
        let resp = handle_request(&req).expect("response expected");
        assert_eq!(resp["id"], "ping-1");
        assert_eq!(resp["result"], json!({}));
    }

    #[test]
    fn tools_list_exposes_all_seven_tools() {
        let req = json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/list"
        });
        let resp = handle_request(&req).expect("response expected");
        let tools = resp["result"]["tools"]
            .as_array()
            .expect("tools must be an array");
        assert_eq!(tools.len(), 7);

        let names: BTreeSet<&str> = tools
            .iter()
            .filter_map(|t| t.get("name").and_then(Value::as_str))
            .collect();
        let expected: BTreeSet<&str> = [
            "screenshot_capture",
            "screenshot_ocr",
            "screenshot_list",
            "screenshot_get_latest",
            "screenshot_copy_text",
            "screenshot_delete",
            "screenshot_ocr_languages",
        ]
        .into_iter()
        .collect();
        assert_eq!(names, expected);
    }

    #[test]
    fn resources_list_and_read() {
        let list_req = json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "resources/list"
        });
        let list_resp = handle_request(&list_req).expect("response expected");
        let resources = list_resp["result"]["resources"]
            .as_array()
            .expect("resources array");
        assert_eq!(resources.len(), 3);

        for uri in [
            RESOURCE_HISTORY_URI,
            RESOURCE_LATEST_URI,
            RESOURCE_SETTINGS_URI,
        ] {
            let read_req = json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "resources/read",
                "params": { "uri": uri }
            });
            let read_resp = handle_request(&read_req).expect("response expected");
            let contents = read_resp["result"]["contents"]
                .as_array()
                .expect("contents array");
            assert_eq!(contents.len(), 1);
            assert_eq!(contents[0]["uri"], uri);
            assert_eq!(contents[0]["mimeType"], "application/json");
            let text = contents[0]["text"].as_str().expect("text field");
            let _: Value = serde_json::from_str(text).expect("resource text must be valid JSON");
        }

        // Unknown resource URI returns MCP -32002 (Resource not found).
        let bad_uri = json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "resources/read",
            "params": { "uri": "screenshot://nope" }
        });
        let bad_resp = handle_request(&bad_uri).expect("error expected");
        assert_eq!(bad_resp["error"]["code"], ERR_RESOURCE_NOT_FOUND);
    }

    #[test]
    fn unknown_method_returns_32601() {
        let req = json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "nonexistent/method"
        });
        let resp = handle_request(&req).expect("error expected");
        assert_eq!(resp["error"]["code"], ERR_METHOD_NOT_FOUND);
    }

    #[test]
    fn unknown_tool_returns_invalid_params_error() {
        let req = json!({
            "jsonrpc": "2.0",
            "id": 8,
            "method": "tools/call",
            "params": {
                "name": "screenshot_does_not_exist",
                "arguments": {}
            }
        });
        let resp = handle_request(&req).expect("error expected");
        assert_eq!(resp["error"]["code"], ERR_INVALID_PARAMS);
    }

    #[test]
    fn invalid_params_are_rejected() {
        // Invalid capture mode
        let bad_mode = json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": {
                "name": "screenshot_capture",
                "arguments": { "mode": "bogus" }
            }
        });
        assert_eq!(
            handle_request(&bad_mode).unwrap()["error"]["code"],
            ERR_INVALID_PARAMS
        );

        // Out-of-range delay
        let bad_delay = json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {
                "name": "screenshot_capture",
                "arguments": { "delay_secs": 99 }
            }
        });
        assert_eq!(
            handle_request(&bad_delay).unwrap()["error"]["code"],
            ERR_INVALID_PARAMS
        );

        // Invalid OCR lang spec (shell injection / path traversal attempt)
        let bad_lang = json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": {
                "name": "screenshot_ocr",
                "arguments": { "lang": "../etc/passwd" }
            }
        });
        assert_eq!(
            handle_request(&bad_lang).unwrap()["error"]["code"],
            ERR_INVALID_PARAMS
        );

        // Missing required id in screenshot_delete
        let bad_delete = json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "tools/call",
            "params": {
                "name": "screenshot_delete",
                "arguments": {}
            }
        });
        assert_eq!(
            handle_request(&bad_delete).unwrap()["error"]["code"],
            ERR_INVALID_PARAMS
        );

        // Out-of-range limit in screenshot_list
        let bad_limit = json!({
            "jsonrpc": "2.0",
            "id": 13,
            "method": "tools/call",
            "params": {
                "name": "screenshot_list",
                "arguments": { "limit": 500 }
            }
        });
        assert_eq!(
            handle_request(&bad_limit).unwrap()["error"]["code"],
            ERR_INVALID_PARAMS
        );

        // Neither text nor id in screenshot_copy_text
        let bad_copy = json!({
            "jsonrpc": "2.0",
            "id": 14,
            "method": "tools/call",
            "params": {
                "name": "screenshot_copy_text",
                "arguments": {}
            }
        });
        assert_eq!(
            handle_request(&bad_copy).unwrap()["error"]["code"],
            ERR_INVALID_PARAMS
        );
    }

    #[test]
    fn screenshot_ocr_rejects_paths_outside_allowed_dirs() {
        let etc_passwd = json!({
            "jsonrpc": "2.0",
            "id": 20,
            "method": "tools/call",
            "params": {
                "name": "screenshot_ocr",
                "arguments": { "path": "/etc/passwd" }
            }
        });
        let resp = handle_request(&etc_passwd).expect("error expected");
        assert_eq!(resp["error"]["code"], ERR_INVALID_PARAMS);

        // Also verify a real file in temp_dir outside screenshot directories is rejected.
        let tmp_file = std::env::temp_dir().join(format!(
            "maprisma-screenshot-mcp-outside-{}.png",
            std::process::id()
        ));
        std::fs::write(&tmp_file, b"not-a-real-png").expect("write temp file");
        let outside_req = json!({
            "jsonrpc": "2.0",
            "id": 21,
            "method": "tools/call",
            "params": {
                "name": "screenshot_ocr",
                "arguments": { "path": tmp_file.to_string_lossy() }
            }
        });
        let outside_resp = handle_request(&outside_req).expect("error expected");
        let _ = std::fs::remove_file(&tmp_file);
        assert_eq!(outside_resp["error"]["code"], ERR_INVALID_PARAMS);
    }

    #[test]
    fn bounded_line_reader_enforces_limit() {
        let mut small = io::Cursor::new(b"hello\nworld\n");
        match read_bounded_line(&mut small, 16).unwrap() {
            LineRead::Line(s) => assert_eq!(s, "hello\n"),
            _ => panic!("expected first line"),
        }
        match read_bounded_line(&mut small, 16).unwrap() {
            LineRead::Line(s) => assert_eq!(s, "world\n"),
            _ => panic!("expected second line"),
        }
        assert!(matches!(read_bounded_line(&mut small, 16).unwrap(), LineRead::Eof));

        let mut oversized = io::Cursor::new(b"0123456789abcdef\nok\n");
        assert!(matches!(
            read_bounded_line(&mut oversized, 8).unwrap(),
            LineRead::TooLong
        ));
        match read_bounded_line(&mut oversized, 8).unwrap() {
            LineRead::Line(s) => assert_eq!(s, "ok\n"),
            _ => panic!("expected recovery on next line"),
        }
    }
}
