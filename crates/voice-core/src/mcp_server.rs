//! The device as an MCP server (Streamable HTTP, tools only), the part that doesn't touch the
//! network: one JSON-RPC message in, its answer out. No sessions and no event streams: every
//! request is answered with one JSON body.

use serde_json::{Map, Value, json};

/// The protocol versions answered, newest first. A client asking for another gets the newest.
pub const VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

/// What to send back for a POSTed message.
#[derive(Clone, Debug, PartialEq)]
pub enum Reply {
    /// A request's answer: `200` with this JSON body.
    Answer(Value),
    /// A notification, or a client's answer to something: `202` with no body.
    Accepted,
}

/// A tool's outcome: text for the agent, or why it failed (also text for the agent).
pub type Outcome = Result<String, String>;

/// What the server offers. `call` returns `None` for a name that isn't a tool.
pub struct Server<'a, T, C>
where
    T: FnOnce() -> Vec<Value>,
    C: FnOnce(&str, &Map<String, Value>) -> Option<Outcome>,
{
    pub name: &'a str,
    pub version: &'a str,
    /// Told to the agent when it connects.
    pub instructions: &'a str,
    /// The tools, in MCP's form ([`tool`]).
    pub tools: T,
    pub call: C,
}

/// An MCP tool definition from a chat-completions one (`chat::function_tool`), marked as
/// only reading.
pub fn tool(function_tool: &Value) -> Option<Value> {
    let function = function_tool.get("function")?;
    Some(json!({
        "name": function.get("name")?.as_str()?,
        "description": function.get("description").and_then(Value::as_str).unwrap_or(""),
        "inputSchema": function.get("parameters").filter(|p| p.is_object()).cloned().unwrap_or_else(|| json!({ "type": "object" })),
        "annotations": { "readOnlyHint": true, "openWorldHint": false },
    }))
}

fn error(id: Value, code: i64, message: &str) -> Reply {
    Reply::Answer(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }))
}

/// Answers one POSTed body.
pub fn handle<T, C>(body: &str, server: Server<'_, T, C>) -> Reply
where
    T: FnOnce() -> Vec<Value>,
    C: FnOnce(&str, &Map<String, Value>) -> Option<Outcome>,
{
    let Ok(message) = serde_json::from_str::<Value>(body) else {
        return error(Value::Null, PARSE_ERROR, "the body isn't JSON");
    };
    let Value::Object(message) = message else {
        // Batches went with protocol 2025-06-18; one message a request.
        return error(Value::Null, INVALID_REQUEST, "send one JSON-RPC message per request");
    };
    let Some(method) = message.get("method").and_then(Value::as_str) else {
        // The client's answer to a request (this server makes none).
        return if message.contains_key("result") || message.contains_key("error") {
            Reply::Accepted
        } else {
            error(message.get("id").cloned().unwrap_or(Value::Null), INVALID_REQUEST, "no method")
        };
    };
    let id = match message.get("id") {
        Some(id @ (Value::String(_) | Value::Number(_))) => id.clone(),
        Some(_) => return error(Value::Null, INVALID_REQUEST, "the id must be a string or a number"),
        None => return Reply::Accepted, // a notification
    };
    let params = message.get("params");
    let result = match method {
        "initialize" => {
            let asked = params.and_then(|p| p.get("protocolVersion")).and_then(Value::as_str);
            let version = asked.filter(|v| VERSIONS.contains(v)).unwrap_or(VERSIONS[0]);
            json!({
                "protocolVersion": version,
                "capabilities": { "tools": {} },
                "serverInfo": { "name": server.name, "version": server.version },
                "instructions": server.instructions,
            })
        }
        "ping" => json!({}),
        "tools/list" => json!({ "tools": (server.tools)() }),
        "tools/call" => {
            let Some(name) = params.and_then(|p| p.get("name")).and_then(Value::as_str) else {
                return error(id, INVALID_PARAMS, "the tool's name is missing");
            };
            let none = Map::new();
            let arguments = match params.and_then(|p| p.get("arguments")) {
                None | Some(Value::Null) => &none,
                Some(Value::Object(arguments)) => arguments,
                Some(_) => return error(id, INVALID_PARAMS, "the arguments must be an object"),
            };
            let Some(outcome) = (server.call)(name, arguments) else {
                return error(id, INVALID_PARAMS, &format!("unknown tool: {name:.80}"));
            };
            let (text, failed) = match outcome {
                Ok(text) => (text, false),
                Err(why) => (why, true),
            };
            json!({ "content": [{ "type": "text", "text": text }], "isError": failed })
        }
        _ => return error(id, METHOD_NOT_FOUND, &format!("unknown method: {method:.80}")),
    };
    Reply::Answer(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::function_tool;

    fn ask(body: &str) -> Reply {
        handle(
            body,
            Server {
                name: "w7c",
                version: "1.2.3",
                instructions: "Notes.",
                tools: || vec![tool(&function_tool("notes_list", "Lists them.", json!({ "type": "object", "properties": {} }))).unwrap()],
                call: |name, args| match name {
                    "notes_list" => Some(Ok(format!("listed {}", args.len()))),
                    "notes_get" => Some(Err("no notes are saved".into())),
                    _ => None,
                },
            },
        )
    }

    fn answer(body: &str) -> Value {
        match ask(body) {
            Reply::Answer(value) => value,
            Reply::Accepted => panic!("no answer to {body}"),
        }
    }

    #[test]
    fn a_client_connects_and_lists_the_tools() {
        let hello = answer(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{}}}"#);
        assert_eq!(hello["id"], 1);
        assert_eq!(hello["result"]["protocolVersion"], "2025-03-26", "the client's version when it's one of ours");
        assert_eq!(hello["result"]["serverInfo"], json!({ "name": "w7c", "version": "1.2.3" }));
        assert_eq!(hello["result"]["capabilities"], json!({ "tools": {} }));
        assert_eq!(hello["result"]["instructions"], "Notes.");
        let newer = answer(r#"{"jsonrpc":"2.0","id":"a","method":"initialize","params":{"protocolVersion":"2099-01-01"}}"#);
        assert_eq!((&newer["id"], &newer["result"]["protocolVersion"]), (&json!("a"), &json!(VERSIONS[0])));
        assert_eq!(ask(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#), Reply::Accepted);
        assert_eq!(answer(r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#)["result"], json!({}));
        let tools = answer(r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#);
        assert_eq!(
            tools["result"]["tools"],
            json!([{
                "name": "notes_list",
                "description": "Lists them.",
                "inputSchema": { "type": "object", "properties": {} },
                "annotations": { "readOnlyHint": true, "openWorldHint": false },
            }])
        );
    }

    #[test]
    fn tools_are_called_and_their_failures_are_results() {
        let listed = answer(r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"notes_list","arguments":{"a":1}}}"#);
        assert_eq!(listed["result"], json!({ "content": [{ "type": "text", "text": "listed 1" }], "isError": false }));
        let bare = answer(r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"notes_list"}}"#);
        assert_eq!(bare["result"]["content"][0]["text"], "listed 0");
        let failed = answer(r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"notes_get"}}"#);
        assert_eq!(failed["result"], json!({ "content": [{ "type": "text", "text": "no notes are saved" }], "isError": true }));
        // Not a tool here, whatever the device's assistant can do.
        let unknown = answer(r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"set_volume","arguments":{"level":100}}}"#);
        assert_eq!((unknown["error"]["code"].as_i64(), unknown.get("result")), (Some(INVALID_PARAMS), None));
        let wrong = answer(r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"notes_list","arguments":[1]}}"#);
        assert_eq!(wrong["error"]["code"], INVALID_PARAMS);
        assert_eq!(answer(r#"{"jsonrpc":"2.0","id":9,"method":"tools/call"}"#)["error"]["code"], INVALID_PARAMS);
    }

    #[test]
    fn what_isnt_a_request_is_refused_or_ignored() {
        assert_eq!(answer("not json")["error"]["code"], PARSE_ERROR);
        assert_eq!(answer("not json")["id"], Value::Null);
        assert_eq!(answer(r#"[{"jsonrpc":"2.0","id":1,"method":"ping"}]"#)["error"]["code"], INVALID_REQUEST);
        assert_eq!(answer(r#"{"jsonrpc":"2.0","id":1}"#)["error"]["code"], INVALID_REQUEST);
        assert_eq!(answer(r#"{"jsonrpc":"2.0","id":{"a":1},"method":"ping"}"#)["error"]["code"], INVALID_REQUEST);
        let unknown = answer(r#"{"jsonrpc":"2.0","id":1,"method":"resources/list"}"#);
        assert_eq!((unknown["id"].as_i64(), unknown["error"]["code"].as_i64()), (Some(1), Some(METHOD_NOT_FOUND)));
        // A notification gets no answer even when it isn't known; nor does a client's answer.
        assert_eq!(ask(r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":3}}"#), Reply::Accepted);
        assert_eq!(ask(r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"notes_list"}}"#), Reply::Accepted);
        assert_eq!(ask(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#), Reply::Accepted);
    }

    #[test]
    fn a_tool_definition_needs_a_name() {
        assert_eq!(tool(&json!({ "type": "function", "function": { "description": "x" } })), None);
        let bare = tool(&json!({ "type": "function", "function": { "name": "t" } })).unwrap();
        assert_eq!(bare["inputSchema"], json!({ "type": "object" }));
    }
}
