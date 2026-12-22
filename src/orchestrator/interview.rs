//! The `ask_user_interview` method: request types, parsing, validation and summary.

use super::*;

pub const DEFAULT_INTERVIEW_TIMEOUT_MS: u64 = 600_000;

const MAX_INTERVIEW_QUESTIONS: usize = 16;

/// Kind of question rendered by the native interactive interview modal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionKind {
    SingleChoice,
    MultiChoice,
    Text,
}

/// A selectable option for a single-choice or multi-choice interview question.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InterviewOption {
    pub label: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub value: Option<String>,
}

/// Single normalized question in an interactive user interview request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InterviewQuestion {
    pub id: String,
    pub prompt: String,
    #[serde(default)]
    pub header: String,
    pub kind: QuestionKind,
    #[serde(default)]
    pub options: Vec<InterviewOption>,
    #[serde(default)]
    pub allow_other: bool,
    #[serde(default = "default_true")]
    pub required: bool,
    #[serde(default)]
    pub default: Option<Value>,
}

/// Normalized interactive interview request accepted by `ask_user_interview`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InterviewRequest {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: String,
    pub questions: Vec<InterviewQuestion>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

/// Structured answer for one interview question.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct InterviewAnswer {
    #[serde(default)]
    pub selected: Vec<String>,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub value: Value,
}

/// Structured response returned from `ask_user_interview`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct InterviewResponse {
    pub cancelled: bool,
    pub timed_out: bool,
    pub answers: BTreeMap<String, InterviewAnswer>,
    #[serde(default)]
    pub summary: String,
}

/// Callback invoked when `ask_user_interview` needs interactive UI collection.
/// Arguments: `(caller_label, request)`.
pub type InterviewHandler =
    Arc<dyn Fn(&str, &InterviewRequest) -> Result<InterviewResponse, String> + Send + Sync>;

/// Validate and normalize an incoming `ask_user_interview` JSON payload.
pub fn parse_interview_request(params: &Value) -> Result<InterviewRequest, String> {
    let obj = params
        .as_object()
        .ok_or_else(|| "Interview request must be a JSON object".to_string())?;

    let title = match obj.get("title") {
        None | Some(Value::Null) => String::new(),
        Some(v) => v
            .as_str()
            .ok_or_else(|| "Interview 'title' must be a string".to_string())?
            .trim()
            .to_string(),
    };
    let description = match obj.get("description") {
        None | Some(Value::Null) => String::new(),
        Some(v) => v
            .as_str()
            .ok_or_else(|| "Interview 'description' must be a string".to_string())?
            .trim()
            .to_string(),
    };
    let timeout_ms = match obj.get("timeout_ms") {
        None | Some(Value::Null) => Some(DEFAULT_INTERVIEW_TIMEOUT_MS),
        Some(v) => {
            let raw = v
                .as_u64()
                .ok_or_else(|| "Interview 'timeout_ms' must be a non-negative integer".to_string())?;
            if raw == 0 {
                Some(0)
            } else {
                Some(raw.max(1000))
            }
        }
    };

    let raw_questions = obj
        .get("questions")
        .and_then(Value::as_array)
        .ok_or_else(|| "Interview requires a non-empty 'questions' array".to_string())?;
    if raw_questions.is_empty() {
        return Err("Interview 'questions' cannot be empty".to_string());
    }
    if raw_questions.len() > MAX_INTERVIEW_QUESTIONS {
        return Err(format!(
            "Interview accepts at most {MAX_INTERVIEW_QUESTIONS} questions (got {})",
            raw_questions.len()
        ));
    }

    let mut seen_ids = HashSet::new();
    let mut questions = Vec::with_capacity(raw_questions.len());
    for (idx, q_val) in raw_questions.iter().enumerate() {
        let q_obj = q_val
            .as_object()
            .ok_or_else(|| format!("Question {} must be a JSON object", idx + 1))?;

        let prompt = q_obj
            .get("prompt")
            .or_else(|| q_obj.get("question"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("Question {} requires a non-empty 'prompt'", idx + 1))?
            .to_string();

        let header = match q_obj.get("header") {
            None | Some(Value::Null) => String::new(),
            Some(v) => v
                .as_str()
                .ok_or_else(|| format!("Question {} 'header' must be a string", idx + 1))?
                .trim()
                .to_string(),
        };

        let id = match q_obj.get("id") {
            None | Some(Value::Null) => format!("q{}", idx + 1),
            Some(v) => {
                let s = v
                    .as_str()
                    .ok_or_else(|| format!("Question {} 'id' must be a string", idx + 1))?
                    .trim();
                if s.is_empty() {
                    format!("q{}", idx + 1)
                } else {
                    s.to_string()
                }
            }
        };
        if !seen_ids.insert(id.clone()) {
            return Err(format!("Duplicate interview question id '{id}'"));
        }

        let mut options = Vec::new();
        if let Some(opts_val) = q_obj.get("options") {
            if !opts_val.is_null() {
                let arr = opts_val
                    .as_array()
                    .ok_or_else(|| format!("Question '{id}' 'options' must be an array"))?;
                for (oi, item) in arr.iter().enumerate() {
                    if let Some(s) = item.as_str() {
                        let lbl = s.trim();
                        if lbl.is_empty() {
                            return Err(format!(
                                "Question '{id}' option {} label cannot be empty",
                                oi + 1
                            ));
                        }
                        options.push(InterviewOption {
                            label: lbl.to_string(),
                            description: String::new(),
                            value: None,
                        });
                    } else if let Some(o) = item.as_object() {
                        let lbl = o
                            .get("label")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .ok_or_else(|| {
                                format!(
                                    "Question '{id}' option {} requires a non-empty 'label'",
                                    oi + 1
                                )
                            })?;
                        let desc = match o.get("description") {
                            None | Some(Value::Null) => String::new(),
                            Some(v) => v
                                .as_str()
                                .ok_or_else(|| {
                                    format!(
                                        "Question '{id}' option {} 'description' must be a string",
                                        oi + 1
                                    )
                                })?
                                .trim()
                                .to_string(),
                        };
                        let val = match o.get("value") {
                            None | Some(Value::Null) => None,
                            Some(v) => {
                                let s = v
                                    .as_str()
                                    .ok_or_else(|| {
                                        format!(
                                            "Question '{id}' option {} 'value' must be a string",
                                            oi + 1
                                        )
                                    })?
                                    .trim();
                                if s.is_empty() {
                                    None
                                } else {
                                    Some(s.to_string())
                                }
                            }
                        };
                        options.push(InterviewOption {
                            label: lbl.to_string(),
                            description: desc,
                            value: val,
                        });
                    } else {
                        return Err(format!(
                            "Question '{id}' option {} must be a string or object",
                            oi + 1
                        ));
                    }
                }
            }
        }

        let multi_select = q_obj
            .get("multi_select")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let kind = match q_obj.get("kind") {
            None | Some(Value::Null) => {
                if multi_select {
                    QuestionKind::MultiChoice
                } else if !options.is_empty() {
                    QuestionKind::SingleChoice
                } else {
                    QuestionKind::Text
                }
            }
            Some(v) => {
                let raw_kind = v
                    .as_str()
                    .ok_or_else(|| format!("Question '{id}' 'kind' must be a string"))?
                    .trim()
                    .to_ascii_lowercase();
                match raw_kind.as_str() {
                    "single_choice" | "single" => QuestionKind::SingleChoice,
                    "multi_choice" | "multi" => QuestionKind::MultiChoice,
                    "text" | "free_text" => QuestionKind::Text,
                    other => {
                        return Err(format!(
                            "Question '{id}' has unknown kind '{other}' (expected single_choice, multi_choice, or text)"
                        ));
                    }
                }
            }
        };

        if matches!(kind, QuestionKind::SingleChoice | QuestionKind::MultiChoice)
            && options.is_empty()
        {
            return Err(format!(
                "Question '{id}' of kind {:?} requires at least one option",
                kind
            ));
        }

        let allow_other = match q_obj.get("allow_other") {
            None | Some(Value::Null) => {
                !matches!(kind, QuestionKind::Text)
            }
            Some(v) => v
                .as_bool()
                .ok_or_else(|| format!("Question '{id}' 'allow_other' must be a boolean"))?,
        };

        let required = match q_obj.get("required") {
            None | Some(Value::Null) => true,
            Some(v) => v
                .as_bool()
                .ok_or_else(|| format!("Question '{id}' 'required' must be a boolean"))?,
        };

        let default = match q_obj.get("default") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(Value::String(s.clone())),
            Some(Value::Array(arr)) => {
                for item in arr {
                    if !item.is_string() {
                        return Err(format!(
                            "Question '{id}' array 'default' entries must be strings"
                        ));
                    }
                }
                Some(Value::Array(arr.clone()))
            }
            Some(_) => {
                return Err(format!(
                    "Question '{id}' 'default' must be a string or array of strings"
                ));
            }
        };

        questions.push(InterviewQuestion {
            id,
            prompt,
            header,
            kind,
            options,
            allow_other,
            required,
            default,
        });
    }

    Ok(InterviewRequest {
        title,
        description,
        questions,
        timeout_ms,
    })
}

/// Format a deterministic human-readable `Q: ...\nA: ...` summary for `resp`.
/// Returns an empty string if `resp.cancelled` or `resp.timed_out`.
pub fn build_interview_summary(req: &InterviewRequest, resp: &InterviewResponse) -> String {
    if resp.cancelled || resp.timed_out {
        return String::new();
    }
    let mut blocks = Vec::new();
    for q in &req.questions {
        let ans_display = match resp.answers.get(&q.id) {
            Some(ans) => {
                if !ans.selected.is_empty() {
                    if !ans.text.trim().is_empty()
                        && !ans.selected.iter().any(|s| s == ans.text.trim())
                    {
                        format!("{} ({})", ans.selected.join(", "), ans.text.trim())
                    } else {
                        ans.selected.join(", ")
                    }
                } else if !ans.text.trim().is_empty() {
                    ans.text.trim().to_string()
                } else if let Some(s) = ans.value.as_str().filter(|s| !s.trim().is_empty()) {
                    s.trim().to_string()
                } else if let Some(arr) = ans.value.as_array() {
                    let parts: Vec<&str> = arr
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .collect();
                    if parts.is_empty() {
                        "(skipped)".to_string()
                    } else {
                        parts.join(", ")
                    }
                } else {
                    "(skipped)".to_string()
                }
            }
            None => "(skipped)".to_string(),
        };
        blocks.push(format!("Q: {}\nA: {ans_display}", q.prompt));
    }
    blocks.join("\n\n")
}

impl OrchestratorInner {
    pub(super) fn ask_user_interview(&self, caller: &Caller, params: &Value) -> Result<Value, String> {
        let req = parse_interview_request(params)?;
        let caller_label = {
            let (lock, _) = &*self.state;
            let st = lock.lock().unwrap();
            caller
                .id
                .as_ref()
                .and_then(|cid| st.subagents.iter().find(|r| r.id == *cid))
                .map(|r| {
                    let lbl = r.label.trim();
                    if lbl.is_empty() {
                        r.id.clone()
                    } else {
                        lbl.to_string()
                    }
                })
                .unwrap_or_else(|| "Main session".to_string())
        };
        let handler = self.interview_handler.as_ref().ok_or_else(|| {
            "Interactive interview UI is not available in this session".to_string()
        })?;
        // Never hold `self.state` mutex while awaiting interactive UI input.
        let mut resp = handler(&caller_label, &req)?;
        if resp.cancelled || resp.timed_out {
            resp.summary.clear();
        } else if resp.summary.trim().is_empty() {
            resp.summary = build_interview_summary(&req, &resp);
        }
        serde_json::to_value(&resp)
            .map_err(|e| format!("Failed to serialize interview response: {e}"))
    }
}
