//! HTTP transport for streaming Chat Completions and single-response servers.

use super::*;
use std::io;

#[allow(clippy::too_many_arguments)]
pub(super) fn stream_completion(
    curl: &str,
    opts: &StartOpts,
    messages: &[Value],
    tools: &[Value],
    fields: OptionalFields,
    max_tokens: Option<u64>,
    turn: u64,
    seg: &mut u64,
    emit: Option<&Emit>,
    active_pid: &Arc<Mutex<Option<u32>>>,
    cancelled: &Arc<AtomicBool>,
) -> Result<StreamOutcome, RequestError> {
    let url = format!("{}/chat/completions", opts.api_base_url);
    let cfg_file = CurlConfigFile::create(&opts.api_key).map_err(RequestError::Fatal)?;

    let mut body = json!({
        "model": opts.model,
        "messages": messages,
        "stream": true,
    });
    if fields.stream_options {
        body["stream_options"] = json!({"include_usage": true});
    }
    if fields.effort && !opts.effort.trim().is_empty() {
        body["reasoning_effort"] = json!(opts.effort.trim());
    }
    if let Some(mt) = max_tokens.filter(|&n| n > 0) {
        body["max_tokens"] = json!(mt);
    }
    if !tools.is_empty() {
        body["tools"] = json!(tools);
    }
    let body_bytes = serde_json::to_vec(&body).map_err(|e| RequestError::Fatal(e.to_string()))?;
    let request_bytes = if api_compact::has_images(messages) {
        0
    } else {
        body_bytes.len()
    };

    let mut cmd = platform::command(curl);
    cmd.args([
        "-q",
        "-sS",
        "-N",
        "--globoff",
        "--proto",
        "=http,https",
        "--suppress-connect-headers",
        "-D",
        "-",
        "-o",
        "-",
        "-X",
        "POST",
        "-H",
        "Content-Type: application/json",
        "-H",
        "Accept: text/event-stream",
        "--connect-timeout",
        "20",
        "--speed-limit",
        "1",
        "--speed-time",
        "600",
        "-K",
    ])
    .arg(&cfg_file.path)
    .args(["--data-binary", "@-", "--"])
    .arg(&url)
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    platform::own_group(&mut cmd);

    let mut child = cmd
        .spawn()
        .map_err(|e| RequestError::Fatal(format!("Cannot start curl: {e}")))?;
    let pid = child.id();
    *active_pid.lock().unwrap() = Some(pid);

    // The prompt, response and diagnostics can all exceed a pipe buffer.
    let mut stdin = child.stdin.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let upload = std::thread::spawn(move || stdin.write_all(&body_bytes));
    let diagnostics = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stderr.by_ref().take(16 * 1024).read_to_end(&mut bytes)?;
        io::copy(&mut stderr, &mut io::sink())?;
        Ok::<_, io::Error>(String::from_utf8_lossy(&bytes).trim().to_owned())
    });

    let mut outcome = StreamOutcome {
        request_bytes,
        ..Default::default()
    };
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    // An interrupt can arrive between spawning curl and publishing its pid.
    let status = if cancelled.load(Ordering::Acquire) {
        None
    } else {
        read_http_status(&mut reader)
    };
    let mut err_body = String::new();
    let mut failure = None;
    let abort = match status {
        None => true,
        Some(200..=299) => {
            failure = read_completion(
                &mut reader,
                &format!("{turn}:text:{seg}"),
                &format!("{turn}:think:{seg}"),
                emit,
                cancelled,
                &mut outcome,
            )
            .err();
            failure.is_some()
        }
        Some(_) => {
            const LIMIT: u64 = 64 * 1024;
            let read = reader.by_ref().take(LIMIT).read_to_string(&mut err_body);
            read.is_err() || err_body.len() as u64 == LIMIT
        }
    };
    let exit = finish_curl(&mut child, abort || cancelled.load(Ordering::Acquire));
    *active_pid.lock().unwrap() = None;
    let diagnostics = diagnostics
        .join()
        .unwrap_or_else(|_| Err(io::Error::other("stderr reader failed")));
    let upload = upload
        .join()
        .unwrap_or_else(|_| Err(io::Error::other("request writer failed")));
    let interrupted = cancelled.load(Ordering::Acquire);
    if interrupted && !matches!(status, Some(200..=299)) {
        return Err(RequestError::Fatal("Interrupted".into()));
    }
    let Some(status) = status else {
        let err = diagnostics.unwrap_or_default();
        return Err(RequestError::Transport(if err.is_empty() {
            "Connection closed before HTTP response".into()
        } else {
            err
        }));
    };

    if !(200..300).contains(&status) {
        let lower = err_body.to_lowercase();
        if status == 400 && fields.stream_options && lower.contains("stream_options") {
            return Err(RequestError::RetryWithoutStreamOptions);
        }
        if status == 400
            && fields.effort
            && !opts.effort.trim().is_empty()
            && (lower.contains("reasoning_effort") || lower.contains("effort"))
        {
            return Err(RequestError::RetryWithoutEffort);
        }
        // OpenAI's reasoning models name the replacement in their refusal.
        if status == 400 && max_tokens.is_some() && lower.contains("max_completion_tokens") {
            return Err(RequestError::RetryWithoutMaxTokens);
        }
        if matches!(status, 400 | 404 | 422)
            && !tools.is_empty()
            && (lower.contains("tool") || lower.contains("function"))
            && (lower.contains("not support")
                || lower.contains("unsupported")
                || lower.contains("does not support")
                || lower.contains("endpoints found"))
        {
            return Err(RequestError::Fatal(format!(
                "{}. Select a model that supports these tools or choose Chat only to continue without tools.",
                extract_api_error(status, &err_body)
            )));
        }
        if let Some(ov) = api_compact::parse_context_overflow(status, &err_body) {
            return Err(RequestError::ContextOverflow {
                limit: ov.limit,
                message: extract_api_error(status, &err_body),
            });
        }
        let error = extract_api_error(status, &err_body);
        return Err(if matches!(status, 408 | 429 | 500..=599) {
            RequestError::Transport(error)
        } else {
            RequestError::Fatal(error)
        });
    }

    if !interrupted {
        outcome.incomplete = match failure {
            // Only an initial API rejection is safe to retry. A later error
            // must preserve the partial answer and never replay a tool call.
            Some(BodyError::Api(msg))
                if outcome.text.is_empty()
                    && outcome.tool_calls.is_empty()
                    && outcome.metadata.is_empty() =>
            {
                if let Some(ov) = api_compact::parse_context_overflow(0, &msg) {
                    return Err(RequestError::ContextOverflow {
                        limit: ov.limit,
                        message: msg,
                    });
                }
                return Err(RequestError::Fatal(msg));
            }
            Some(BodyError::Api(msg) | BodyError::Invalid(msg)) => Some(msg),
            None => match exit {
                Err(e) => Some(format!("Cannot finish curl transfer: {e}")),
                Ok(status) if !status.success() => {
                    let detail = diagnostics.unwrap_or_default();
                    Some(
                        format!("curl failed ({status}) {detail}")
                            .trim_end()
                            .to_owned(),
                    )
                }
                Ok(_) => upload
                    .and(diagnostics)
                    .err()
                    .map(|e| format!("curl I/O error: {e}"))
                    .or(outcome.incomplete),
            },
        };
    } else {
        outcome.incomplete = None;
    }
    if interrupted || outcome.incomplete.is_some() {
        outcome.tool_calls.clear();
    } else {
        outcome.tool_calls.sort_by_key(|tc| tc.index);
    }
    *seg += 1;
    Ok(outcome)
}

// Keep the stdout pipe open for the final newline after [DONE]. Give curl
// time to report a failed transfer, but never wait indefinitely for a server
// that keeps the stream open or continues writing past the terminator.
fn finish_curl(child: &mut Child, abort: bool) -> io::Result<std::process::ExitStatus> {
    if !abort {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return Ok(status),
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(5))
                }
                _ => break,
            }
        }
    }
    kill_pid_sig(child.id(), 9);
    let status = child.wait()?;
    if abort {
        Ok(status)
    } else {
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "curl did not exit after the response",
        ))
    }
}

#[derive(Debug)]
enum BodyError {
    Api(String),
    Invalid(String),
}

impl From<io::Error> for BodyError {
    fn from(e: io::Error) -> Self {
        Self::Invalid(format!("Cannot read API response: {e}"))
    }
}

// Bound individual events and non-streaming replies, not the length of a stream.
const MAX_EVENT_BYTES: usize = 8 * 1024 * 1024;

fn read_completion(
    reader: &mut impl BufRead,
    text_key: &str,
    think_key: &str,
    emit: Option<&Emit>,
    cancelled: &AtomicBool,
    outcome: &mut StreamOutcome,
) -> Result<(), BodyError> {
    let mut line = String::new();
    let mut pending = String::new();
    let mut saw_sse = false;
    let invalid_json = |e| BodyError::Invalid(format!("Invalid JSON in API response: {e}"));
    while !cancelled.load(Ordering::Acquire) {
        line.clear();
        let remaining = MAX_EVENT_BYTES - pending.len();
        let n = reader
            .by_ref()
            .take(remaining as u64 + 1)
            .read_line(&mut line)?;
        if n > remaining {
            return Err(BodyError::Invalid("API response event is too large".into()));
        }
        let field = line.trim_start_matches('\u{feff}').trim();
        let value: Value = if field.is_empty() && !pending.is_empty() {
            let value = serde_json::from_str(&pending).map_err(invalid_json)?;
            pending.clear();
            value
        } else if n == 0 {
            break;
        } else if field.is_empty() || field.starts_with(':') {
            continue;
        } else if let Some(data) = field.strip_prefix("data:") {
            saw_sse = true;
            let data = data.trim();
            if !pending.is_empty() {
                pending.push('\n');
                pending.push_str(data);
                continue;
            }
            if data == "[DONE]" {
                return Ok(());
            }
            // Many servers send one complete JSON object per line without a
            // blank separator. Only buffer a multiline event if necessary.
            match serde_json::from_str(data) {
                Ok(value) => value,
                Err(e) if e.is_eof() && !data.is_empty() => {
                    pending.push_str(data);
                    continue;
                }
                Err(e) => return Err(invalid_json(e)),
            }
        } else if ["event:", "id:", "retry:"]
            .iter()
            .any(|prefix| field.starts_with(prefix))
        {
            saw_sse = true;
            continue;
        } else if !saw_sse && field.starts_with('{') {
            // Some servers ignore stream:true and send a single JSON object.
            reader
                .by_ref()
                .take((MAX_EVENT_BYTES - n + 1) as u64)
                .read_to_string(&mut line)?;
            if line.len() > MAX_EVENT_BYTES {
                return Err(BodyError::Invalid("API response is too large".into()));
            }
            serde_json::from_str(line.trim_start_matches('\u{feff}')).map_err(invalid_json)?
        } else {
            return Err(BodyError::Invalid("Malformed API response data".into()));
        };

        let choice = &value["choices"][0];
        if let Some(msg) = response_error(&value).or_else(|| response_error(choice)) {
            return Err(BodyError::Api(msg));
        }
        if choice["finish_reason"] == "error" {
            return Err(BodyError::Invalid(
                "The provider ended the stream with an error".into(),
            ));
        }
        if !valid_response(&value, saw_sse) {
            return Err(BodyError::Invalid(
                "Malformed Chat Completions response".into(),
            ));
        }
        apply_response(&value, text_key, think_key, emit, outcome);
        if !saw_sse {
            return Ok(());
        }
    }

    if !cancelled.load(Ordering::Acquire) && outcome.finish_reason.trim().is_empty() {
        outcome.incomplete = Some("API stream ended before [DONE] or a finish_reason".into());
    }
    Ok(())
}

fn valid_response(value: &Value, streaming: bool) -> bool {
    let Some(choices) = value["choices"].as_array() else {
        return streaming && value["choices"].is_null() && value["usage"].is_object();
    };
    let Some(choice) = choices.first() else {
        // Usage and provider-specific metadata may arrive on their own.
        return streaming;
    };
    let finish = &choice["finish_reason"];
    if !finish.is_null() && !finish.is_string() {
        return false;
    }
    if !streaming && !choice["delta"].is_null() && finish.as_str().is_none_or(str::is_empty) {
        return false;
    }
    let msg = if choice["delta"].is_object() {
        &choice["delta"]
    } else {
        &choice["message"]
    };
    if !msg.is_object() {
        return streaming && choice["delta"].is_null() && msg.is_null() && finish.is_string();
    }
    if !msg["content"].is_null() && !msg["content"].is_string() {
        return false;
    }
    match &msg["tool_calls"] {
        Value::Null => true,
        Value::Array(calls) => calls.iter().all(|call| {
            let function = &call["function"];
            call.is_object()
                && (call["index"].is_null() || call["index"].is_u64())
                && (call["id"].is_null() || call["id"].is_string())
                && (function.is_null() || function.is_object())
                && (function["name"].is_null() || function["name"].is_string())
                && matches!(
                    function["arguments"],
                    Value::Null | Value::String(_) | Value::Object(_)
                )
        }),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DELTA: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\n";

    fn parse(mut input: &[u8]) -> (StreamOutcome, Result<(), BodyError>) {
        let mut outcome = StreamOutcome::default();
        let result = read_completion(
            &mut input,
            "text",
            "think",
            None,
            &AtomicBool::new(false),
            &mut outcome,
        );
        (outcome, result)
    }

    #[test]
    fn either_sse_terminator_or_a_complete_json_response_suffices() {
        for body in [
            format!("{DELTA}data: [DONE]"),
            format!("{DELTA}data: {{\"choices\":[{{\"finish_reason\":\"stop\"}}]}}\n\n"),
            ": keepalive\r\nevent: message\r\ndata: {\"choices\":[\r\ndata: {\"delta\":{\"content\":\"hello\"}}]}\r\n\r\ndata: [DONE]\r\n".into(),
            "{\n\"choices\":[{\"message\":{\"content\":\"hello\"}}]\n}".into(),
        ] {
            let (outcome, result) = parse(body.as_bytes());
            result.unwrap();
            assert_eq!(outcome.text, "hello");
            assert_eq!(outcome.incomplete, None);
        }
    }

    #[test]
    fn missing_terminator_or_bad_data_keeps_the_prefix() {
        let (outcome, result) = parse(DELTA.as_bytes());
        result.unwrap();
        assert_eq!(outcome.text, "hello");
        assert!(outcome.incomplete.unwrap().contains("[DONE]"));
        for bad in ["data: {", "data: null", "data: {\"choices\":42}", "garbage"] {
            let body = format!("{DELTA}{bad}\n\ndata: [DONE]\n\n");
            let (outcome, result) = parse(body.as_bytes());
            assert!(matches!(result, Err(BodyError::Invalid(_))));
            assert_eq!(outcome.text, "hello");
        }
        let invalid = [DELTA.as_bytes(), b"data: \xff\n"].concat();
        assert!(matches!(parse(&invalid).1, Err(BodyError::Invalid(_))));
        assert!(matches!(
            parse(b"{\"choices\":[").1,
            Err(BodyError::Invalid(_))
        ));
    }

    #[cfg(unix)]
    fn run_curl(script: &str) -> Result<StreamOutcome, RequestError> {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::util::temp_dir("api-stream");
        let curl = dir.join("curl");
        let script =
            format!("#!/bin/sh\ncat >/dev/null\nprintf 'HTTP/1.1 200 OK\\r\\n\\r\\n'\n{script}");
        crate::sys::write_atomic(&curl, script.as_bytes()).unwrap();
        std::fs::set_permissions(&curl, std::fs::Permissions::from_mode(0o700)).unwrap();
        let pid = Arc::new(Mutex::new(None));
        let result = stream_completion(
            curl.to_str().unwrap(),
            &StartOpts::default(),
            &[],
            &[],
            OptionalFields {
                stream_options: true,
                effort: false,
            },
            None,
            1,
            &mut 0,
            None,
            &pid,
            &Arc::new(AtomicBool::new(false)),
        );
        assert_eq!(*pid.lock().unwrap(), None);
        let _ = std::fs::remove_dir_all(dir);
        result
    }

    #[test]
    #[cfg(unix)]
    fn failed_transfer_overrides_done_and_preserves_the_text() {
        let script =
            format!("printf '{DELTA}data: [DONE]\\n\\n'\nhead -c 262144 /dev/zero >&2\nexit 18");
        let Ok(outcome) = run_curl(&script) else {
            panic!("expected an incomplete response")
        };
        assert_eq!(outcome.text, "hello");
        assert!(outcome.incomplete.unwrap().contains("18"));
    }

    #[test]
    #[cfg(unix)]
    fn only_an_initial_context_rejection_can_retry() {
        let error = r#"data: {"error":{"message":"maximum context length exceeded"}}"#;
        let call = r#"data: {"choices":[{"delta":{"tool_calls":[{"function":{"name":"read_file","arguments":"{}"}}]}}]}"#;
        assert!(matches!(
            run_curl(&format!("printf '{error}\\n\\n'")),
            Err(RequestError::ContextOverflow { .. })
        ));
        let script = format!("printf '{call}\\n\\n{error}\\n\\n'\nhead -c 262144 /dev/zero");
        let Ok(outcome) = run_curl(&script) else {
            panic!("must not retry a tool call")
        };
        assert!(outcome.incomplete.unwrap().contains("context"));
        assert!(outcome.tool_calls.is_empty());
    }
}
