//! A tiny re-implementation of the subset of zod v4 used by server-pdf's
//! schemas: same parse output (shape key order, defaults, stripping) and the
//! same English issue messages and ordering.

use crate::json::{js_key_order, js_num};
use serde_json::{Map, Value};

pub enum S {
    Str(Option<usize>),
    Num {
        min: Option<f64>,
        max: Option<f64>,
        int: bool,
    },
    Bool,
    Enum(&'static [&'static str]),
    Literal(&'static str),
    Array(Box<S>, Option<usize>),
    Record,
    Union(Vec<S>),
    Obj(Vec<(&'static str, F)>, bool),
}

pub struct F {
    pub s: S,
    pub optional: bool,
    pub default: Option<Value>,
}

pub fn req(s: S) -> F {
    F {
        s,
        optional: false,
        default: None,
    }
}
pub fn opt(s: S) -> F {
    F {
        s,
        optional: true,
        default: None,
    }
}
pub fn def(s: S, d: Value) -> F {
    F {
        s,
        optional: false,
        default: Some(d),
    }
}
pub fn num() -> S {
    S::Num {
        min: None,
        max: None,
        int: false,
    }
}
pub fn num_min(m: f64) -> S {
    S::Num {
        min: Some(m),
        max: None,
        int: false,
    }
}
pub fn str_() -> S {
    S::Str(None)
}

#[derive(Debug, Clone)]
pub struct Issue {
    pub path: Vec<String>,
    pub message: String,
    pub code: &'static str,
    pub expected: Option<String>,
}

pub fn parsed_type(v: Option<&Value>) -> &'static str {
    match v {
        None => "undefined",
        Some(Value::Null) => "null",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Number(_)) => "number",
        Some(Value::String(_)) => "string",
        Some(Value::Array(_)) => "array",
        Some(Value::Object(_)) => "object",
    }
}

fn type_issue(path: &[String], expected: &str, v: Option<&Value>, out: &mut Vec<Issue>) {
    out.push(Issue {
        path: path.to_vec(),
        message: format!(
            "Invalid input: expected {}, received {}",
            expected,
            parsed_type(v)
        ),
        code: "invalid_type",
        expected: Some(expected.to_string()),
    });
}

fn push(path: &[String], code: &'static str, msg: String, out: &mut Vec<Issue>) {
    out.push(Issue {
        path: path.to_vec(),
        message: msg,
        code,
        expected: None,
    });
}

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

pub fn parse(
    s: &S,
    v: Option<&Value>,
    path: &mut Vec<String>,
    out: &mut Vec<Issue>,
) -> Option<Value> {
    match s {
        S::Str(min) => match v {
            Some(Value::String(st)) => {
                if let Some(m) = min {
                    if utf16_len(st) < *m {
                        push(
                            path,
                            "too_small",
                            format!("Too small: expected string to have >={} characters", m),
                            out,
                        );
                    }
                }
                v.cloned()
            }
            _ => {
                type_issue(path, "string", v, out);
                None
            }
        },
        S::Num { min, max, int } => match v {
            Some(Value::Number(n)) => {
                let f = n.as_f64().unwrap_or(0.0);
                if *int && (f.fract() != 0.0 || f.abs() > 9_007_199_254_740_991.0) {
                    type_issue(path, "int", v, out);
                    return v.cloned();
                }
                if let Some(m) = min {
                    if f < *m {
                        push(
                            path,
                            "too_small",
                            format!("Too small: expected number to be >={}", js_num(*m)),
                            out,
                        );
                    }
                }
                if let Some(m) = max {
                    if f > *m {
                        push(
                            path,
                            "too_big",
                            format!("Too big: expected number to be <={}", js_num(*m)),
                            out,
                        );
                    }
                }
                v.cloned()
            }
            _ => {
                type_issue(path, "number", v, out);
                None
            }
        },
        S::Bool => match v {
            Some(Value::Bool(_)) => v.cloned(),
            _ => {
                type_issue(path, "boolean", v, out);
                None
            }
        },
        S::Enum(vals) => match v {
            Some(Value::String(st)) if vals.contains(&st.as_str()) => v.cloned(),
            _ => {
                let list: Vec<String> = vals.iter().map(|x| format!("\"{}\"", x)).collect();
                push(
                    path,
                    "invalid_value",
                    format!("Invalid option: expected one of {}", list.join("|")),
                    out,
                );
                None
            }
        },
        S::Literal(l) => match v {
            Some(Value::String(st)) if st == l => v.cloned(),
            _ => {
                push(
                    path,
                    "invalid_value",
                    format!("Invalid input: expected \"{}\"", l),
                    out,
                );
                None
            }
        },
        S::Array(item, min) => match v {
            Some(Value::Array(a)) => {
                let mut res = Vec::with_capacity(a.len());
                let before = out.len();
                for (i, x) in a.iter().enumerate() {
                    path.push(i.to_string());
                    let r = parse(item, Some(x), path, out);
                    path.pop();
                    res.push(r.unwrap_or(Value::Null));
                }
                if let Some(m) = min {
                    if a.len() < *m && out.len() == before {
                        push(
                            path,
                            "too_small",
                            format!("Too small: expected array to have >={} items", m),
                            out,
                        );
                    }
                }
                Some(Value::Array(res))
            }
            _ => {
                type_issue(path, "array", v, out);
                None
            }
        },
        S::Record => match v {
            Some(Value::Object(m)) => {
                let mut res = Map::new();
                for (k, x) in js_key_order(m) {
                    res.insert(k.clone(), x.clone());
                }
                Some(Value::Object(res))
            }
            _ => {
                type_issue(path, "record", v, out);
                None
            }
        },
        S::Union(opts) => {
            for o in opts {
                let mut tmp = Vec::new();
                let r = parse(o, v, path, &mut tmp);
                if tmp.is_empty() {
                    return r;
                }
            }
            push(path, "invalid_union", "Invalid input".into(), out);
            None
        }
        S::Obj(fields, strict) => {
            let m = match v {
                Some(Value::Object(m)) => m,
                _ => {
                    type_issue(path, "object", v, out);
                    return None;
                }
            };
            let mut res = Map::new();
            for (k, f) in fields {
                let x = m.get(*k);
                if x.is_none() {
                    if let Some(d) = &f.default {
                        res.insert(k.to_string(), d.clone());
                        continue;
                    }
                    if f.optional {
                        continue;
                    }
                }
                path.push(k.to_string());
                let r = parse(&f.s, x, path, out);
                path.pop();
                if let Some(r) = r {
                    res.insert(k.to_string(), r);
                }
            }
            if *strict {
                let unknown: Vec<String> = js_key_order(m)
                    .into_iter()
                    .filter(|(k, _)| !fields.iter().any(|(fk, _)| fk == k))
                    .map(|(k, _)| format!("\"{}\"", k))
                    .collect();
                if !unknown.is_empty() {
                    let msg = format!(
                        "Unrecognized key{}: {}",
                        if unknown.len() > 1 { "s" } else { "" },
                        unknown.join(", ")
                    );
                    push(path, "unrecognized_keys", msg, out);
                }
            }
            Some(Value::Object(res))
        }
    }
}

/// Parse a whole value; returns output or the list of issues.
pub fn run(s: &S, v: Option<&Value>) -> Result<Value, Vec<Issue>> {
    let mut issues = Vec::new();
    let mut path = Vec::new();
    let r = parse(s, v, &mut path, &mut issues);
    if issues.is_empty() {
        Ok(r.unwrap_or(Value::Null))
    } else {
        Err(issues)
    }
}

/// MCP SDK `formatIssue` joined with ", ".
pub fn format_sdk(issues: &[Issue]) -> String {
    issues
        .iter()
        .map(|i| {
            if i.path.is_empty() {
                i.message.clone()
            } else {
                format!("{}: {}", i.path.join("."), i.message)
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

// ------------------------------------------------------------ tool schemas

pub const ACTIONS: &[&str] = &[
    "navigate",
    "search",
    "find",
    "search_navigate",
    "zoom",
    "add_annotations",
    "update_annotations",
    "remove_annotations",
    "highlight_text",
    "fill_form",
    "get_text",
    "get_screenshot",
    "get_viewer_state",
    "save_as",
];

pub const MAX_CHUNK_BYTES: f64 = 512.0 * 1024.0;
pub const DEFAULT_PDF: &str = "https://arxiv.org/pdf/1706.03762";

fn command_fields(action_optional: bool) -> Vec<(&'static str, F)> {
    vec![
        (
            "action",
            if action_optional {
                opt(S::Enum(ACTIONS))
            } else {
                req(S::Enum(ACTIONS))
            },
        ),
        ("page", opt(num_min(1.0))),
        ("query", opt(str_())),
        ("matchIndex", opt(num_min(0.0))),
        (
            "scale",
            opt(S::Num {
                min: Some(0.5),
                max: Some(3.0),
                int: false,
            }),
        ),
        ("annotations", opt(S::Array(Box::new(S::Record), None))),
        ("ids", opt(S::Array(Box::new(str_()), None))),
        ("color", opt(str_())),
        ("content", opt(str_())),
        (
            "fields",
            opt(S::Array(
                Box::new(S::Obj(
                    vec![
                        ("name", req(str_())),
                        ("value", req(S::Union(vec![str_(), S::Bool]))),
                    ],
                    false,
                )),
                None,
            )),
        ),
        (
            "intervals",
            opt(S::Array(
                Box::new(S::Obj(
                    vec![("start", opt(num_min(1.0))), ("end", opt(num_min(1.0)))],
                    false,
                )),
                None,
            )),
        ),
        ("path", opt(str_())),
        ("overwrite", opt(S::Bool)),
    ]
}

pub fn tool_schema(name: &str) -> Option<S> {
    Some(match name {
        "list_pdfs" => S::Obj(vec![], false),
        "read_pdf_bytes" => S::Obj(
            vec![
                ("url", req(str_())),
                ("offset", def(num_min(0.0), Value::from(0))),
                (
                    "byteCount",
                    def(
                        S::Num {
                            min: Some(1.0),
                            max: Some(MAX_CHUNK_BYTES),
                            int: false,
                        },
                        Value::from(524288),
                    ),
                ),
            ],
            false,
        ),
        "display_pdf" => S::Obj(
            vec![
                ("url", def(str_(), Value::from(DEFAULT_PDF))),
                ("page", def(num_min(1.0), Value::from(1))),
                ("elicit_form_inputs", def(S::Bool, Value::Bool(false))),
            ],
            false,
        ),
        "interact" => {
            let mut f = vec![("viewUUID", req(str_()))];
            f.extend(command_fields(true));
            f.push((
                "commands",
                opt(S::Array(
                    Box::new(S::Obj(command_fields(false), false)),
                    None,
                )),
            ));
            S::Obj(f, false)
        }
        "submit_page_data" => S::Obj(
            vec![
                ("requestId", req(str_())),
                (
                    "pages",
                    req(S::Array(
                        Box::new(S::Obj(
                            vec![
                                ("page", req(num())),
                                ("text", opt(str_())),
                                ("image", opt(str_())),
                            ],
                            false,
                        )),
                        None,
                    )),
                ),
            ],
            false,
        ),
        "submit_save_data" => S::Obj(
            vec![
                ("requestId", req(str_())),
                ("data", opt(str_())),
                ("error", opt(str_())),
            ],
            false,
        ),
        "submit_viewer_state" => S::Obj(
            vec![
                ("requestId", req(str_())),
                ("state", opt(str_())),
                ("error", opt(str_())),
            ],
            false,
        ),
        "poll_pdf_commands" => S::Obj(vec![("viewUUID", req(str_()))], false),
        "save_pdf" => S::Obj(vec![("url", req(str_())), ("data", req(str_()))], false),
        _ => return None,
    })
}

// ------------------------------------------------------------ annotations

const ANN_TYPES: &[&str] = &[
    "highlight",
    "underline",
    "strikethrough",
    "note",
    "rectangle",
    "circle",
    "line",
    "freetext",
    "stamp",
    "image",
];
const UPD_TYPES: &[&str] = &[
    "highlight",
    "underline",
    "strikethrough",
    "note",
    "rectangle",
    "circle",
    "line",
    "freetext",
    "stamp",
    "image",
    "imported",
];

fn rect() -> S {
    S::Obj(
        vec![
            ("x", req(num())),
            ("y", req(num())),
            ("width", req(num())),
            ("height", req(num())),
        ],
        true,
    )
}

/// Shape of each annotation type: (key, schema, optional). For update schemas
/// every key except type/id becomes optional and some min(1)s are dropped.
fn ann_shape(t: &'static str, update: bool) -> Vec<(&'static str, F)> {
    let page = || S::Num {
        min: Some(1.0),
        max: None,
        int: true,
    };
    let o = |s: S| if update { opt(s) } else { req(s) };
    let mut v: Vec<(&'static str, F)> =
        vec![("type", req(S::Literal(t))), ("id", req(S::Str(Some(1))))];
    if t == "imported" {
        v.push(("x", opt(num())));
        v.push(("y", opt(num())));
        v.push(("width", opt(num())));
        v.push(("height", opt(num())));
        return v;
    }
    v.push(("page", o(page())));
    match t {
        "highlight" => {
            v.push(("rects", o(S::Array(Box::new(rect()), Some(1)))));
            v.push(("color", opt(str_())));
            v.push(("content", opt(str_())));
        }
        "underline" | "strikethrough" => {
            v.push(("rects", o(S::Array(Box::new(rect()), Some(1)))));
            v.push(("color", opt(str_())));
        }
        "note" => {
            v.push(("x", o(num())));
            v.push(("y", o(num())));
            v.push((
                "content",
                if update {
                    opt(str_())
                } else {
                    req(S::Str(Some(1)))
                },
            ));
            v.push(("color", opt(str_())));
        }
        "rectangle" | "circle" => {
            v.push(("x", o(num())));
            v.push(("y", o(num())));
            v.push(("width", o(num())));
            v.push(("height", o(num())));
            v.push(("color", opt(str_())));
            v.push(("fillColor", opt(str_())));
            if t == "rectangle" {
                v.push(("rotation", opt(num())));
            }
        }
        "line" => {
            v.push(("x1", o(num())));
            v.push(("y1", o(num())));
            v.push(("x2", o(num())));
            v.push(("y2", o(num())));
            v.push(("color", opt(str_())));
        }
        "freetext" => {
            v.push(("x", o(num())));
            v.push(("y", o(num())));
            v.push((
                "content",
                if update {
                    opt(str_())
                } else {
                    req(S::Str(Some(1)))
                },
            ));
            v.push(("fontSize", opt(num())));
            v.push(("color", opt(str_())));
        }
        "stamp" => {
            v.push(("x", o(num())));
            v.push(("y", o(num())));
            v.push((
                "label",
                if update {
                    opt(str_())
                } else {
                    req(S::Str(Some(1)))
                },
            ));
            v.push(("color", opt(str_())));
            v.push(("rotation", opt(num())));
        }
        "image" => {
            v.push(("imageUrl", opt(S::Str(Some(1)))));
            v.push(("imageData", opt(S::Str(Some(1)))));
            v.push(("x", opt(num())));
            v.push(("y", opt(num())));
            v.push(("width", opt(num())));
            v.push(("height", opt(num())));
            v.push(("mimeType", opt(str_())));
            v.push(("rotation", opt(num())));
            v.push(("aspect", opt(S::Enum(&["preserve", "ignore"]))));
        }
        _ => {}
    }
    v
}

/// AnnotationDefSchema / AnnotationUpdateSchema `.safeParse`.
pub fn parse_annotation(v: &Value, update: bool) -> Result<Value, Vec<Issue>> {
    let types = if update { UPD_TYPES } else { ANN_TYPES };
    let m = match v {
        Value::Object(m) => m,
        _ => {
            let mut out = Vec::new();
            type_issue(&[], "object", Some(v), &mut out);
            return Err(out);
        }
    };
    let t = match m.get("type") {
        Some(Value::String(s)) if types.contains(&s.as_str()) => {
            *types.iter().find(|x| **x == s).unwrap_or(&"highlight")
        }
        _ => {
            let opts: Vec<String> = types.iter().map(|o| format!("'{}'", o)).collect();
            return Err(vec![Issue {
                path: vec!["type".into()],
                message: format!("Invalid discriminator value. Expected {}", opts.join(" | ")),
                code: "invalid_union",
                expected: None,
            }]);
        }
    };
    let schema = S::Obj(ann_shape(t, update), true);
    let out = run(&schema, Some(v))?;
    if !update && t == "image" {
        let nullish = |k: &str| matches!(out.get(k), None | Some(Value::Null));
        if nullish("imageUrl") && nullish("imageData") {
            return Err(vec![Issue {
                path: vec!["imageUrl".into()],
                message: "image requires imageUrl or imageData".into(),
                code: "custom",
                expected: None,
            }]);
        }
    }
    Ok(out)
}

/// `formatAnnotationIssues(index, type, error)`
pub fn format_annotation_issues(index: usize, ty: Option<&Value>, issues: &[Issue]) -> String {
    let joined = issues
        .iter()
        .map(|i| {
            format!(
                "{}: {}",
                if i.path.is_empty() {
                    "(def)".to_string()
                } else {
                    i.path.join(".")
                },
                i.message
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    let t = match ty {
        Some(Value::String(s)) => format!(" ({})", s),
        _ => String::new(),
    };
    format!("annotations[{}]{}: {}", index, t, joined)
}

/// Pretty JSON of zod issues as the SDK puts them in protocol-level errors.
pub fn issues_json(issues: &[Issue]) -> String {
    let mut s = String::from("[\n");
    for (n, i) in issues.iter().enumerate() {
        s.push_str("  {\n");
        if let Some(e) = &i.expected {
            s.push_str(&format!("    \"expected\": \"{}\",\n", e));
        }
        s.push_str(&format!("    \"code\": \"{}\",\n", i.code));
        s.push_str("    \"path\": [\n");
        for (k, p) in i.path.iter().enumerate() {
            s.push_str("      ");
            s.push_str(&crate::json::to_string(&Value::String(p.clone())));
            if k + 1 < i.path.len() {
                s.push(',');
            }
            s.push('\n');
        }
        s.push_str("    ],\n");
        s.push_str(&format!(
            "    \"message\": {}\n",
            crate::json::to_string(&Value::String(i.message.clone()))
        ));
        s.push_str("  }");
        if n + 1 < issues.len() {
            s.push(',');
        }
        s.push('\n');
    }
    s.push(']');
    s
}
