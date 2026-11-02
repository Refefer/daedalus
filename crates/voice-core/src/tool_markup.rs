//! Tool calls that reach the reply text as markup instead of through the tool-call channel.
//!
//! Some models (Qwen among them) write calls as `<tool_call>{"name": …, "arguments": …}</tool_call>`
//! or `<function=NAME><parameter=KEY>VALUE</parameter></function>` (also `<invoke name="NAME">`
//! and `<parameter name="KEY">`). An endpoint whose tool parser misses the dialect either leaves
//! the whole call in the text, or keeps the call's name and drops its arguments, which then fall
//! through into the text as parameter tags. Some write a bare JSON object as the whole reply
//! (`{"tool": "end_conversation", "args": {}}`, `{"name": …, "arguments": …}`). Either way the
//! markup must never be spoken.
//!
//! [`MarkupFilter`] holds the markup back from the streamed text; [`recover`] then turns it into
//! calls: whole calls when the endpoint returned none, or the arguments of a call that arrived
//! empty. Values take the type the tool's schema gives them. When the markup can't be used, the
//! model is asked once to make the call again ([`RETRY_NUDGE`]). The same approach as mad-agent's
//! `RecoverNonNativeToolCalls`.

use serde_json::{Map, Value};

use crate::chat::ToolCall;

/// Openers and the closer that ends what they open. `<function=` also appears inside a
/// `<tool_call>`; the outer one decides where the block ends.
const OPENERS: [(&str, &str); 6] = [
    ("<tool_call>", "</tool_call>"),
    ("<function=", "</function>"),
    ("<invoke ", "</invoke>"),
    ("<invoke>", "</invoke>"),
    ("<parameter=", "</parameter>"),
    ("<parameter ", "</parameter>"),
];
/// Closers on their own: leftovers of calls the endpoint took.
const CLOSERS: [&str; 4] = ["</tool_call>", "</function>", "</invoke>", "</parameter>"];
/// Markup longer than this is given up on (the rest is dropped, not spoken).
const MAX_MARKUP: usize = 16 * 1024;

/// What the model is told when its reply had tool-call markup that couldn't be used.
pub const RETRY_NUDGE: &str = "Your last reply wrote a tool call as text (as JSON, or with <tool_call>, <function=…> or \
<parameter=…> tags), so it did not run. Make the call again with the tool-calling interface, not in your reply text.";

/// Takes tool-call markup out of a streamed reply (even when tags are split across chunks) and
/// keeps it for [`recover`].
#[derive(Debug, Default)]
pub struct MarkupFilter {
    pending: String,
    /// The closer of the block being held.
    inside: Option<&'static str>,
    markup: String,
    /// Some text has been let through (a reply can only be a bare JSON call from its start).
    started: bool,
    /// The reply began like JSON (`{`, or a code fence): all of it is held until the end, then
    /// it's either a call or text after all.
    bare: Option<String>,
}

impl MarkupFilter {
    /// The text without markup.
    pub fn push(&mut self, chunk: &str) -> String {
        if let Some(held) = &mut self.bare {
            held.push_str(chunk);
            return String::new();
        }
        if !self.started {
            let head = format!("{}{chunk}", self.pending);
            let lead = head.trim_start();
            if lead.is_empty() {
                self.pending = head;
                return String::new();
            }
            if lead.starts_with('{') || lead.starts_with("```") {
                self.pending.clear();
                self.bare = Some(head);
                return String::new();
            }
            self.started = true;
        }
        self.pending.push_str(chunk);
        let mut out = String::new();
        loop {
            if let Some(close) = self.inside {
                if let Some(i) = self.pending.find(close) {
                    let end = i + close.len();
                    self.keep(end);
                    self.inside = None;
                    continue;
                }
                let cut = self.pending.len() - partial_suffix_len(&self.pending, close);
                self.keep(cut);
                return out;
            }
            let opener = OPENERS.iter().filter_map(|&(open, close)| self.pending.find(open).map(|i| (i, close))).min();
            let closer = CLOSERS.iter().filter_map(|&close| self.pending.find(close).map(|i| (i, close))).min();
            // Whichever comes first: a block to hold, or a closer on its own.
            let opener = opener.filter(|&(i, _)| closer.is_none_or(|(j, _)| i <= j));
            match (opener, closer) {
                (Some((i, close)), _) => {
                    out.push_str(&self.pending[..i]);
                    self.pending.drain(..i);
                    self.inside = Some(close);
                }
                (_, Some((j, close))) => {
                    out.push_str(&self.pending[..j]);
                    self.pending.drain(..j);
                    self.keep(close.len());
                }
                (None, None) => {
                    let keep = OPENERS
                        .iter()
                        .map(|(open, _)| *open)
                        .chain(CLOSERS)
                        .map(|tag| partial_suffix_len(&self.pending, tag))
                        .max()
                        .unwrap_or(0);
                    let cut = self.pending.len() - keep;
                    out.push_str(&self.pending[..cut]);
                    self.pending.drain(..cut);
                    return out;
                }
            }
        }
    }

    /// The rest of the text, and all the markup held back.
    pub fn finish(&mut self) -> (String, String) {
        if let Some(held) = self.bare.take() {
            // A whole reply that is one call-shaped JSON object (in a code fence or not) is
            // markup; anything else was text after all, said late.
            let body = held.trim().trim_start_matches("```json").trim_start_matches("```").trim_end_matches("```").trim();
            return match json_call(body) {
                Some(_) => (String::new(), format!("<tool_call>{body}</tool_call>")),
                None => (held, String::new()),
            };
        }
        let rest = std::mem::take(&mut self.pending);
        let text = if self.inside.take().is_some() {
            self.markup.push_str(&rest);
            String::new()
        } else {
            rest
        };
        (text, std::mem::take(&mut self.markup))
    }

    /// Moves `pending[..end]` to the markup.
    fn keep(&mut self, end: usize) {
        if self.markup.len() < MAX_MARKUP {
            self.markup.push_str(&self.pending[..end]);
        }
        self.pending.drain(..end);
    }
}

/// Length of the longest suffix of `s` that is a proper prefix of `tag`.
fn partial_suffix_len(s: &str, tag: &str) -> usize {
    (1..tag.len())
        .rev()
        .find(|&n| s.len() >= n && s.is_char_boundary(s.len() - n) && tag.starts_with(&s[s.len() - n..]))
        .unwrap_or(0)
}

/// The calls to run, and what happened (for the log).
#[derive(Debug, Default, PartialEq)]
pub struct Recovery {
    pub calls: Vec<ToolCall>,
    pub log: Vec<String>,
    /// The markup held a call that couldn't be used: worth asking the model again.
    pub retry: bool,
}

/// The round's calls: `native` as the endpoint returned them, completed or added to from the
/// `markup` the reply carried. `tools` are the definitions the request offered.
pub fn recover(native: Vec<ToolCall>, markup: &str, tools: &[Value]) -> Recovery {
    let mut recovery = Recovery { calls: native, ..Recovery::default() };
    for call in &mut recovery.calls {
        if let Some((arguments, dropped)) = repair_arguments(&call.arguments) {
            recovery.log.push(format!("repaired the arguments of {}: dropped {dropped:.80?} after the object", call.name));
            call.arguments = arguments;
        }
    }
    if markup.trim().is_empty() {
        return recovery;
    }
    let written = Written::parse(markup);
    if recovery.calls.is_empty() {
        // Nothing came through the channel: the written calls are the calls.
        for (i, call) in written.calls.into_iter().enumerate() {
            let Some(schema) = schema_of(tools, &call.name) else {
                recovery.log.push(format!("a written call to {} names no offered tool", call.name));
                recovery.retry = true;
                continue;
            };
            let arguments = match call.arguments {
                Arguments::Json(text) => text,
                Arguments::Tags(tags) => match typed(&tags, schema) {
                    Ok(map) => Value::Object(map).to_string(),
                    Err(why) => {
                        recovery.log.push(format!("a written call to {} wasn't usable: {why}", call.name));
                        recovery.retry = true;
                        continue;
                    }
                },
            };
            recovery.log.push(format!("ran a call to {} written as text", call.name));
            recovery.calls.push(ToolCall { id: format!("text_call_{i}"), name: call.name, arguments });
        }
        if recovery.calls.is_empty() && !written.loose.is_empty() {
            recovery.log.push("parameter tags without a call".into());
            recovery.retry = true;
        }
        if written.unreadable {
            recovery.log.push(format!("unreadable tool-call markup: {:.200}", markup.trim()));
            recovery.retry |= recovery.calls.is_empty();
        }
        return recovery;
    }

    // Calls came through: only fill in ones that arrived without arguments.
    let empty: Vec<usize> = (0..recovery.calls.len()).filter(|&i| is_empty_arguments(&recovery.calls[i].arguments)).collect();
    for &i in &empty {
        let name = recovery.calls[i].name.clone();
        let Some(schema) = schema_of(tools, &name) else { continue };
        // Tags in a wrapper naming this call, else loose tags when this is the only empty call.
        let named: Vec<&WrittenCall> = written.calls.iter().filter(|c| c.name == name).collect();
        let tags = match (named.as_slice(), empty.len()) {
            ([one], _) => match &one.arguments {
                Arguments::Tags(tags) => tags.clone(),
                Arguments::Json(text) => {
                    recovery.calls[i].arguments = text.clone();
                    recovery.log.push(format!("filled the empty call to {name} from its text"));
                    continue;
                }
            },
            ([], 1) if !written.loose.is_empty() => written.loose.clone(),
            _ => continue,
        };
        if required(schema).iter().all(|r| !tags.iter().any(|(k, _)| k == r)) && !required(schema).is_empty() {
            recovery.log.push(format!("the tags beside the empty call to {name} miss its required arguments"));
            continue;
        }
        match typed(&tags, schema) {
            Ok(map) => {
                recovery.log.push(format!(
                    "filled the empty call to {name} from tags in the text ({})",
                    map.keys().cloned().collect::<Vec<_>>().join(", ")
                ));
                recovery.calls[i].arguments = Value::Object(map).to_string();
            }
            Err(why) => recovery.log.push(format!("the tags beside the empty call to {name} weren't usable: {why}")),
        }
    }
    recovery
}

/// Arguments that aren't JSON but start with a complete object: the object, and what followed it.
/// Some servers' streamed tool calls end with junk after a correct object (a stray `}`, or a
/// last parameter appended after the object closed); the object is what the model meant, less
/// at most that last parameter.
fn repair_arguments(arguments: &str) -> Option<(String, String)> {
    if serde_json::from_str::<Value>(arguments).is_ok() {
        return None;
    }
    let mut values = serde_json::Deserializer::from_str(arguments).into_iter::<Value>();
    let Some(Ok(object @ Value::Object(_))) = values.next() else { return None };
    let rest = arguments[values.byte_offset()..].trim();
    Some((object.to_string(), rest.to_owned()))
}

fn is_empty_arguments(arguments: &str) -> bool {
    let a = arguments.trim();
    a.is_empty() || serde_json::from_str::<Value>(a).is_ok_and(|v| v.as_object().is_some_and(Map::is_empty))
}

/// The `parameters` schema of the offered tool called `name`.
fn schema_of<'a>(tools: &'a [Value], name: &str) -> Option<&'a Value> {
    tools.iter().find(|t| t.pointer("/function/name").and_then(Value::as_str) == Some(name)).map(|t| &t["function"]["parameters"])
}

fn required(schema: &Value) -> Vec<&str> {
    schema["required"].as_array().map(|r| r.iter().filter_map(Value::as_str).collect()).unwrap_or_default()
}

/// Tag values as the schema's types: a value reads as JSON when its property isn't a string
/// (`3`, `true`, `["a"]`), and stays text otherwise. A key the schema doesn't declare, or one
/// given twice, makes the call unusable.
fn typed(tags: &[(String, String)], schema: &Value) -> Result<Map<String, Value>, String> {
    let properties = schema["properties"].as_object();
    let mut map = Map::new();
    for (key, raw) in tags {
        let property = match properties {
            Some(p) => p.get(key).ok_or_else(|| format!("no argument called {key}"))?,
            None => &Value::Null,
        };
        if map.contains_key(key) {
            return Err(format!("{key} given twice"));
        }
        let value = match property["type"].as_str() {
            Some("string") => Value::String(raw.clone()),
            _ => match serde_json::from_str::<Value>(raw.trim()) {
                Ok(v) if !v.is_string() => v,
                _ => Value::String(raw.clone()),
            },
        };
        map.insert(key.clone(), value);
    }
    Ok(map)
}

#[derive(Debug, PartialEq)]
enum Arguments {
    Json(String),
    Tags(Vec<(String, String)>),
}

#[derive(Debug, PartialEq)]
struct WrittenCall {
    name: String,
    arguments: Arguments,
}

/// What a reply's markup says.
#[derive(Debug, Default, PartialEq)]
struct Written {
    calls: Vec<WrittenCall>,
    /// Parameter tags outside any call.
    loose: Vec<(String, String)>,
    /// Markup that didn't read as either.
    unreadable: bool,
}

impl Written {
    fn parse(markup: &str) -> Written {
        let mut written = Written::default();
        let mut rest = markup;
        let mut outside = String::new();
        loop {
            // The next call: `<function=NAME>`, `<invoke name="NAME">`, or a JSON `<tool_call>`.
            let next = [
                rest.find("<function=").map(|i| (i, Kind::Function)),
                rest.find("<invoke").map(|i| (i, Kind::Invoke)),
                rest.find("<tool_call>").filter(|&i| rest[i + "<tool_call>".len()..].trim_start().starts_with('{')).map(|i| (i, Kind::Json)),
            ]
            .into_iter()
            .flatten()
            .min_by_key(|(i, _)| *i);
            let Some((at, kind)) = next else {
                outside.push_str(rest);
                break;
            };
            outside.push_str(&rest[..at]);
            rest = &rest[at..];
            match kind {
                Kind::Json => {
                    let body = &rest["<tool_call>".len()..];
                    let end = body.find("</tool_call>").unwrap_or(body.len());
                    match json_call(body[..end].trim()) {
                        Some(call) => written.calls.push(call),
                        None => written.unreadable = true,
                    }
                    rest = body.get(end + "</tool_call>".len()..).unwrap_or("");
                }
                Kind::Function | Kind::Invoke => {
                    let Some(gt) = rest.find('>') else {
                        written.unreadable = true;
                        break;
                    };
                    let (close, name) = match kind {
                        Kind::Function => ("</function>", &rest["<function=".len()..gt]),
                        _ => ("</invoke>", attribute(&rest[..gt], "name").unwrap_or("")),
                    };
                    let body_end = rest[gt + 1..].find(close).map_or(rest.len(), |e| gt + 1 + e);
                    let body = &rest[gt + 1..body_end];
                    let name = name.trim().trim_matches(['"', '\'']).to_owned();
                    match parameters(body) {
                        Some(tags) if !name.is_empty() => written.calls.push(WrittenCall { name, arguments: Arguments::Tags(tags) }),
                        _ => written.unreadable = true,
                    }
                    rest = rest.get(body_end + close.len()..).unwrap_or("");
                }
            }
        }
        match parameters(&outside) {
            Some(tags) => written.loose = tags,
            None => written.unreadable = true,
        }
        let leftover = strip_tags(&outside);
        if !leftover.trim().is_empty() && written.loose.is_empty() && written.calls.is_empty() {
            written.unreadable = true;
        }
        written
    }
}

enum Kind {
    Json,
    Function,
    Invoke,
}

/// `{"name": …, "arguments": {…} | "…"}`, with `tool` or `function` for the name and
/// `parameters`, `args` or `input` for the arguments, or OpenAI's `{"function": {…}}`.
fn json_call(body: &str) -> Option<WrittenCall> {
    let value: Value = serde_json::from_str(body).ok()?;
    if let Some(inner @ Value::Object(_)) = value.get("function") {
        return json_call(&inner.to_string());
    }
    let name = ["name", "tool", "function"].iter().find_map(|k| value.get(*k)?.as_str())?.trim().to_owned();
    let arguments = match ["arguments", "parameters", "args", "input"].iter().find_map(|k| value.get(*k)) {
        Some(Value::String(s)) => s.clone(),
        Some(v @ Value::Object(_)) => v.to_string(),
        _ => "{}".into(),
    };
    (!name.is_empty()).then_some(WrittenCall { name, arguments: Arguments::Json(arguments) })
}

/// Every `<parameter=KEY>VALUE</parameter>` / `<parameter name="KEY">VALUE</parameter>` in
/// `text`; `None` if one has no closing tag. Values lose the newlines that pad them.
fn parameters(text: &str) -> Option<Vec<(String, String)>> {
    let mut tags = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find("<parameter") {
        let after = &rest[at + "<parameter".len()..];
        let gt = after.find('>')?;
        let head = &after[..gt];
        let key = match head.strip_prefix('=') {
            Some(key) => key.trim().trim_matches(['"', '\'']),
            None if head.starts_with(char::is_whitespace) => attribute(head, "name")?,
            // `<parameters>` and the like are text.
            None => {
                rest = after;
                continue;
            }
        };
        let body = &after[gt + 1..];
        let end = body.find("</parameter>")?;
        let value = body[..end].strip_prefix('\n').unwrap_or(&body[..end]);
        let value = value.strip_suffix('\n').unwrap_or(value);
        if !key.is_empty() {
            tags.push((key.to_owned(), value.to_owned()));
        }
        rest = &body[end + "</parameter>".len()..];
    }
    Some(tags)
}

/// The value of `name="…"` (or `'…'`) in a tag's head.
fn attribute<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    let at = head.find(&format!("{name}="))?;
    let rest = &head[at + name.len() + 1..];
    let quote = rest.chars().next().filter(|c| *c == '"' || *c == '\'')?;
    let rest = &rest[1..];
    Some(&rest[..rest.find(quote)?])
}

/// The text with the recognised tags (and what parameters hold) taken out.
fn strip_tags(text: &str) -> String {
    let mut out = text.to_owned();
    for tag in CLOSERS.iter().chain(&["<tool_call>"]) {
        out = out.replace(tag, "");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reply_that_is_a_bare_json_call_is_a_call() {
        let tools = vec![crate::chat::function_tool("end_conversation", "End.", serde_json::json!({ "type": "object", "properties": {} }))];
        let mut filter = MarkupFilter::default();
        let mut said = String::new();
        for chunk in ["  {\"tool\": \"end_", "conversation\", \"args\": {\"description\": \"Wrapping up\"}}"] {
            said.push_str(&filter.push(chunk));
        }
        let (rest, markup) = filter.finish();
        assert_eq!((said.as_str(), rest.as_str()), ("", ""), "nothing of it is spoken");
        let recovery = recover(Vec::new(), &markup, &tools);
        assert_eq!(recovery.calls.len(), 1);
        assert_eq!(recovery.calls[0].name, "end_conversation");
        assert_eq!(recovery.calls[0].arguments, r#"{"description":"Wrapping up"}"#);

        // In a code fence, OpenAI's shape.
        let mut filter = MarkupFilter::default();
        filter.push("```json\n{\"function\": {\"name\": \"end_conversation\", \"arguments\": \"{}\"}}\n```");
        let (rest, markup) = filter.finish();
        assert!(rest.is_empty());
        assert_eq!(recover(Vec::new(), &markup, &tools).calls[0].name, "end_conversation");

        // JSON that isn't a call is said after all; ordinary replies stream as before.
        let mut filter = MarkupFilter::default();
        filter.push("{\"high\": 63}");
        assert_eq!(filter.finish(), ("{\"high\": 63}".to_owned(), String::new()));
        let mut filter = MarkupFilter::default();
        assert_eq!(filter.push("Sure: {\"tool\": 1}"), "Sure: {\"tool\": 1}");
    }
    use serde_json::json;

    /// The reply fed a few characters at a time.
    fn filter(reply: &str, step: usize) -> (String, String) {
        let mut f = MarkupFilter::default();
        let chars: Vec<char> = reply.chars().collect();
        let mut text: String = chars.chunks(step).map(|c| f.push(&c.iter().collect::<String>())).collect();
        let (rest, markup) = f.finish();
        text.push_str(&rest);
        (text, markup)
    }

    fn tools() -> Vec<Value> {
        vec![
            crate::chat::function_tool(
                "timer_set",
                "",
                json!({ "type": "object", "properties": { "label": { "type": "string" }, "seconds": { "type": "integer" } },
                        "required": ["seconds"] }),
            ),
            crate::chat::function_tool(
                "ui_show",
                "",
                json!({ "type": "object", "properties": { "title": { "type": "string" }, "cards": { "type": "array" } },
                        "required": ["cards"] }),
            ),
            crate::chat::function_tool("notes_get", "", json!({ "type": "object", "properties": { "id": { "type": "string" } } })),
        ]
    }

    fn call(name: &str, arguments: &str) -> ToolCall {
        ToolCall { id: "call_0".into(), name: name.into(), arguments: arguments.into() }
    }

    #[test]
    fn markup_never_reaches_the_text() {
        for step in [1, 2, 5, 1000] {
            let (text, markup) = filter("Sure.\n<tool_call>\n<function=timer_set>\n<parameter=seconds>\n180\n</parameter>\n</function>\n</tool_call> Done", step);
            assert_eq!(text, "Sure.\n Done");
            assert!(markup.starts_with("<tool_call>") && markup.ends_with("</tool_call>"));
            // Leftovers of a call the endpoint took: stray closers and loose parameters.
            let (text, markup) = filter("Here.\n<parameter name=\"cards\">[{}]</parameter>\n</function>\n</tool_call> a < b, <parameters> ok", step);
            assert_eq!(text, "Here.\n\n\n a < b, <parameters> ok");
            assert_eq!(markup, "<parameter name=\"cards\">[{}]</parameter></function></tool_call>");
        }
    }

    #[test]
    fn whole_written_calls_run_with_typed_arguments() {
        let markup = "<tool_call><function=timer_set><parameter=label>\ntea\n</parameter><parameter=seconds>\n180\n</parameter></function></tool_call>\
                      <tool_call>{\"name\": \"notes_get\", \"arguments\": {\"id\": \"2026\"}}</tool_call>\
                      <invoke name=\"notes_get\"><parameter name=\"id\">2026</parameter></invoke>";
        let r = recover(vec![], markup, &tools());
        assert_eq!(r.calls.len(), 3);
        assert_eq!(serde_json::from_str::<Value>(&r.calls[0].arguments).unwrap(), json!({ "label": "tea", "seconds": 180 }));
        assert_eq!(r.calls[1].arguments, r#"{"id":"2026"}"#);
        assert_eq!(r.calls[2].arguments, r#"{"id":"2026"}"#, "a string property stays a string");
        assert!(!r.retry);
    }

    #[test]
    fn an_empty_native_call_gets_its_arguments_from_the_text() {
        let markup = "<parameter=cards>\n[{\"title\": \"A\"}]\n</parameter></function></tool_call>";
        let r = recover(vec![call("ui_show", "{}")], markup, &tools());
        assert_eq!(serde_json::from_str::<Value>(&r.calls[0].arguments).unwrap(), json!({ "cards": [{ "title": "A" }] }));
        // Missing the required argument, or naming one the tool doesn't have: left alone.
        let r = recover(vec![call("ui_show", "")], "<parameter=title>A</parameter>", &tools());
        assert_eq!(r.calls[0].arguments, "");
        let r = recover(vec![call("ui_show", "{}")], "<parameter=cards>[]</parameter><parameter=colour>red</parameter>", &tools());
        assert_eq!(r.calls[0].arguments, "{}");
        // A call that has its arguments is never touched.
        let r = recover(vec![call("ui_show", r#"{"cards":[]}"#)], "<parameter=cards>[1]</parameter>", &tools());
        assert_eq!(r.calls[0].arguments, r#"{"cards":[]}"#);
    }

    #[test]
    fn arguments_with_junk_after_the_object_are_repaired() {
        // As a server's streamed calls arrived: a stray brace, or the last parameter after the end.
        let r = recover(vec![call("ui_show", r#"{"title": "T", "cards": [{"widgets": []}]}}"#)], "", &tools());
        assert_eq!(r.calls[0].arguments, r#"{"title":"T","cards":[{"widgets":[]}]}"#);
        assert!(r.log[0].starts_with("repaired the arguments of ui_show"), "{:?}", r.log);
        let r = recover(vec![call("ui_show", r#"{"cards": []}, "description": "Showing it"}"#)], "", &tools());
        assert_eq!(r.calls[0].arguments, r#"{"cards":[]}"#);
        // Valid, or not starting with a whole object: left alone.
        for arguments in [r#"{"cards": []}"#, r#"{"cards": ["#, "", "[1]"] {
            let r = recover(vec![call("ui_show", arguments)], "", &tools());
            assert_eq!((r.calls[0].arguments.as_str(), r.log.len()), (arguments, 0));
        }
    }

    #[test]
    fn unusable_markup_asks_again() {
        assert!(recover(vec![], "<tool_call>oops</tool_call>", &tools()).retry);
        assert!(recover(vec![], "<function=launch_rocket></function>", &tools()).retry);
        assert!(recover(vec![], "<parameter=seconds>5</parameter>", &tools()).retry);
        assert_eq!(recover(vec![], "", &tools()), Recovery::default());
    }
}
