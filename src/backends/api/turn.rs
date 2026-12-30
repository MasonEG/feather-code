//! Decide whether a completion can safely end the turn or start a batch of tools.
use super::*;

pub(super) const CONTINUE: &str =
    "Continue from where the previous response stopped. Use the results already in the conversation. Do not repeat completed actions.";

pub(super) struct Incomplete {
    pub reason: &'static str,
    pub message: String,
}

impl Incomplete {
    fn new(reason: &'static str, message: impl Into<String>) -> Self {
        Self {
            reason,
            message: message.into(),
        }
    }

    pub fn limit(rounds: u32) -> Self {
        let noun = if rounds == 1 { "round" } else { "rounds" };
        Self::new(
            "tool_round_limit",
            format!("Reached the limit of {rounds} tool {noun}. The last results are saved in this chat."),
        )
    }
}

impl StreamOutcome {
    /// Nothing from a suspect batch may run, even a valid call before a broken one.
    pub(super) fn checked_inputs(&self, tools: &[Value]) -> Result<Vec<Value>, Incomplete> {
        if let Some(reason) = &self.incomplete {
            return Err(Incomplete::new("incomplete_stream", reason));
        }
        match self.finish_reason.as_str() {
            "length" | "max_tokens" => {
                return Err(Incomplete::new(
                    "length",
                    "The server reached its output or context limit before finishing the reply.",
                ))
            }
            "content_filter" => {
                return Err(Incomplete::new(
                    "content_filter",
                    "The server filtered the reply.",
                ))
            }
            "tool_calls" if self.tool_calls.is_empty() => {
                return Err(Incomplete::new(
                    "invalid_tool_call",
                    "The server signaled a tool call but sent no structured calls.",
                ))
            }
            "" | "stop" | "end_turn" | "tool_calls" => {}
            _ => {
                return Err(Incomplete::new(
                    "unexpected_finish",
                    "The server stopped the reply with an unexpected finish reason.",
                ))
            }
        }
        if !self.tool_calls.is_empty() {
            let inputs = self
                .validated_inputs()
                .map_err(|reason| Incomplete::new("invalid_tool_call", reason))?;
            for (call, input) in self.tool_calls.iter().zip(&inputs) {
                // A syntactically closed object can still lack required fields.
                // Availability and tool policy are checked separately by the caller.
                let Some(tool) = tools.iter().find(|t| t["function"]["name"] == call.name) else {
                    continue;
                };
                let schema = &tool["function"]["parameters"];
                if let Some(required) = schema["required"].as_array() {
                    for key in required.iter().filter_map(Value::as_str) {
                        let value = &input[key];
                        let valid = match schema["properties"][key]["type"].as_str() {
                            Some("string") => value.is_string(),
                            Some("integer") => value.is_i64() || value.is_u64(),
                            Some("number") => value.is_number(),
                            Some("boolean") => value.is_boolean(),
                            Some("array") => value.is_array(),
                            Some("object") => value.is_object(),
                            _ => input.get(key).is_some(),
                        };
                        if !valid {
                            return Err(Incomplete::new("invalid_tool_call",
                                format!("Missing or invalid required argument '{key}' for {}. No calls in this batch ran.", call.name)));
                        }
                    }
                }
            }
            return Ok(inputs);
        }
        let text = self.text.trim();
        if text.is_empty() {
            let reasoning = ["reasoning_content", "reasoning", "reasoning_details"]
                .iter()
                .any(|key| self.metadata.contains_key(*key));
            return Err(Incomplete::new(
                "empty_response",
                if reasoning {
                    "The model returned reasoning without an answer or tool call."
                } else {
                    "The server returned no answer or tool call."
                },
            ));
        }
        // A Qwen tool envelope in content is untrusted text. Keep examples in prose
        // and fenced code alone. Never turn generated markup into executable calls.
        if let Some(payload) = text.strip_prefix("<tool_call>") {
            if payload.trim_start().starts_with(['{', '<']) {
                return Err(Incomplete::new("unstructured_tool_call",
                    "The model wrote a tool call as text. It was not run. Check the server's tool template."));
            }
        }
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_required_types_block_dispatch() {
        let tools = [
            json!({"function":{"name":"ask_user_interview","parameters":{
                "properties":{"questions":{"type":"array"}},"required":["questions"]
            }}}),
        ];
        for invalid in [json!(null), json!(42), json!({})] {
            let mut reply = StreamOutcome::default();
            reply.append_calls(&[
                json!({"function":{"name":"ask_user_interview","arguments":{"questions":invalid}}}),
            ]);
            assert!(reply.checked_inputs(&tools).is_err());
        }
    }
}
