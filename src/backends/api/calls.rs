//! Assemble provider deltas and validate the whole batch before dispatch.

use super::*;

impl StreamOutcome {
    pub(super) fn append_calls(&mut self, calls: &[Value]) {
        if self.incomplete.is_some() {
            return;
        }
        // An index or ID can recur across deltas, but each element of a
        // single tool_calls array must describe a different invocation.
        let mut seen = HashSet::new();
        for (pos, tc) in calls.iter().enumerate() {
            let position = (calls.len() > 1).then_some(pos);
            if let Err(reason) = self.append_call(tc, position) {
                self.incomplete = Some(format!("Invalid tool call: {reason}."));
                return;
            }
            if position.is_some() && !seen.insert(self.last_call) {
                self.incomplete = Some("Duplicate tool call index or ID.".into());
                return;
            }
        }
    }

    fn append_call(&mut self, tc: &Value, position: Option<usize>) -> Result<(), &'static str> {
        let index = match &tc["index"] {
            Value::Null => None,
            n => Some(n.as_u64().ok_or("invalid index")?),
        };
        let id = match &tc["id"] {
            Value::Null => None,
            Value::String(s) if !s.trim().is_empty() => Some(s.as_str()),
            _ => return Err("invalid ID"),
        };
        if !tc["type"].is_null() && tc["type"] != "function" {
            return Err("unsupported type");
        }
        let function = &tc["function"];
        if tc.get("function").is_some() && !function.is_object() {
            return Err("invalid function");
        }
        let name = match &function["name"] {
            Value::Null => "",
            Value::String(s) => s,
            _ => return Err("invalid function name"),
        };
        // IDs and signatures can arrive separately. Don't silently absorb
        // an empty anonymous entry into a previous, valid invocation.
        let args = function.get("arguments");
        if name.is_empty()
            && args.is_none()
            && id.is_none()
            && tc["extra_content"].is_null()
            && tc["thought_signature"].is_null()
        {
            return Err("empty function delta");
        }

        // A lone anonymous continuation follows the last call, a parallel
        // batch follows array order. A new named anonymous call can reuse
        // the same tool once the previous arguments are complete.
        let slot = if let Some(index) = index {
            self.tool_calls.iter().position(|c| c.index == index)
        } else if let Some(id) = id {
            self.tool_calls.iter().position(|c| c.id == id)
        } else {
            let i = position.unwrap_or(self.last_call);
            self.tool_calls.get(i).and_then(|previous| {
                let new_call = !name.is_empty()
                    && previous.arguments.trim_end().ends_with('}')
                    && serde_json::from_str::<serde::de::IgnoredAny>(&previous.arguments).is_ok();
                (!new_call).then_some(i)
            })
        };
        self.last_call = slot.unwrap_or_else(|| {
            let i = self.tool_calls.len();
            self.tool_calls.push(ToolCallAccum {
                index: index.unwrap_or(i as u64),
                ..Default::default()
            });
            i
        });
        let call = &mut self.tool_calls[self.last_call];
        if let Some(id) = id {
            if call.id.is_empty() {
                call.id = id.into();
            } else if call.id != id {
                return Err("ID changed for an existing index");
            }
        }
        copy_signatures(tc, &mut call.metadata);
        if call.name != name {
            call.name.push_str(name);
        }
        match args {
            None => {}
            Some(Value::String(part)) => call.arguments.push_str(part),
            // A complete object must never overwrite an earlier fragment.
            Some(args @ Value::Object(_)) if call.arguments.is_empty() => {
                call.arguments = args.to_string();
            }
            Some(_) => return Err("invalid or conflicting arguments"),
        }
        Ok(())
    }

    /// Return inputs in exactly the same order as tool_calls. Parser errors
    /// can include provider data, so report only the call number and reason.
    pub(super) fn validated_inputs(&self) -> Result<Vec<Value>, String> {
        if let Some(reason) = &self.incomplete {
            return Err(reason.clone());
        }
        let mut indices = HashSet::new();
        let mut ids = HashSet::new();
        let mut inputs = Vec::with_capacity(self.tool_calls.len());
        for (i, call) in self.tool_calls.iter().enumerate() {
            let invalid = |reason: &str| format!("Invalid tool call {}: {reason}.", i + 1);
            if call.index >= self.tool_calls.len() as u64 || !indices.insert(call.index) {
                return Err(invalid("missing or duplicate index"));
            }
            if !call.id.is_empty() && !ids.insert(&call.id) {
                return Err(invalid("duplicate ID"));
            }
            if call.name.trim().is_empty() {
                return Err(invalid("missing function name"));
            }
            let input = serde_json::from_str::<Value>(&call.arguments)
                .map_err(|_| invalid("missing or malformed arguments"))?;
            if !input.is_object() {
                return Err(invalid("arguments must be a JSON object"));
            }
            inputs.push(input);
        }
        Ok(inputs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parallel_fragments_keep_their_arguments_and_signatures() {
        let mut out = StreamOutcome::default();
        out.append_calls(&[
            json!({"index":1,"id":"b","type":"function","function":{"name":"list","arguments":""}}),
            json!({"index":0,"id":"a","function":{"name":"read_","arguments":r#"{"path":"a"#},
                "extra_content":{"google":{"thought_signature":"opaque"}}}),
        ]);
        out.append_calls(&[json!({"id":"a","function":{"name":"file","arguments":" b"}})]);
        out.append_calls(&[
            json!({"index":0,"function":{"name":"read_file","arguments":r#""}"#}}),
            json!({"index":1,"id":"b","function":{"arguments":{}}}),
        ]);
        out.append_calls(&[json!({"index":1,"thought_signature":"sig"})]);
        out.tool_calls.sort_by_key(|c| c.index);
        assert_eq!(
            out.validated_inputs().unwrap(),
            [json!({"path":"a b"}), json!({})]
        );
        assert_eq!(out.tool_calls[0].name, "read_file");
        assert_eq!(out.tool_calls[0].arguments, r#"{"path":"a b"}"#);
        assert_eq!(
            out.tool_calls[0].metadata["extra_content"]["google"]["thought_signature"],
            "opaque"
        );
        assert_eq!(out.tool_calls[1].metadata["thought_signature"], "sig");
    }

    #[test]
    fn anonymous_fragments_follow_array_order_and_completed_calls_stay_separate() {
        let mut out = StreamOutcome::default();
        out.append_calls(&[
            json!({"function":{"name":"list","arguments":"{"}}),
            json!({"function":{"name":"read","arguments":"{"}}),
        ]);
        out.append_calls(&[
            json!({"function":{"arguments":"}"}}),
            json!({"function":{"arguments":r#""n":1}"#}}),
        ]);
        out.append_calls(&[json!({"function":{"name":"read","arguments":{"n":2}}})]);
        assert_eq!(
            out.validated_inputs().unwrap(),
            [json!({}), json!({"n":1}), json!({"n":2})]
        );
    }

    #[test]
    fn one_bad_call_rejects_the_whole_batch_without_disclosing_inputs() {
        for args in [
            json!(""),
            json!("   "),
            json!(r#"{"private":1"#),
            json!("{broken}"),
            json!("{}{}"),
            json!("[]"),
            json!("null"),
            json!("true"),
            json!("1"),
            json!(r#""private""#),
            json!(null),
            json!(["private"]),
            json!(42),
            json!(false),
        ] {
            let mut out = StreamOutcome::default();
            out.append_calls(&[
                json!({"id":"a","function":{"name":"list","arguments":"{}"}}),
                json!({"id":"b","function":{"name":"read","arguments":args}}),
            ]);
            let error = out.validated_inputs().unwrap_err();
            assert!(!error.contains("private"));
        }
    }

    #[test]
    fn malformed_call_fields_are_rejected() {
        let valid = json!({"name":"list","arguments":"{}"});
        for tc in [
            json!(null),
            json!({}),
            json!({"function":{}}),
            json!({"function":false}),
            json!({"type":"other","function":valid}),
            json!({"function":{"name":"list"}}),
            json!({"function":{"arguments":{}}}),
            json!({"function":{"name":"  ","arguments":{}}}),
            json!({"function":{"name":1,"arguments":{}}}),
            json!({"id":42,"function":valid}),
            json!({"id":" ","function":valid}),
            json!({"index":-1,"function":valid}),
            json!({"index":"0","function":valid}),
            json!({"index":2,"function":valid}),
        ] {
            let mut out = StreamOutcome::default();
            out.append_calls(&[json!({"id":"a","function":valid})]);
            out.append_calls(&[tc]);
            assert!(out.validated_inputs().is_err());
        }
    }

    #[test]
    fn later_objects_cannot_repair_invalid_deltas_or_replace_prior_arguments() {
        for args in [json!(null), json!(" {"), json!({"private":true})] {
            let mut out = StreamOutcome::default();
            out.append_calls(&[json!({"index":0,"function":{"name":"list","arguments":args}})]);
            out.append_calls(&[json!({"index":0,"function":{"arguments":{}}})]);
            assert!(out.validated_inputs().is_err());
        }
    }

    #[test]
    fn rejects_conflicting_ids_indices_and_duplicate_entries_even_when_fragments_fit() {
        for (first, second) in [
            (json!({"index":0,"id":"a"}), json!({"index":0,"id":"b"})),
            (json!({"index":0,"id":"a"}), json!({"index":1,"id":"a"})),
            (json!({"index":1}), json!({"id":"b"})),
        ] {
            let mut out = StreamOutcome::default();
            for mut tc in [first, second] {
                tc["function"] = json!({"name":"list","arguments":{}});
                out.append_calls(&[tc]);
            }
            assert!(out.validated_inputs().is_err());
        }

        for mut tc in [json!({"id":"a"}), json!({"index":0})] {
            let mut out = StreamOutcome::default();
            tc["function"] = json!({"name":"list","arguments":"{"});
            let mut end = tc.clone();
            end["function"] = json!({"arguments":"}"});
            out.append_calls(&[tc, end]);
            assert!(out.validated_inputs().is_err());
        }
    }
}
