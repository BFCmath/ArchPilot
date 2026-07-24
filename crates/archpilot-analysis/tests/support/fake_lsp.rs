use std::env;
use std::io::{self, BufRead, Write};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

fn main() {
    let mode = env::args().nth(1).unwrap_or_else(|| "normal".to_owned());
    if mode == "startup-exit" {
        std::process::exit(23);
    }
    let stdin = io::stdin();
    let mut reader = stdin.lock();
    let stdout = io::stdout();
    let mut writer = stdout.lock();
    while let Some(message) = read_message(&mut reader) {
        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
        let id = message.get("id").cloned();
        if method == "initialized" {
            if mode != "pull-diagnostics" {
                write_message(
                    &mut writer,
                    &json!({
                        "jsonrpc": "2.0",
                        "method": "textDocument/publishDiagnostics",
                        "params": {
                            "uri": "file:///fixture/source.rs",
                            "diagnostics": [{
                                "range": range(0, 0, 0, 3),
                                "severity": 2,
                                "code": "unused",
                                "source": "fake-lsp",
                                "message": "unused fixture",
                                "tags": [1]
                            }]
                        }
                    }),
                    false,
                );
            }
            continue;
        }
        if method == "exit" {
            return;
        }
        let Some(id) = id else {
            continue;
        };
        if mode == "exit-on-symbol" && method == "textDocument/documentSymbol" {
            std::process::exit(17);
        }
        if mode == "malformed-on-symbol" && method == "textDocument/documentSymbol" {
            writer.write_all(b"Content-Length: 1\r\n\r\n{").unwrap();
            writer.flush().unwrap();
            return;
        }
        if mode == "delay-on-symbol" && method == "textDocument/documentSymbol" {
            thread::sleep(Duration::from_millis(250));
        }
        if mode == "delay-on-initialize" && method == "initialize" {
            thread::sleep(Duration::from_millis(250));
        }
        if mode == "expect-null-process-id"
            && method == "initialize"
            && !message["params"]["processId"].is_null()
        {
            std::process::exit(29);
        }
        let result = match method {
            "initialize" => {
                let mut capabilities = json!({
                    "documentSymbolProvider": true,
                    "definitionProvider": true,
                    "referencesProvider": true,
                    "implementationProvider": true,
                    "typeHierarchyProvider": true
                });
                if mode == "pull-diagnostics" {
                    capabilities["diagnosticProvider"] =
                        json!({"interFileDependencies": true, "workspaceDiagnostics": false});
                }
                json!({
                    "capabilities": capabilities,
                    "serverInfo": {"name": "archpilot-fake-lsp", "version": "1.0.0"}
                })
            }
            "shutdown" => Value::Null,
            "textDocument/documentSymbol" if mode == "semantic" => json!([
                {
                    "name": "left",
                    "kind": 5,
                    "range": range(0, 0, 2, 1),
                    "selectionRange": range(0, 7, 0, 11),
                    "children": [{
                        "name": "run",
                        "detail": "left::run",
                        "kind": 6,
                        "range": range(1, 2, 1, 15),
                        "selectionRange": range(1, 5, 1, 8)
                    }]
                },
                {
                    "name": "right",
                    "kind": 5,
                    "range": range(3, 0, 5, 1),
                    "selectionRange": range(3, 7, 3, 12),
                    "children": [{
                        "name": "run",
                        "detail": "right::run",
                        "kind": 6,
                        "range": range(4, 2, 4, 15),
                        "selectionRange": range(4, 5, 4, 8)
                    }]
                }
            ]),
            "textDocument/documentSymbol" => json!([{
                "name": "fixture",
                "kind": 12,
                "range": range(0, 0, 0, 15),
                "selectionRange": range(0, 3, 0, 10)
            }]),
            "textDocument/definition" => json!({
                "uri": "file:///fixture/definition.rs",
                "range": range(7, 2, 7, 8)
            }),
            "textDocument/references" => json!([
                {"uri": "file:///fixture/source.rs", "range": range(10, 4, 10, 7)},
                {"uri": "file:///fixture/source.rs", "range": range(12, 4, 12, 7)}
            ]),
            "textDocument/implementation" => json!([{
                "uri": "file:///fixture/implementation.rs",
                "range": range(2, 0, 4, 1)
            }]),
            "textDocument/diagnostic" if mode == "pull-diagnostics" => json!({
                "kind": "full",
                "resultId": "fake-1",
                "items": [{
                    "range": range(0, 3, 0, 10),
                    "severity": 2,
                    "code": "unused-pull",
                    "source": "fake-lsp",
                    "message": "unused pull fixture",
                    "tags": [1]
                }]
            }),
            "textDocument/prepareTypeHierarchy" => json!([hierarchy_item("Child", 1)]),
            "typeHierarchy/supertypes" => json!([hierarchy_item("Parent", 5)]),
            "typeHierarchy/subtypes" => json!([hierarchy_item("Grandchild", 9)]),
            "textDocument/prepareCallHierarchy" => json!([hierarchy_item("caller", 1)]),
            "callHierarchy/incomingCalls" => json!([{
                "from": hierarchy_item("incoming", 15),
                "fromRanges": [range(15, 1, 15, 8)]
            }]),
            "callHierarchy/outgoingCalls" => json!([{
                "to": hierarchy_item("outgoing", 17),
                "fromRanges": [range(17, 1, 17, 8)]
            }]),
            "archpilot/testEnvironment" => {
                serde_json::to_value(env::vars().collect::<std::collections::BTreeMap<_, _>>())
                    .unwrap()
            }
            _ => Value::Null,
        };
        write_message(
            &mut writer,
            &json!({"jsonrpc": "2.0", "id": id, "result": result}),
            mode == "fragmented",
        );
    }
}

fn hierarchy_item(name: &str, line: u32) -> Value {
    json!({
        "name": name,
        "kind": 5,
        "uri": "file:///fixture/source.rs",
        "range": range(line, 0, line + 1, 1),
        "selectionRange": range(line, 0, line, name.len() as u32)
    })
}

fn range(sl: u32, sc: u32, el: u32, ec: u32) -> Value {
    json!({
        "start": {"line": sl, "character": sc},
        "end": {"line": el, "character": ec}
    })
}

fn read_message(reader: &mut impl BufRead) -> Option<Value> {
    let mut length = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
        let (name, value) = line.split_once(':')?;
        if name.eq_ignore_ascii_case("content-length") {
            length = value.trim().parse::<usize>().ok();
        }
    }
    let mut body = vec![0; length?];
    reader.read_exact(&mut body).ok()?;
    serde_json::from_slice(&body).ok()
}

fn write_message(writer: &mut impl Write, message: &Value, fragmented: bool) {
    let body = serde_json::to_vec(message).unwrap();
    let header = format!("Content-Length: {}\r\n\r\n", body.len());
    if fragmented {
        for chunk in header.as_bytes().chunks(3).chain(body.chunks(2)) {
            writer.write_all(chunk).unwrap();
            writer.flush().unwrap();
        }
    } else {
        writer.write_all(header.as_bytes()).unwrap();
        writer.write_all(&body).unwrap();
        writer.flush().unwrap();
    }
}
