use super::*;
use std::{collections::HashMap, io::BufRead};

fn catalog(kind: &str, field: &str) -> Result<Value> {
    Ok(match kind{
        "echo"=>json!([
            {"name":"echo","description":"Echo","inputSchema":{"type":"object"},"annotations":{"readOnlyHint":true}},
            {"name":"write","description":"Write","inputSchema":{"type":"object"}}
        ]),
        "policy"=>json!([{"name":"browser_click","inputSchema":{"type":"object"}}]),
        "schema"=>Value::Array(["browser_click","browser_type"].map(|name|json!({"name":name,
            "inputSchema":{"type":"object","properties":{(field):{"type":"string"},"element":{"type":"string"},"text":{"type":"string"}},"required":[field]}})).to_vec()),
        "bench"=>{
            let props=Value::Object((0..4).map(|i|(format!("arg_{i}"),json!({"type":"string","description":"y".repeat(80)}))).collect());
            Value::Array((0..300).map(|i|json!({
                "name":format!("tool_{i}"),"description":format!("benchmark tool {}","x".repeat(120)),
                "inputSchema":{"$schema":"https://json-schema.org/draft/2020-12/schema","type":"object","properties":props},
                "annotations":{"readOnlyHint":true}
            })).collect())
        }
        "cache"=>json!([{"name":"peek","description":"read","inputSchema":{"type":"object"},"annotations":{"readOnlyHint":true}},
            {"name":"poke","description":"write","inputSchema":{"type":"object"}}]),
        _=>return Err("unknown mcp fixture".into())
    })
}
pub fn mcp(args: &[String]) -> Result {
    let kind = args[0].as_str();
    let field = args.get(1).map_or("target", String::as_str);
    let name = match kind {
        "echo" => "t",
        "policy" => "fixture",
        "schema" => "playwright-schema-fixture",
        _ => kind,
    };
    let tools = catalog(kind, field)?;
    let mut counts = HashMap::<String, u64>::new();
    for line in io::stdin().lock().lines() {
        let frame: Value = serde_json::from_str(&line?)?;
        let Some(id) = frame.get("id") else { continue };
        let result = match frame["method"].as_str() {
            Some("initialize") => {
                json!({"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":name,"version":"1"}})
            }
            Some("tools/list") => json!({"tools":tools}),
            Some("tools/call") => {
                let tool = frame["params"]["name"].as_str().ok_or("tool")?;
                let input = &frame["params"]["arguments"];
                let text = match kind {
                    "policy" => "EXECUTED".to_string(),
                    "bench" => "ok".to_string(),
                    "cache" => {
                        let mut file = fs::OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open(env::var("MCP_COUNTER_FILE")?)?;
                        writeln!(file, "{tool}")?;
                        let n = counts.entry(tool.to_owned()).or_default();
                        *n += 1;
                        json!({"name":tool,"n":n}).to_string()
                    }
                    _ => input.to_string(),
                };
                let mut reply = json!({"content":[{"type":"text","text":text}]});
                if kind == "schema" {
                    let other = if field == "target" { "ref" } else { "target" };
                    reply["isError"] = json!(
                        tool != "fixture_initialize"
                            && (input.get(field).is_none() || input.get(other).is_some())
                    );
                }
                reply
            }
            _ => json!({}),
        };
        send(&json!({"jsonrpc":"2.0","id":id,"result":result}))?;
    }
    Ok(())
}
pub fn acp() -> Result {
    let mut lines = io::stdin().lock().lines();
    let mut mode = Value::Null;
    let mut waiting = None;
    while let Some(line) = lines.next() {
        let m: Value = serde_json::from_str(&line?)?;
        let mut id = m["id"].clone();
        let p = &m["params"];
        let reply = match m["method"].as_str() {
            Some("initialize") => {
                json!({"protocolVersion":1,"agentCapabilities":{"loadSession":true}})
            }
            Some("session/new" | "session/load") => {
                json!({"sessionId":p["sessionId"].as_str().unwrap_or("s-1")})
            }
            Some("session/set_config_option") => {
                if p["configId"] == "mode" {
                    mode = p["value"].clone()
                }
                json!({})
            }
            Some("session/prompt") => {
                if p["prompt"][0]["text"]
                    .as_str()
                    .ok_or("prompt")?
                    .contains("HANG")
                {
                    waiting = Some(id);
                    continue;
                }
                let sid = p["sessionId"].as_str().ok_or("session")?;
                let update = |update: Value| {
                    send(
                        &json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":sid,"update":update}}),
                    )
                };
                update(
                    json!({"sessionUpdate":"tool_call","toolCallId":"c1","title":"read a.txt","status":"pending"}),
                )?;
                send(
                    &json!({"jsonrpc":"2.0","id":900,"method":"session/request_permission","params":{"sessionId":sid,
                    "toolCall":{"title":"edit a.txt"},"options":[{"optionId":"yes","kind":"allow_once"},{"optionId":"no","kind":"reject_once"}]}}),
                )?;
                let answer: Value = serde_json::from_str(&lines.next().ok_or("permission")??)?;
                update(
                    json!({"sessionUpdate":"tool_call_update","toolCallId":"c1","status":"completed"}),
                )?;
                let chosen = answer["result"]["outcome"]["optionId"]
                    .as_str()
                    .unwrap_or("None");
                for part in [
                    "mode=",
                    mode.as_str().unwrap_or("None"),
                    " permission=",
                    chosen,
                    " resumed=",
                    sid,
                ] {
                    update(
                        json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":part}}),
                    )?;
                }
                json!({"stopReason":"end_turn"})
            }
            Some("session/cancel") => {
                id = waiting.take().ok_or("no pending prompt")?;
                json!({"stopReason":"cancelled"})
            }
            _ => continue,
        };
        send(&json!({"jsonrpc":"2.0","id":id,"result":reply}))?;
    }
    Ok(())
}
