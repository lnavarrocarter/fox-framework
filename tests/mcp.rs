//! `fox mcp` driven over its real stdio by a scripted client that writes
//! and reads raw newline-delimited JSON-RPC, so the wire format is what is
//! tested (not an SDK client's view of it).

use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

static SEQUENCE: AtomicUsize = AtomicUsize::new(0);

struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "fox-mcp-test-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/check");

/// A running `fox mcp` and the lines it wrote to stdout.
struct Client {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: mpsc::Receiver<String>,
    /// Every stdout line read so far.
    seen: Vec<String>,
    next_id: u64,
}

impl Client {
    fn start(root: &Path) -> Self {
        Self::start_with(root, |_| {})
    }

    fn start_with(root: &Path, configure: impl FnOnce(&mut Command)) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_fox"));
        command
            .args(["mcp", "--root"])
            .arg(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        configure(&mut command);
        let mut child = command.spawn().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (sender, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        let stdin = child.stdin.take();
        let mut client = Self {
            child,
            stdin,
            lines,
            seen: Vec::new(),
            next_id: 1,
        };
        let initialized = client.request(
            "initialize",
            json!({
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "fox-mcp-test", "version": "0.0.0"}
            }),
        );
        let result = &initialized["result"];
        assert_eq!(result["protocolVersion"], "2025-11-25", "{initialized}");
        assert_eq!(result["serverInfo"]["name"], "fox");
        assert_eq!(result["serverInfo"]["version"], env!("CARGO_PKG_VERSION"));
        assert!(result["capabilities"]["tools"].is_object(), "{initialized}");
        let instructions = result["instructions"].as_str().unwrap_or_default();
        assert!(
            instructions.contains("may describe things this version does not have")
                && instructions.contains("Design, not implemented in this fox version")
                && instructions.contains("verify the code you write from it with fox_check")
                && !instructions.contains("only implemented guides"),
            "{instructions}"
        );
        client.notify("notifications/initialized", json!({}));
        client
    }

    fn send(&mut self, message: Value) {
        let stdin = self.stdin.as_mut().expect("stdin is open");
        writeln!(stdin, "{message}").unwrap();
        stdin.flush().unwrap();
    }

    fn notify(&mut self, method: &str, params: Value) {
        self.send(json!({"jsonrpc": "2.0", "method": method, "params": params}));
    }

    /// Send a request without waiting; returns its id.
    fn send_request(&mut self, method: &str, params: Value) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        id
    }

    /// The response to request `id`, skipping other messages.
    fn response(&mut self, id: u64, timeout: Duration) -> Value {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = self
                .lines
                .recv_timeout(left)
                .unwrap_or_else(|_| panic!("no response to request {id} within {timeout:?}"));
            self.seen.push(line.clone());
            let message: Value = serde_json::from_str(&line)
                .unwrap_or_else(|error| panic!("stdout line is not JSON ({error}): {line}"));
            if message["id"] == id {
                return message;
            }
        }
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.send_request(method, params);
        self.response(id, Duration::from_secs(60))
    }

    /// `tools/call`, returning the `result` (a tool result).
    fn call(&mut self, tool: &str, arguments: Value) -> Value {
        self.call_within(tool, arguments, Duration::from_secs(60))
    }

    fn call_within(&mut self, tool: &str, arguments: Value, timeout: Duration) -> Value {
        let id = self.send_request("tools/call", json!({"name": tool, "arguments": arguments}));
        let response = self.response(id, timeout);
        assert!(response.get("error").is_none(), "{response}");
        response["result"].clone()
    }

    /// Close stdin, wait for the server to exit, and check that everything
    /// it wrote to stdout was a JSON-RPC 2.0 message.
    fn finish(mut self) {
        drop(self.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(20);
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "fox mcp did not exit after stdin closed"
            );
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(status.success(), "{status}");
        while let Ok(line) = self.lines.recv_timeout(Duration::from_secs(2)) {
            self.seen.push(line);
        }
        assert_jsonrpc_only(&self.seen);
    }
}

fn assert_jsonrpc_only(lines: &[String]) {
    assert!(!lines.is_empty());
    for line in lines {
        let message: Value = serde_json::from_str(line)
            .unwrap_or_else(|error| panic!("stdout line is not JSON ({error}): {line}"));
        assert_eq!(message["jsonrpc"], "2.0", "{line}");
        assert!(
            message.get("id").is_some() || message.get("method").is_some(),
            "{line}"
        );
    }
}

/// The text of a tool result's first content block: the error message of
/// a failed call, the structured content as JSON of a successful one.
fn text(result: &Value) -> &str {
    result["content"][0]["text"].as_str().unwrap_or_default()
}

/// The summary of a successful call: its second content block.
fn summary(result: &Value) -> &str {
    result["content"][1]["text"].as_str().unwrap_or_default()
}

/// Assert a tool error with `code` (shown as `error[code]: ...`).
fn assert_tool_error(result: &Value, code: &str) {
    assert_eq!(result["isError"], true, "{result}");
    assert!(
        text(result).starts_with(&format!("error[{code}]: ")),
        "{result}"
    );
    assert!(result.get("structuredContent").is_none(), "{result}");
}

/// Assert a successful result whose structured content matches the tool's
/// outputSchema from `tools/list`.
fn assert_valid_output(tools: &Value, tool: &str, result: &Value) {
    assert_eq!(result["isError"], false, "{result}");
    let schema = tools
        .as_array()
        .unwrap()
        .iter()
        .find(|candidate| candidate["name"] == tool)
        .unwrap()["outputSchema"]
        .clone();
    let validator = jsonschema::validator_for(&schema).unwrap();
    let errors: Vec<_> = validator
        .iter_errors(&result["structuredContent"])
        .map(|error| error.to_string())
        .collect();
    assert!(errors.is_empty(), "{tool}: {errors:#?}");
    // Clients that read only `content` get the same result: the full JSON
    // first, then a non-empty summary.
    let content = result["content"].as_array().unwrap();
    assert_eq!(content.len(), 2, "{tool}: {result}");
    let json: Value = serde_json::from_str(text(result)).unwrap();
    assert_eq!(json, result["structuredContent"], "{tool}");
    assert!(!summary(result).is_empty());
}

fn list_tools(client: &mut Client) -> Value {
    let listed = client.request("tools/list", json!({}));
    listed["result"]["tools"].clone()
}

#[test]
fn tools_are_listed_with_schemas_annotations_and_instructions() {
    let mut client = Client::start(Path::new(FIXTURES));
    let tools = list_tools(&mut client);
    let names: Vec<_> = tools
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "fox_check",
            "fox_inspect",
            "fox_gen_plan",
            "fox_docs_search",
            "fox_docs_read"
        ]
    );
    for tool in tools.as_array().unwrap() {
        let name = tool["name"].as_str().unwrap();
        assert_eq!(tool["inputSchema"]["type"], "object", "{name}");
        assert_eq!(tool["inputSchema"]["additionalProperties"], false, "{name}");
        assert_eq!(tool["outputSchema"]["type"], "object", "{name}");
        let annotations = &tool["annotations"];
        assert_eq!(annotations["destructiveHint"], false, "{name}");
        assert_eq!(annotations["openWorldHint"], false, "{name}");
        assert_eq!(annotations["readOnlyHint"], name != "fox_inspect", "{name}");
        assert!(tool["description"].as_str().unwrap().len() > 100, "{name}");
    }
    let inspect = &tools[1];
    let description = inspect["description"].as_str().unwrap();
    assert!(description.contains("NOT read-only"), "{description}");
    assert!(description.contains("writes target/"), "{description}");
    assert!(
        description.contains("examples/fox-describe.rs"),
        "{description}"
    );
    // It says what it reads and runs beyond the root.
    assert!(description.contains(".cargo/config.toml"), "{description}");
    assert!(
        description.contains("server's environment"),
        "{description}"
    );
    assert_eq!(
        inspect["inputSchema"]["properties"]["timeout_seconds"]["maximum"],
        3600
    );
    assert_eq!(
        inspect["inputSchema"]["properties"]["build_timeout_seconds"]["maximum"],
        86400
    );
    let plan = &tools[2];
    let description = plan["description"].as_str().unwrap();
    assert!(description.contains("never writes"), "{description}");
    assert_eq!(
        plan["inputSchema"]["required"],
        json!(["generator", "name"])
    );
    assert_eq!(
        plan["inputSchema"]["properties"]["generator"]["enum"],
        json!(["route", "plugin", "adapter"])
    );
    assert_eq!(plan["annotations"]["idempotentHint"], true);
    let search = &tools[3]["inputSchema"];
    assert_eq!(search["required"], json!(["query"]));
    assert_eq!(search["properties"]["limit"]["maximum"], 20);
    assert_eq!(search["properties"]["lang"]["enum"], json!(["en", "es"]));
    let read = &tools[4]["inputSchema"];
    assert!(
        read["properties"]["guide"]["enum"]
            .as_array()
            .unwrap()
            .contains(&json!("mcp"))
    );
    client.finish();
}

#[test]
fn fox_check_returns_the_report_of_fox_check_json() {
    let mut client = Client::start(Path::new(FIXTURES));
    let tools = list_tools(&mut client);
    let broken = client.call("fox_check", json!({"path": "broken"}));
    assert_valid_output(&tools, "fox_check", &broken);
    let golden: Value =
        serde_json::from_str(&fs::read_to_string(Path::new(FIXTURES).join("broken.json")).unwrap())
            .unwrap();
    // The same report as `fox check --json` (paths relative to the checked path).
    assert_eq!(broken["structuredContent"], golden);
    let summary = summary(&broken);
    assert!(
        summary.starts_with("fox check broken: 4 errors, 0 warnings, 2 infos."),
        "{summary}"
    );
    assert!(
        summary.contains("error[FOX-K0002] drafts/fox.site.json:4:3:"),
        "{summary}"
    );
    let clean = client.call("fox_check", json!({"path": "clean"}));
    assert_valid_output(&tools, "fox_check", &clean);
    assert_eq!(clean["structuredContent"]["summary"]["errors"], 0);
    assert_eq!(clean["structuredContent"]["diagnostics"], json!([]));
    // One template, checked through the manifest beside it.
    let page = client.call("fox_check", json!({"path": "clean/page.fox"}));
    assert_valid_output(&tools, "fox_check", &page);
    assert_eq!(page["structuredContent"]["summary"]["errors"], 0);
    // Not a checkable file.
    let css = client.call("fox_check", json!({"path": "clean/site.css"}));
    assert_tool_error(&css, "cannot_check");
    client.finish();
}

#[test]
fn a_template_is_not_checked_through_a_manifest_above_the_root() {
    let temp = Temp::new();
    // fox.site.json above the root references root/page.fox, and is broken:
    // it must not be read.
    fs::write(temp.0.join("fox.site.json"), "{ broken").unwrap();
    let root = temp.0.join("root");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("page.fox"), "<p>hi</p>\n").unwrap();
    let mut client = Client::start(&root);
    let result = client.call("fox_check", json!({"path": "page.fox"}));
    assert_eq!(result["isError"], false, "{result}");
    let codes: Vec<_> = result["structuredContent"]["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .map(|diagnostic| diagnostic["code"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(codes, ["FOX-P0001"], "{result}");
    client.finish();
}

#[test]
fn the_guides_are_searched_and_read_in_both_languages() {
    let mut client = Client::start(Path::new(FIXTURES));
    let tools = list_tools(&mut client);
    let found = client.call(
        "fox_docs_search",
        json!({"query": "fox inspect describe", "limit": 3}),
    );
    assert_valid_output(&tools, "fox_docs_search", &found);
    let results = found["structuredContent"]["results"].as_array().unwrap();
    assert_eq!(results.len(), 3);
    assert_eq!(found["structuredContent"]["lang"], "en");
    assert_eq!(results[0]["guide"], "inspect", "{found}");
    let scores: Vec<_> = results
        .iter()
        .map(|hit| hit["score"].as_u64().unwrap())
        .collect();
    assert!(
        results
            .windows(2)
            .all(|pair| { pair[0]["matched_terms"].as_u64() >= pair[1]["matched_terms"].as_u64() }),
        "{scores:?}"
    );
    // Deterministic.
    let again = client.call(
        "fox_docs_search",
        json!({"query": "fox inspect describe", "limit": 3}),
    );
    assert_eq!(found["structuredContent"], again["structuredContent"]);

    let spanish = client.call(
        "fox_docs_search",
        json!({"query": "servidor MCP agentes", "lang": "es"}),
    );
    assert_valid_output(&tools, "fox_docs_search", &spanish);
    assert_eq!(spanish["structuredContent"]["lang"], "es");
    let first = &spanish["structuredContent"]["results"][0];
    assert_eq!(first["guide"], "mcp", "{spanish}");

    let none = client.call("fox_docs_search", json!({"query": "zzqqxxkk"}));
    assert_valid_output(&tools, "fox_docs_search", &none);
    assert_eq!(none["structuredContent"]["results"], json!([]));

    let guide = client.call("fox_docs_read", json!({"guide": "mcp"}));
    assert_valid_output(&tools, "fox_docs_read", &guide);
    let read = &guide["structuredContent"];
    assert!(read["text"].as_str().unwrap().starts_with("# "), "{read}");
    assert_eq!(read["section"], Value::Null);
    assert_eq!(read["truncated"], false);
    assert_eq!(summary(&guide), read["text"]);
    let anchor = read["sections"][1]["anchor"].as_str().unwrap().to_owned();
    let heading = read["sections"][1]["heading"].as_str().unwrap().to_owned();

    let section = client.call("fox_docs_read", json!({"guide": "mcp", "section": anchor}));
    assert_valid_output(&tools, "fox_docs_read", &section);
    assert_eq!(section["structuredContent"]["section"], heading);
    assert!(
        section["structuredContent"]["text"]
            .as_str()
            .unwrap()
            .starts_with(&format!("## {heading}"))
    );

    let es = client.call("fox_docs_read", json!({"guide": "mcp", "lang": "es"}));
    assert_valid_output(&tools, "fox_docs_read", &es);
    assert_ne!(es["structuredContent"]["text"], read["text"]);
    assert!(
        es["structuredContent"]["text"]
            .as_str()
            .unwrap()
            .contains("[English]")
    );

    // A long guide is cut, with a note on how to read the rest.
    let long = client.call("fox_docs_read", json!({"guide": "diagnostics"}));
    assert_valid_output(&tools, "fox_docs_read", &long);
    assert_eq!(long["structuredContent"]["truncated"], true);
    assert!(long["structuredContent"]["text"].as_str().unwrap().len() <= 24_000);
    assert!(
        summary(&long).contains("[Truncated: showed"),
        "{}",
        summary(&long)
    );

    let unknown = client.call("fox_docs_read", json!({"guide": "nope"}));
    assert_tool_error(&unknown, "unknown_guide");
    assert!(
        text(&unknown).contains("getting-started, health"),
        "{unknown}"
    );
    let unknown = client.call(
        "fox_docs_read",
        json!({"guide": "mcp", "section": "No such part"}),
    );
    assert_tool_error(&unknown, "unknown_section");
    assert!(text(&unknown).contains(&heading), "{unknown}");
    client.finish();
}

const NOT_IMPLEMENTED: &str = "Design, not implemented in this fox version";
const DESIGN_DOCUMENT: &str = "Design document: parts may not be built yet; check with fox check or fox inspect before relying on it";

/// The notice a hit or read of a guide with `status` must carry.
fn expected_notice(guide: &Value, status: &Value) -> Value {
    if guide == "islands" {
        json!(NOT_IMPLEMENTED)
    } else if status == "design" || status == "planned" {
        json!(DESIGN_DOCUMENT)
    } else {
        Value::Null
    }
}

/// Every hit and read carries its guide's status and a notice when the guide
/// may describe what this fox version does not have: the strong one for the
/// link-only islands ADR, the soft one for other design guides, none for
/// implemented guides. The notice starts the text of every read.
#[test]
fn guides_carry_their_status_and_notice() {
    let mut client = Client::start(Path::new(FIXTURES));
    let tools = list_tools(&mut client);
    let found = client.call(
        "fox_docs_search",
        json!({"query": "hydration", "limit": 20}),
    );
    assert_valid_output(&tools, "fox_docs_search", &found);
    let results = found["structuredContent"]["results"].as_array().unwrap();
    assert!(
        results.iter().any(|hit| hit["guide"] == "islands"),
        "{found}"
    );
    for hit in results {
        assert_eq!(
            hit["notice"],
            expected_notice(&hit["guide"], &hit["status"]),
            "{hit}"
        );
        assert!(hit.get("implemented").is_none(), "{hit}");
    }
    assert!(
        summary(&found).contains(&format!("guide \"islands\" [design; {NOT_IMPLEMENTED}]")),
        "{}",
        summary(&found)
    );

    let plugins = client.call(
        "fox_docs_search",
        json!({"query": "plugin phases", "limit": 20}),
    );
    assert_valid_output(&tools, "fox_docs_search", &plugins);
    let hit = plugins["structuredContent"]["results"]
        .as_array()
        .unwrap()
        .iter()
        .find(|hit| hit["guide"] == "plugins")
        .unwrap_or_else(|| panic!("{plugins}"));
    assert_eq!(hit["status"], "design");
    assert_eq!(hit["notice"], DESIGN_DOCUMENT);

    let reads = [
        (
            "islands",
            "en",
            Some("5. Hydration and DOM updates"),
            NOT_IMPLEMENTED,
        ),
        (
            "islands",
            "es",
            Some("5. Hidratación y actualizaciones del DOM"),
            NOT_IMPLEMENTED,
        ),
        ("islands", "en", None, NOT_IMPLEMENTED),
        ("plugins", "en", None, DESIGN_DOCUMENT),
    ];
    for (guide, lang, section, notice) in reads {
        let mut arguments = json!({"guide": guide, "lang": lang});
        if let Some(section) = section {
            arguments["section"] = json!(section);
        }
        let read = client.call("fox_docs_read", arguments);
        assert_valid_output(&tools, "fox_docs_read", &read);
        let content = &read["structuredContent"];
        assert_eq!(content["section"], json!(section), "{content}");
        assert_eq!(content["status"], "design");
        assert_eq!(content["notice"], notice);
        let first = format!("> {notice}. (Guide \"{guide}\", status design.)\n\n");
        let text = content["text"].as_str().unwrap();
        assert!(text.starts_with(&first), "{text}");
        assert!(summary(&read).starts_with(&first), "{}", summary(&read));
        if let Some(section) = section {
            assert!(
                text[first.len()..].starts_with(&format!("## {section}")),
                "{text}"
            );
        }
        assert!(text.len() <= 24_000);
    }

    let inspect = client.call("fox_docs_read", json!({"guide": "inspect"}));
    assert_valid_output(&tools, "fox_docs_read", &inspect);
    assert_eq!(inspect["structuredContent"]["status"], "experimental");
    assert_eq!(inspect["structuredContent"]["notice"], Value::Null);
    assert!(
        inspect["structuredContent"]["text"]
            .as_str()
            .unwrap()
            .starts_with("# ")
    );
    client.finish();
}

#[test]
fn paths_outside_the_root_are_refused() {
    let temp = Temp::new();
    let root = temp.0.join("root");
    let outside = temp.0.join("outside");
    for directory in [&root, &outside] {
        fs::create_dir(directory).unwrap();
        fs::write(directory.join("fox.site.json"), "{ broken").unwrap();
    }
    let mut client = Client::start(&root);
    for path in ["..", "../outside", "site/../..", "./../root"] {
        let result = client.call("fox_check", json!({"path": path}));
        assert_tool_error(&result, "path_outside_root");
        assert!(text(&result).contains("contains `..`"), "{result}");
    }
    let absolute = client.call("fox_check", json!({"path": outside.to_str().unwrap()}));
    assert_tool_error(&absolute, "path_outside_root");
    let missing = client.call("fox_check", json!({"path": "/no/such/fox/dir"}));
    assert_tool_error(&missing, "path_outside_root");
    let inspect = client.call("fox_inspect", json!({"path": outside.to_str().unwrap()}));
    assert_tool_error(&inspect, "path_outside_root");
    // Inside the root: by relative or absolute path.
    let inside = client.call("fox_check", json!({"path": root.to_str().unwrap()}));
    assert_eq!(inside["isError"], false, "{inside}");
    let missing = client.call("fox_check", json!({"path": "nope"}));
    assert_tool_error(&missing, "path_not_found");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, root.join("escape")).unwrap();
        for path in ["escape", "escape/fox.site.json"] {
            let result = client.call("fox_check", json!({"path": path}));
            assert_tool_error(&result, "path_outside_root");
            assert!(text(&result).contains("symbolic link"), "{result}");
        }
        let result = client.call("fox_inspect", json!({"path": "escape"}));
        assert_tool_error(&result, "path_outside_root");
    }
    client.finish();
}

#[test]
fn unknown_tools_and_invalid_arguments_are_reported() {
    let mut client = Client::start(Path::new(FIXTURES));
    let id = client.send_request("tools/call", json!({"name": "fox_write", "arguments": {}}));
    let response = client.response(id, Duration::from_secs(10));
    assert_eq!(response["error"]["code"], -32602, "{response}");
    assert!(
        response["error"]["message"]
            .as_str()
            .unwrap()
            .contains("fox_check, fox_inspect, fox_gen_plan, fox_docs_search, fox_docs_read")
    );
    for (tool, arguments, says) in [
        (
            "fox_check",
            json!({"path": "clean", "write": true}),
            "unknown field `write`",
        ),
        ("fox_check", json!({"path": 7}), "invalid type"),
        ("fox_docs_search", json!({}), "missing field `query`"),
        (
            "fox_docs_search",
            json!({"query": "x", "limit": 0}),
            "limit must be between 1 and 20",
        ),
        (
            "fox_docs_search",
            json!({"query": "x", "limit": 21}),
            "limit must be between 1 and 20",
        ),
        (
            "fox_docs_search",
            json!({"query": "x", "lang": "fr"}),
            "unknown variant `fr`",
        ),
        ("fox_docs_search", json!({"query": " -- "}), "no words"),
        (
            "fox_docs_read",
            json!({"guide": "mcp", "lang": "de"}),
            "unknown variant `de`",
        ),
        (
            "fox_inspect",
            json!({"timeout_seconds": 0}),
            "timeout_seconds must be between 1 and 3600",
        ),
        (
            "fox_inspect",
            json!({"build_timeout_seconds": 86401}),
            "build_timeout_seconds must be between 1 and 86400",
        ),
        (
            "fox_inspect",
            json!({"cargo_args": ["--bin", "server"]}),
            "unknown field `cargo_args`",
        ),
        (
            "fox_gen_plan",
            json!({"generator": "route", "name": "users", "write": true}),
            "unknown field `write`",
        ),
        (
            "fox_gen_plan",
            json!({"generator": "view", "name": "users"}),
            "unknown variant `view`",
        ),
        (
            "fox_gen_plan",
            json!({"generator": "adapter", "name": "x", "path": "/x"}),
            "path does not apply to generator \"adapter\"",
        ),
    ] {
        let result = client.call(tool, arguments.clone());
        assert_tool_error(&result, "invalid_arguments");
        assert!(text(&result).contains(says), "{tool} {arguments}: {result}");
    }
    client.finish();
}

#[test]
fn usage_errors_exit_2_and_print_nothing_on_stdout() {
    for args in [
        &["mcp", "--root"][..],
        &["mcp", "--root", "/no/such/dir"],
        &["mcp", "extra"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_fox"))
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("Usage: fox mcp"));
    }
}

/// `fox_inspect` on a project made by `fox new`, built offline into the
/// scaffold target directory the CLI tests share.
/// Every file under `root` with its content.
fn files(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(directory) = stack.pop() {
        for entry in fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path.clone());
                out.push((path, Vec::new()));
            } else {
                let bytes = fs::read(&path).unwrap();
                out.push((path, bytes));
            }
        }
    }
    out.sort();
    out
}

#[test]
fn fox_gen_plan_returns_the_dry_run_and_never_writes() {
    let temp = Temp::new();
    let project = temp.0.join("gen-fox");
    let created = Command::new(env!("CARGO_BIN_EXE_fox"))
        .arg("new")
        .arg(&project)
        .args(["--framework-path", env!("CARGO_MANIFEST_DIR")])
        .output()
        .unwrap();
    assert!(created.status.success());
    let before = files(&temp.0);
    let mut client = Client::start(&temp.0);
    let tools = list_tools(&mut client);
    let planned = client.call(
        "fox_gen_plan",
        json!({"generator": "route", "name": "users", "method": "POST", "path": "/users/:id", "project": "gen-fox"}),
    );
    assert_valid_output(&tools, "fox_gen_plan", &planned);
    let plan = &planned["structuredContent"];
    assert_eq!(plan["kind"], "fox.gen.plan");
    assert_eq!(plan["mode"], "dry_run");
    assert_eq!(plan["written"], false);
    // The command names the project, since the agent may run it anywhere.
    let canonical = project.canonicalize().unwrap();
    let canonical = canonical.to_str().unwrap();
    assert_eq!(
        plan["command"],
        format!("fox gen route users --method POST --path /users/:id --project {canonical}")
    );
    assert_eq!(plan["registers"]["path"], "/users/:id");
    let paths: Vec<_> = plan["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file["path"].as_str().unwrap())
        .collect();
    assert_eq!(
        paths,
        ["src/lib.rs", "src/routes.rs", "src/routes/users.rs"]
    );
    assert!(
        summary(&planned).contains("--write"),
        "{}",
        summary(&planned)
    );
    // The CLI dry run prints the same plan.
    let cli = Command::new(env!("CARGO_BIN_EXE_fox"))
        .args([
            "gen",
            "route",
            "users",
            "--method",
            "POST",
            "--path",
            "/users/:id",
            "--project",
            canonical,
            "--json",
        ])
        .current_dir(&project)
        .output()
        .unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&cli.stdout).unwrap(), *plan);

    // A refused plan is a successful call with FOX-G diagnostics.
    let refused = client.call(
        "fox_gen_plan",
        json!({"generator": "plugin", "name": "Audit", "project": "gen-fox"}),
    );
    assert_valid_output(&tools, "fox_gen_plan", &refused);
    let diagnostics = &refused["structuredContent"]["diagnostics"];
    assert_eq!(diagnostics[0]["code"], "FOX-G0001");
    assert!(summary(&refused).contains("error[FOX-G0001]"));
    // The root itself has no Cargo.toml.
    let root = client.call(
        "fox_gen_plan",
        json!({"generator": "adapter", "name": "billing"}),
    );
    assert_eq!(
        root["structuredContent"]["diagnostics"][0]["code"],
        "FOX-G0008"
    );

    // Options of another generator, and paths out of the root, are refused.
    let wrong = client.call(
        "fox_gen_plan",
        json!({"generator": "plugin", "name": "audit", "method": "GET", "project": "gen-fox"}),
    );
    assert_tool_error(&wrong, "invalid_arguments");
    let outside = client.call(
        "fox_gen_plan",
        json!({"generator": "route", "name": "users", "project": ".."}),
    );
    assert_tool_error(&outside, "path_outside_root");
    client.finish();
    assert_eq!(files(&temp.0), before);
}

#[test]
fn fox_inspect_describes_a_generated_project() {
    let temp = Temp::new();
    let project = temp.0.join("mcp-fox");
    let framework = env!("CARGO_MANIFEST_DIR");
    let created = Command::new(env!("CARGO_BIN_EXE_fox"))
        .args([
            "new",
            project.to_str().unwrap(),
            "--framework-path",
            framework,
        ])
        .output()
        .unwrap();
    assert!(created.status.success());
    fs::copy(
        Path::new(framework).join("Cargo.lock"),
        project.join("Cargo.lock"),
    )
    .unwrap();
    // No describe target outside the project.
    fs::create_dir(temp.0.join("plain")).unwrap();
    fs::write(
        temp.0.join("plain/Cargo.toml"),
        "[package]\nname = \"plain\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::create_dir(temp.0.join("plain/src")).unwrap();
    fs::write(temp.0.join("plain/src/main.rs"), "fn main() {}\n").unwrap();
    let target = Path::new(framework).join("target/scaffold-check");
    let mut client = Client::start_with(&temp.0, |command| {
        command
            .env("CARGO", env!("CARGO"))
            .env("CARGO_TARGET_DIR", &target)
            .env("CARGO_NET_OFFLINE", "true");
    });
    let tools = list_tools(&mut client);
    let described = client.call_within(
        "fox_inspect",
        json!({"path": "mcp-fox", "timeout_seconds": 120}),
        Duration::from_secs(900),
    );
    assert_valid_output(&tools, "fox_inspect", &described);
    let description = &described["structuredContent"];
    assert_eq!(description["kind"], "fox.app");
    let routes: Vec<_> = description["routes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|route| {
            format!(
                "{} {}",
                route["method"].as_str().unwrap(),
                route["path"].as_str().unwrap()
            )
        })
        .collect();
    assert_eq!(routes, ["GET /", "GET /health", "GET /hello/:name"]);
    assert!(
        summary(&described).contains("Routes (3):"),
        "{}",
        summary(&described)
    );
    // The text content holds the full description: routes, config schema...
    let in_text: Value = serde_json::from_str(text(&described)).unwrap();
    assert_eq!(&in_text, description);
    assert!(in_text["config"].is_array(), "{in_text}");
    // The server never runs another binary.
    let plain = client.call("fox_inspect", json!({"path": "plain"}));
    assert_tool_error(&plain, "no_describe_target");
    assert!(
        text(&plain).contains("add examples/fox-describe.rs"),
        "{plain}"
    );
    assert!(!temp.0.join("plain/target").exists());
    let missing = client.call("fox_inspect", json!({}));
    assert_tool_error(&missing, "not_a_project");
    client.finish();
}

/// A crate in `directory` whose `fox-describe` example never describes: it
/// records its process id and blocks.
#[cfg(target_os = "linux")]
fn hanging_project(directory: &Path) {
    fs::create_dir_all(directory.join("examples")).unwrap();
    fs::create_dir_all(directory.join("src")).unwrap();
    fs::write(
        directory.join("Cargo.toml"),
        "[package]\nname = \"hangs\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(directory.join("src/main.rs"), "fn main() {}\n").unwrap();
    fs::write(
        directory.join("examples/fox-describe.rs"),
        r#"fn main() {
    std::fs::write("app.pid", std::process::id().to_string()).unwrap();
    std::thread::sleep(std::time::Duration::from_secs(300));
}
"#,
    )
    .unwrap();
}

/// Whether process `pid` is gone (or a zombie), waiting up to 5 s.
#[cfg(target_os = "linux")]
fn stopped(pid: &str) -> bool {
    let stat = Path::new("/proc").join(pid.trim()).join("stat");
    (0..100).any(|_| {
        let running = fs::read_to_string(&stat).is_ok_and(|stat| {
            !stat
                .rsplit(')')
                .next()
                .unwrap_or_default()
                .trim_start()
                .starts_with('Z')
        });
        if running {
            std::thread::sleep(Duration::from_millis(50));
        }
        !running
    })
}

#[cfg(target_os = "linux")]
fn wait_for(path: &Path) -> String {
    let deadline = Instant::now() + Duration::from_secs(300);
    loop {
        if let Ok(text) = fs::read_to_string(path)
            && !text.is_empty()
        {
            return text;
        }
        assert!(
            Instant::now() < deadline,
            "{} was not written",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A describe target that hangs is stopped at `timeout_seconds`; one the
/// client cancels is stopped at once; either way the server keeps serving.
#[cfg(target_os = "linux")]
#[test]
fn fox_inspect_is_bounded_by_its_timeout_and_cancellable() {
    let temp = Temp::new();
    hanging_project(&temp.0);
    let mut client = Client::start_with(&temp.0, |command| {
        command
            .env("CARGO", env!("CARGO"))
            .env("CARGO_NET_OFFLINE", "true");
    });
    let result = client.call_within(
        "fox_inspect",
        json!({"timeout_seconds": 2}),
        Duration::from_secs(300),
    );
    assert_tool_error(&result, "describe_timeout");
    assert!(text(&result).contains("raise timeout_seconds"), "{result}");
    let pid = fs::read_to_string(temp.0.join("app.pid")).unwrap();
    assert!(stopped(&pid), "the describe target {pid} is still running");
    fs::remove_file(temp.0.join("app.pid")).unwrap();

    let id = client.send_request(
        "tools/call",
        json!({"name": "fox_inspect", "arguments": {"timeout_seconds": 300}}),
    );
    let pid = wait_for(&temp.0.join("app.pid"));
    let cancelled_at = Instant::now();
    client.notify(
        "notifications/cancelled",
        json!({"requestId": id, "reason": "test"}),
    );
    assert!(
        stopped(&pid),
        "the cancelled describe target {pid} is still running"
    );
    assert!(cancelled_at.elapsed() < Duration::from_secs(5));
    // The session still works.
    let tools = list_tools(&mut client);
    assert_eq!(tools.as_array().unwrap().len(), 5);
    let found = client.call("fox_docs_search", json!({"query": "inspect"}));
    assert_eq!(found["isError"], false);
    client.finish();
}

/// SIGTERM to the server during a run stops the describe target and every
/// process it started, then the server exits.
#[cfg(target_os = "linux")]
#[test]
fn a_signal_to_the_server_stops_a_running_inspect() {
    let temp = Temp::new();
    hanging_project(&temp.0);
    let mut client = Client::start_with(&temp.0, |command| {
        command
            .env("CARGO", env!("CARGO"))
            .env("CARGO_NET_OFFLINE", "true");
    });
    client.send_request(
        "tools/call",
        json!({"name": "fox_inspect", "arguments": {"timeout_seconds": 300}}),
    );
    let pid = wait_for(&temp.0.join("app.pid"));
    let sent = Command::new("kill")
        .args(["-TERM", &client.child.id().to_string()])
        .status()
        .unwrap();
    assert!(sent.success());
    assert!(stopped(&pid), "the describe target {pid} is still running");
    let deadline = Instant::now() + Duration::from_secs(20);
    while client.child.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "fox mcp did not exit on SIGTERM");
        std::thread::sleep(Duration::from_millis(20));
    }
    while let Ok(line) = client.lines.recv_timeout(Duration::from_secs(1)) {
        client.seen.push(line);
    }
    assert_jsonrpc_only(&client.seen);
}

/// The codes `fox check --json <path>` reports, run in `root`.
#[cfg(unix)]
fn cli_codes(root: &Path, path: &str) -> Vec<String> {
    let output = Command::new(env!("CARGO_BIN_EXE_fox"))
        .args(["check", "--json", path])
        .current_dir(root)
        .output()
        .unwrap();
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    codes(&report)
}

fn codes(report: &Value) -> Vec<String> {
    report["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .map(|diagnostic| diagnostic["code"].as_str().unwrap().to_owned())
        .collect()
}

/// `fox_check` checks a path as given, as `fox check` does, not the file a
/// link inside the root points to: a linked template is checked through the
/// manifest beside the link, and a linked `fox.site.json` is reported as a
/// link (as `fox site build` refuses it) instead of passing through its
/// real file.
#[cfg(unix)]
#[test]
fn fox_check_agrees_with_fox_check_on_links_inside_the_root() {
    let temp = Temp::new();
    let root = &temp.0;
    fs::create_dir(root.join(".git")).unwrap();
    let clean = Path::new(FIXTURES).join("clean");
    for site in ["site", "shared-site"] {
        fs::create_dir_all(root.join(site).join("pages")).unwrap();
        for name in [
            "fox.site.json",
            "page.json",
            "site.css",
            "page.fox",
            "feature.fox",
        ] {
            fs::copy(clean.join(name), root.join(site).join(name)).unwrap();
        }
    }
    // site/pages/card.fox links to shared/card.fox; the manifest references it.
    fs::create_dir(root.join("shared")).unwrap();
    fs::write(root.join("shared/card.fox"), "<main><p>$nope</p></main>").unwrap();
    std::os::unix::fs::symlink(
        root.join("shared/card.fox"),
        root.join("site/pages/card.fox"),
    )
    .unwrap();
    let manifest = root.join("site/fox.site.json");
    let mut config: Value = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    config["templates"]["pages/card.fox"] = json!("pages/card.fox");
    fs::write(&manifest, serde_json::to_vec(&config).unwrap()).unwrap();
    // linked/fox.site.json links to a clean manifest elsewhere in the root.
    fs::create_dir(root.join("linked")).unwrap();
    std::os::unix::fs::symlink(
        root.join("shared-site/fox.site.json"),
        root.join("linked/fox.site.json"),
    )
    .unwrap();
    let mut client = Client::start(root);
    for path in ["site/pages/card.fox", "linked", "linked/fox.site.json"] {
        let result = client.call("fox_check", json!({"path": path}));
        assert_eq!(result["isError"], false, "{path}: {result}");
        assert_eq!(
            codes(&result["structuredContent"]),
            cli_codes(root, path),
            "{path}: {result}"
        );
    }
    // Checked through site/fox.site.json, not left unchecked.
    let card = client.call("fox_check", json!({"path": "site/pages/card.fox"}));
    assert_ne!(codes(&card["structuredContent"]), ["FOX-P0001"], "{card}");
    client.finish();
}

/// A path that leaves the root through one link and comes back through
/// another is refused, although its canonical form is inside the root:
/// checking it would read `a/fox.site.json`, which is outside.
#[cfg(unix)]
#[test]
fn a_path_through_a_link_out_and_back_is_refused() {
    let temp = Temp::new();
    let root = temp.0.join("r");
    let outside = temp.0.join("outside/b");
    fs::create_dir_all(root.join("site")).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(root.join("site/page.fox"), "<p>hi</p>\n").unwrap();
    fs::write(outside.join("fox.site.json"), "{ broken").unwrap();
    std::os::unix::fs::symlink(&outside, root.join("a")).unwrap();
    std::os::unix::fs::symlink(root.join("site"), outside.join("c")).unwrap();
    let mut client = Client::start(&root);
    for path in ["a/c/page.fox", "a/c", "./a/c/page.fox"] {
        let result = client.call("fox_check", json!({"path": path}));
        assert_tool_error(&result, "path_outside_root");
        assert!(text(&result).contains("symbolic link"), "{result}");
    }
    let result = client.call("fox_inspect", json!({"path": "a/c"}));
    assert_tool_error(&result, "path_outside_root");
    let absolute = root.join("a/c/page.fox");
    let result = client.call("fox_check", json!({"path": absolute.to_str().unwrap()}));
    assert_tool_error(&result, "path_outside_root");
    // The same file by its own path is fine.
    let result = client.call("fox_check", json!({"path": "site/page.fox"}));
    assert_eq!(result["isError"], false, "{result}");
    client.finish();
}

/// A crate whose `fox-describe` example prints `line`, built offline.
fn describing_project(directory: &Path, line: &str) {
    fs::create_dir_all(directory.join("examples")).unwrap();
    fs::create_dir_all(directory.join("src")).unwrap();
    fs::write(
        directory.join("Cargo.toml"),
        "[package]\nname = \"describes\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .unwrap();
    fs::write(directory.join("src/main.rs"), "fn main() {}\n").unwrap();
    fs::write(
        directory.join("examples/fox-describe.rs"),
        format!("fn main() {{\n    println!(\"{{}}\", {line:?});\n}}\n"),
    )
    .unwrap();
}

/// `fox_inspect` declares only what format_version 1 guarantees across
/// fox-framework versions, so a description from another version (an
/// unknown feature, a new field) is returned and valid against it, while
/// one that lacks the core is an error, never output that breaks the
/// schema.
#[test]
fn fox_inspect_output_is_valid_for_descriptions_of_other_versions() {
    let temp = Temp::new();
    let mut client = Client::start_with(&temp.0, |command| {
        command
            .env("CARGO", env!("CARGO"))
            .env("CARGO_NET_OFFLINE", "true");
    });
    let tools = list_tools(&mut client);
    let schema = &tools[1]["outputSchema"];
    assert_ne!(schema["additionalProperties"], false, "{schema}");
    assert_eq!(
        schema["required"],
        json!(["format_version", "kind", "fox_version", "routes"])
    );
    let newer = r#"{"format_version":1,"kind":"fox.app","fox_version":"2.9.0","features":["server","quantum"],"routes":[{"method":"GET","path":"/","name":null,"openapi":false,"plugin":null,"since":"2.9"}],"middleware":[],"plugins":{"format_version":1,"plugins":[]},"health":{"checks":[]},"openapi":null,"config":[],"future_field":{"x":1}}"#;
    describing_project(&temp.0, newer);
    let result = client.call_within("fox_inspect", json!({}), Duration::from_secs(300));
    assert_valid_output(&tools, "fox_inspect", &result);
    assert_eq!(result["structuredContent"]["future_field"]["x"], 1);
    assert_eq!(result["structuredContent"]["features"][1], "quantum");

    // Without routes: the describe step already refuses it.
    describing_project(
        &temp.0,
        r#"{"format_version":1,"kind":"fox.app","fox_version":"2.0.0"}"#,
    );
    let result = client.call_within("fox_inspect", json!({}), Duration::from_secs(300));
    assert_tool_error(&result, "no_description");
    assert!(text(&result).contains("without `routes`"), "{result}");

    // Routes that break the guaranteed core.
    describing_project(
        &temp.0,
        r#"{"format_version":1,"kind":"fox.app","fox_version":"2.0.0","routes":[{"method":"GET"}]}"#,
    );
    let result = client.call_within("fox_inspect", json!({}), Duration::from_secs(300));
    assert_tool_error(&result, "invalid_description");
    assert!(text(&result).contains("routes[0].path"), "{result}");
    client.finish();
}

/// A client that reads only `content` gets the whole result: the first
/// text block is the structured content as JSON (every diagnostic, not
/// only those the summary lists), the second the summary.
#[test]
fn the_text_content_carries_the_full_json() {
    let temp = Temp::new();
    for index in 0..25 {
        fs::write(temp.0.join(format!("page{index:02}.fox")), "<p>hi</p>\n").unwrap();
    }
    let mut client = Client::start(&temp.0);
    let result = client.call("fox_check", json!({}));
    assert_eq!(result["isError"], false, "{result}");
    let content = result["content"].as_array().unwrap();
    assert_eq!(content.len(), 2, "{result}");
    let json: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(json, result["structuredContent"]);
    assert_eq!(json["diagnostics"].as_array().unwrap().len(), 25);
    let summary = content[1]["text"].as_str().unwrap();
    assert!(
        summary.contains("... and 5 more in the JSON above"),
        "{summary}"
    );
    assert!(!summary.contains("structured result"), "{summary}");
    client.finish();
}
