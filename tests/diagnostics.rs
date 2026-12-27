//! One trigger per diagnostic code: each case provokes the failure through the
//! public API and checks its code, its span and that it carries the
//! catalogue's hint. A final test proves every catalogue code has a trigger
//! here or a stated reason why the public API cannot reach it.

use fox_framework::{
    ConfigError, FoxFactory, Method, ServerConfig,
    diagnostics::{Diagnostic, Severity, Status, catalogue, check_project, lookup},
    health::{self, HealthConfig},
    observe::Observability,
    render::HttpRenderer,
    site,
    streaming::{Realtime, StreamLimits, WebSocketOrigins, rooms::RoomsConfig},
    template::{
        Cancellation, Engine, EngineBuilder, Field, Helper, Limits, Record, RenderOptions, Type,
    },
    web::{Cors, CorsConfig, RateLimitConfig, RateLimiter, StaticAsset, StaticAssets},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

/// Codes the public API cannot reach in a build with every feature, and why.
const UNREACHABLE: &[(&str, &str)] = &[
    (
        "FOX-T0001",
        "fallback for engine kinds without a code; the catalogue test maps every kind",
    ),
    (
        "FOX-T0015",
        "defensive: the parser only produces scalar literals; collections are separate expressions",
    ),
    (
        "FOX-T0074",
        "defensive: the compiler places control markers itself; HTML parsing cannot move one without an earlier, more specific error",
    ),
    (
        "FOX-T0075",
        "defensive: guards the HTML tree sink against cycles; html5ever's tree builder does not produce them",
    ),
    (
        "FOX-T0079",
        "defensive: static analysis orders computed inputs so none is read unresolved",
    ),
    (
        "FOX-T0080",
        "render-time guard; static analysis reports FOX-T0030 first (see preempted_by_static_analysis)",
    ),
    (
        "FOX-T0081",
        "render-time guard; static analysis reports FOX-T0031 first (see preempted_by_static_analysis)",
    ),
    (
        "FOX-T0082",
        "render-time guard; static analysis reports FOX-T0031 first (see preempted_by_static_analysis)",
    ),
    (
        "FOX-T0083",
        "defensive: static analysis rejects member access on non-record types before rendering",
    ),
    (
        "FOX-T0085",
        "render-time guard; static analysis reports FOX-T0030 first (see preempted_by_static_analysis)",
    ),
    (
        "FOX-T0086",
        "render-time guard; static analysis reports FOX-T0028 first (see preempted_by_static_analysis)",
    ),
    (
        "FOX-C0001",
        "fallback for ConfigError messages without a code; the catalogue test maps every message",
    ),
    (
        "FOX-C0024",
        "defensive: an origin that passed the canonical-origin check is always a valid header value",
    ),
    (
        "FOX-C0026",
        "defensive: valid `Method` names always form a valid header value",
    ),
    (
        "FOX-C0029",
        "defensive: valid header names always form a valid header value",
    ),
    (
        "FOX-C0036",
        "defensive: a MIME type that passed validation is always a valid header value",
    ),
    (
        "FOX-C0037",
        "defensive: site publication routes are validated to start with `/` before assets are built",
    ),
    (
        "FOX-K0021",
        "defensive: Markdown converted from UTF-8 text is always UTF-8",
    ),
    (
        "FOX-P0002",
        "emitted by a `fox` built without the `site` feature; covered by tests/check_without_site.rs",
    ),
    (
        "FOX-G0013",
        "needs a file to change between planning and writing; triggered by the `fox gen` unit tests in src/bin/fox/generate.rs",
    ),
    (
        "FOX-G0014",
        "needs an I/O failure while writing; triggered by the `fox gen` unit tests in src/bin/fox/generate.rs",
    ),
];

type Case = (&'static str, Option<(usize, usize)>, Option<Diagnostic>);

static SEQUENCE: AtomicUsize = AtomicUsize::new(0);

struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "fox-diagnostics-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn write(&self, path: &str, contents: impl AsRef<[u8]>) -> &Self {
        let path = self.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
        self
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn builder() -> EngineBuilder {
    EngineBuilder::new("Page")
        .record(
            "Card",
            Record::new([("heading", Field::required(Type::String))]).unwrap(),
        )
        .unwrap()
        .record(
            "Page",
            Record::new([
                ("title", Field::required(Type::String)),
                ("url", Field::required(Type::String)),
                ("tags", Field::required(Type::Array(Box::new(Type::String)))),
                ("labels", Field::required(Type::Map(Box::new(Type::String)))),
                ("subtitle", Field::optional(Type::String)),
                (
                    "cards",
                    Field::required(Type::Array(Box::new(Type::Named("Card".into())))),
                ),
                (
                    "maybe",
                    Field::optional(Type::Nullable(Box::new(Type::Array(Box::new(
                        Type::String,
                    ))))),
                ),
            ])
            .unwrap(),
        )
        .unwrap()
        .helper(Helper::new(
            "text.upper",
            "1",
            vec![Type::String],
            Type::String,
            |args, _| Ok(json!(args[0].as_str().unwrap().to_uppercase())),
        ))
        .unwrap()
        .helper(Helper::new("fail", "1", vec![], Type::String, |_, _| {
            Err(fox_framework::template::Diagnostic::new("boom", None))
        }))
        .unwrap()
        .helper(Helper::new("bad", "1", vec![], Type::String, |_, _| {
            Ok(json!(1))
        }))
        .unwrap()
}

fn engine() -> Arc<Engine> {
    Arc::new(builder().build().unwrap())
}

fn data() -> Value {
    json!({"title":"Fox", "url":"/start", "tags":["a"], "labels":{"k":"v"},
           "cards":[{"heading":"One"}]})
}

fn from_template(error: &fox_framework::template::Diagnostic, source: &str) -> Diagnostic {
    Diagnostic::from_template(error, Some(source), Some("page.fox"))
}

/// Compile one document and return its failure.
fn compile(source: &str) -> Option<Diagnostic> {
    engine()
        .compile(source)
        .err()
        .map(|e| from_template(&e, source))
}

/// Compile and render one document and return the render failure.
fn render(source: &str, data: Value, bindings: Value) -> Option<Diagnostic> {
    let template = match engine().compile(source) {
        Ok(template) => template,
        Err(error) => return Some(from_template(&error, source)),
    };
    template
        .render(&data, &bindings)
        .err()
        .map(|e| from_template(&e, source))
}

fn sources(items: &[(&str, &str)]) -> BTreeMap<String, String> {
    items
        .iter()
        .map(|(id, source)| ((*id).into(), (*source).into()))
        .collect()
}

/// Compile a bundle whose entry is `page.fox`, and render it if it compiles.
fn bundle(items: &[(&str, &str)]) -> Option<Diagnostic> {
    let sources = sources(items);
    let error = match engine().compile_bundle("page.fox", &sources) {
        Err(error) => error,
        Ok(plan) => plan.render(&data(), &json!({})).err()?,
    };
    let module = error.module.clone();
    let source = module.as_deref().and_then(|id| sources.get(id));
    Some(Diagnostic::from_template(
        &error.diagnostic,
        source.map(String::as_str),
        module.as_deref(),
    ))
}

fn registration<T>(result: Result<T, fox_framework::template::Diagnostic>) -> Option<Diagnostic> {
    result
        .err()
        .map(|e| Diagnostic::from_template(&e, None, None))
}

fn config<T>(result: Result<T, ConfigError>) -> Option<Diagnostic> {
    result.err().map(|e| Diagnostic::from_config(&e))
}

fn limits(change: impl FnOnce(&mut Limits)) -> Limits {
    let mut limits = Limits::default();
    change(&mut limits);
    limits
}

/// An engine with tighter limits; building it may already hit a limit.
fn limited(limits: Limits) -> Result<Arc<Engine>, fox_framework::template::Diagnostic> {
    builder().limits(limits).build().map(Arc::new)
}

fn server(change: impl FnOnce(&mut ServerConfig)) -> Option<Diagnostic> {
    let mut settings = ServerConfig::default();
    change(&mut settings);
    config(FoxFactory::create(settings))
}

fn health_config(change: impl FnOnce(&mut HealthConfig)) -> Option<Diagnostic> {
    let mut settings = HealthConfig::default();
    change(&mut settings);
    let app = FoxFactory::create(ServerConfig::default()).unwrap();
    config(app.health_endpoints(settings))
}

type Probe = std::future::Ready<Result<(), Box<dyn std::error::Error + Send + Sync>>>;

fn check(name: &str) -> health::FnCheck<impl Fn() -> Probe + Send + Sync + use<>> {
    health::from_fn(name.to_owned(), || std::future::ready(Ok(())))
}

fn cors(change: impl FnOnce(&mut CorsConfig)) -> Option<Diagnostic> {
    let mut settings = CorsConfig {
        origins: vec!["https://app.example".into()],
        methods: vec![Method::GET],
        headers: vec![],
        credentials: false,
    };
    change(&mut settings);
    config(Cors::new(settings))
}

fn rate(change: impl FnOnce(&mut RateLimitConfig)) -> Option<Diagnostic> {
    let mut settings = RateLimitConfig::default();
    change(&mut settings);
    config(RateLimiter::new(settings))
}

fn assets(entries: &[(&str, &str)]) -> Option<Diagnostic> {
    config(StaticAssets::new(entries.iter().map(|(path, mime)| {
        StaticAsset::new(*path, b"x".to_vec(), *mime)
    })))
}

const PAGE: &str = r#"Input::title: string = () => data.title;
<!DOCTYPE html><html><head><title>$title</title></head><body><p>$title</p></body></html>"#;

/// A valid site; `change` edits its manifest before `site::check` runs.
fn site_case(change: impl FnOnce(&mut Value, &Temp)) -> Option<Diagnostic> {
    site_all(change).into_iter().next()
}

/// Every diagnostic `site::check` reports for a valid site changed by `change`.
fn site_all(change: impl FnOnce(&mut Value, &Temp)) -> Vec<Diagnostic> {
    let temp = Temp::new();
    temp.write("page.fox", PAGE)
        .write("page.json", r#"{"title":"Fox"}"#)
        .write("site.css", "body{}");
    let mut manifest = json!({
        "format_version": 1, "data_type": "Page",
        "records": {"Page": {"title": {"type": "string"}}},
        "templates": {"page.fox": "page.fox"},
        "pages": [{"route": "/", "template": "page.fox", "data": "page.json"}],
        "assets": [{"route": "/site.css", "source": "site.css"}],
        "output": "dist"
    });
    change(&mut manifest, &temp);
    if !temp.0.join("fox.site.json").exists() {
        temp.write(
            "fox.site.json",
            serde_json::to_vec_pretty(&manifest).unwrap(),
        );
    }
    site::check(temp.0.join("fox.site.json")).diagnostics
}

fn component(child: &str, props: &str) -> Option<Diagnostic> {
    let page = format!(
        r#"Use::child = "child.fox";<main><fox:component name="child" props='{props}'></fox:component></main>"#
    );
    bundle(&[("page.fox", &page), ("child.fox", child)])
}

const CHILD: &str = r#"Fragment::flow;Input::text: string;<p>$text</p>"#;
const SLOTTED: &str =
    r#"Fragment::flow;Slot::body: flow;<div><fox:slot name="body"></fox:slot></div>"#;

fn fill(inner: &str) -> Option<Diagnostic> {
    let page = format!(
        r#"Use::child = "child.fox";<main><fox:component name="child" props='{{}}'>{inner}</fox:component></main>"#
    );
    bundle(&[("page.fox", &page), ("child.fox", SLOTTED)])
}

fn template_cases() -> Vec<Case> {
    let recursive = || {
        registration(
            EngineBuilder::new("Node")
                .record(
                    "Node",
                    Record::new([("next", Field::optional(Type::Named("Node".into())))]).unwrap(),
                )
                .unwrap()
                .build(),
        )
    };
    let cancelled = || {
        let cancellation = Cancellation::default();
        cancellation.cancel();
        let source = "<p>x</p>";
        engine()
            .compile_with(source, cancellation)
            .err()
            .map(|e| from_template(&e, source))
    };
    let modules = || {
        let mut items: Vec<(String, String)> = (0..129)
            .map(|i| (format!("m{i}.fox"), "Fragment::flow;<p>x</p>".to_owned()))
            .collect();
        items.push(("page.fox".into(), "<p>x</p>".into()));
        let items: Vec<(&str, &str)> = items
            .iter()
            .map(|(a, b)| (a.as_str(), b.as_str()))
            .collect();
        bundle(&items)
    };
    vec![
        // Registration.
        ("FOX-T0002", None, registration(EngineBuilder::new("Page").record("bad name", Record::new([("x", Field::required(Type::String))]).unwrap()))),
        ("FOX-T0003", None, registration(EngineBuilder::new("Page").helper(Helper::new("", "1", vec![], Type::String, |_, _| Ok(json!("")))))),
        ("FOX-T0004", None, registration(EngineBuilder::new("Missing").build())),
        ("FOX-T0005", None, registration(Record::new([("bad name", Field::required(Type::String))]))),
        ("FOX-T0006", None, recursive()),
        ("FOX-T0007", None, registration(EngineBuilder::new("Page").record("Page", Record::new([("x", Field::required(Type::Named("Nope".into())))]).unwrap()).unwrap().build())),
        ("FOX-T0008", None, registration(builder().limits(limits(|l| l.depth = 0)).build())),
        // Declarations and expressions.
        ("FOX-T0009", Some((1, 30)), compile("Input::title: string = () => ;<p></p>")),
        ("FOX-T0010", Some((1, 9)), compile("Input::título: string = \"Fox\";<p></p>")),
        ("FOX-T0011", Some((1, 11)), compile("Input::x: 1 = \"a\";<p></p>")),
        ("FOX-T0012", Some((1, 20)), compile("Input::x: string = \"abc;<p></p>")),
        ("FOX-T0013", Some((1, 25)), compile("Input::amount: number = 01;<p></p>")),
        ("FOX-T0014", Some((1, 25)), compile("Input::amount: number = 1e400;<p></p>")),
        ("FOX-T0016", Some((2, 8)), compile("Input::a: string = \"x\";\nInput::a: string = \"y\";<p></p>")),
        ("FOX-T0017", Some((1, 20)), compile("Input::a: string = data.title;<p></p>")),
        ("FOX-T0018", Some((1, 1)), compile("Input::title?: string = () => \"Fox\";<p></p>")),
        ("FOX-T0019", Some((1, 68)), component(CHILD, r#"{["text"]:"x"}"#)),
        ("FOX-T0020", Some((1, 79)), component(CHILD, r#"{"text":"x","text":"y"}"#)),
        // Names and types.
        ("FOX-T0021", Some((2, 30)), compile("Input::title: string = \"Fox\";\nInput::label: string = () => inputs.Title;<p></p>")),
        ("FOX-T0022", Some((1, 29)), compile("Input::text: string = () => locals.card.heading;<p></p>")),
        ("FOX-T0023", Some((1, 26)), compile("Input::x: string = () => helpers.nope();<p></p>")),
        ("FOX-T0024", Some((1, 26)), compile("Input::x: string = () => data.nope;<p></p>")),
        ("FOX-T0025", Some((1, 26)), compile("Input::x: string = () => inputs;<p></p>")),
        ("FOX-T0026", Some((1, 26)), compile("Input::x: string = () => locals;<p></p>")),
        ("FOX-T0027", Some((1, 26)), compile("Input::x: string = () => helpers.text.upper();<p></p>")),
        ("FOX-T0028", Some((1, 45)), compile("Input::x: string = () => helpers.text.upper(1);<p></p>")),
        ("FOX-T0029", Some((1, 26)), compile("Input::x: string = () => \"a\" + 1;<p></p>")),
        ("FOX-T0030", Some((1, 26)), compile("Input::x: number = () => \"a\";<p></p>")),
        ("FOX-T0031", Some((1, 26)), compile("Input::x: string = () => data.title.foo ?? \"x\";<p></p>")),
        ("FOX-T0032", Some((1, 24)), bundle(&[("page.fox", r#"<main><fox:each items="data.maybe" as="item"></fox:each></main>"#)])),
        ("FOX-T0033", Some((1, 1)), compile("Input::label: string = () => inputs.label;<p></p>")),
        // Modules and composition.
        ("FOX-T0034", None, {
            let sources = sources(&[("a/%2e.fox", "<p>x</p>")]);
            engine().compile_bundle("a/%2e.fox", &sources).err().map(|e| Diagnostic::from_template(&e.diagnostic, None, None))
        }),
        ("FOX-T0035", Some((1, 1)), bundle(&[("page.fox", r#"Use::missing = "missing.fox";<p>x</p>"#)])),
        ("FOX-T0036", Some((1, 1)), bundle(&[("page.fox", r#"Use::a = "a.fox";<p>x</p>"#), ("a.fox", r#"Use::b = "b.fox";Fragment::flow;<p>a</p>"#), ("b.fox", r#"Use::a = "a.fox";Fragment::flow;<p>b</p>"#)])),
        ("FOX-T0037", Some((1, 16)), bundle(&[("page.fox", "Fragment::flow;<p>x</p>")])),
        ("FOX-T0038", Some((1, 1)), bundle(&[("page.fox", r#"Use::child "child.fox";<p>x</p>"#)])),
        ("FOX-T0039", Some((1, 16)), bundle(&[("page.fox", r#"Use::c = "c.fox";<p>x</p>"#), ("c.fox", "Fragment::flow;Fragment::flow;<p>x</p>")])),
        ("FOX-T0040", Some((1, 1)), bundle(&[("page.fox", r#"Use::c = "c.fox";<p>x</p>"#), ("c.fox", "Fragment::block;<p>x</p>")])),
        ("FOX-T0041", Some((1, 1)), bundle(&[("page.fox", "Slot::body;<p>x</p>")])),
        ("FOX-T0042", Some((1, 7)), bundle(&[("page.fox", "<main><fox:loop></fox:loop></main>")])),
        ("FOX-T0043", Some((1, 7)), bundle(&[("page.fox", "<main><fox:if test=true></fox:if></main>")])),
        ("FOX-T0044", Some((1, 27)), bundle(&[("page.fox", r#"<main><fox:if test="true" test="false"></fox:if></main>"#)])),
        ("FOX-T0045", Some((1, 7)), bundle(&[("page.fox", "<main><fox:if></fox:if></main>")])),
        ("FOX-T0046", Some((1, 62)), bundle(&[("page.fox", r#"<main><fox:if test="true"><fox:each items="data.tags" as="t"></fox:if></fox:each></main>"#)])),
        ("FOX-T0047", Some((1, 7)), bundle(&[("page.fox", r#"<main><fox:if test="true"><p>x</p></main>"#)])),
        ("FOX-T0048", Some((1, 7)), bundle(&[("page.fox", "<main></fox:if></main>")])),
        ("FOX-T0049", Some((1, 7)), bundle(&[("page.fox", r#"<main><fox:component name="missing" props='{}'></fox:component></main>"#)])),
        ("FOX-T0050", Some((1, 67)), component(CHILD, "data")),
        ("FOX-T0051", Some((1, 87)), component(CHILD, r#"{"text":"x","extra":"y"}"#)),
        ("FOX-T0052", Some((1, 75)), component("Fragment::flow;Input::text: string = () => \"c\";<p>$text</p>", r#"{"text":"x"}"#)),
        ("FOX-T0053", Some((1, 67)), component(CHILD, "{}")),
        ("FOX-T0054", Some((1, 71)), fill("text")),
        ("FOX-T0055", Some((1, 7)), bundle(&[("page.fox", r#"<main><fox:fill name="x"></fox:fill></main>"#)])),
        ("FOX-T0056", Some((1, 71)), fill(r#"<fox:fill name="unknown"></fox:fill>"#)),
        ("FOX-T0057", Some((1, 104)), fill(r#"<fox:fill name="body"></fox:fill><fox:fill name="body"></fox:fill>"#)),
        ("FOX-T0058", Some((1, 32)), fill("")),
        ("FOX-T0059", Some((1, 7)), bundle(&[("page.fox", r#"<main><fox:slot name="nope"></fox:slot></main>"#)])),
        ("FOX-T0060", Some((1, 47)), bundle(&[("page.fox", r#"Slot::body?: flow;<main><fox:slot name="body">x</fox:slot></main>"#)])),
        ("FOX-T0061", Some((1, 79)), bundle(&[("page.fox", r#"Slot::body?: flow;<main><fox:slot name="body"></fox:slot><fox:if test="false"><fox:slot name="body"></fox:slot></fox:if></main>"#)])),
        ("FOX-T0062", Some((1, 46)), bundle(&[("page.fox", r#"<main><fox:each items="data.cards" as="card"><fox:each items="data.cards" as="card"></fox:each></fox:each></main>"#)])),
        // HTML.
        ("FOX-T0063", Some((2, 4)), compile("Input::title: string = () => data.title;\n<p>$titel</p>")),
        ("FOX-T0064", Some((1, 1)), compile("<p>{{title}}</p>")),
        ("FOX-T0065", Some((1, 1)), compile("<action>x</action>")),
        ("FOX-T0066", Some((1, 9)), compile("<p>x</p><script>x</script>")),
        ("FOX-T0067", Some((1, 24)), compile("Input::t: string = \"a\";<p onclick=\"$t\">x</p>")),
        ("FOX-T0068", Some((1, 1)), compile("<p>fox-internal-slot-1</p>")),
        ("FOX-T0069", Some((1, 16)), component("Fragment::flow;<html><body><p>x</p></body></html>", "{}")),
        ("FOX-T0070", Some((1, 26)), bundle(&[("page.fox", r#"Use::child = "child.fox";<p><fox:component name="child" props='{}'></fox:component></p>"#), ("child.fox", "Fragment::flow;<article>child</article>")])),
        ("FOX-T0071", Some((1, 26)), bundle(&[("page.fox", r#"Use::child = "child.fox";<main><fox:component name="child" props='{}'></fox:component></main>"#), ("child.fox", "<p>document child</p>")])),
        ("FOX-T0072", Some((1, 26)), bundle(&[("page.fox", r#"Use::child = "child.fox";<a href="/x"><fox:component name="child" props='{}'></fox:component></a>"#), ("child.fox", r#"Fragment::phrasing;<a href="/y">y</a>"#)])),
        ("FOX-T0073", Some((1, 1)), bundle(&[("page.fox", r#"<table><fox:if test="true"><tr><td>x</td></tr></fox:if></table>"#)])),
        // Data, bindings and rendering.
        ("FOX-T0076", None, render("<p>x</p>", data(), json!(1))),
        ("FOX-T0077", None, registration(engine().validate_data(&json!({"title":1, "url":"/", "tags":[], "labels":{}, "cards":[]})))),
        ("FOX-T0078", None, registration(engine().validate_data(&json!({"url":"/", "tags":[], "labels":{}, "cards":[]})))),
        ("FOX-T0084", Some((1, 26)), render("Input::x: string = () => data.tags[-1] ?? \"none\";<p>$x</p>", data(), json!({}))),
        ("FOX-T0087", Some((1, 26)), render("Input::x: string = () => helpers.fail();<p>$x</p>", data(), json!({}))),
        ("FOX-T0088", Some((1, 26)), render("Input::x: string = () => helpers.bad();<p>$x</p>", data(), json!({}))),
        ("FOX-T0089", Some((1, 41)), render("Input::t: string[] = () => data.tags;<p>$t</p>", data(), json!({}))),
        ("FOX-T0090", Some((1, 44)), render("Input::u: string = () => data.url;<a href=\"$u\">x</a>", json!({"title":"t", "url":"javascript:alert(1)", "tags":[], "labels":{}, "cards":[]}), json!({}))),
        ("FOX-T0091", None, {
            let template = engine().compile("<p>x</p>").unwrap();
            template.render_with(&data(), &json!({}), RenderOptions { limits: Some(limits(|l| l.work += 1)), ..RenderOptions::default() }).err().map(|e| from_template(&e, "<p>x</p>"))
        }),
        ("FOX-T0092", None, cancelled()),
        // Resource limits.
        ("FOX-T0093", None, registration(limited(limits(|l| l.source_bytes = 4)).and_then(|e| e.compile("<p>long</p>").map(drop)))),
        ("FOX-T0094", None, registration(limited(limits(|l| l.input_bytes = 4)).and_then(|e| e.validate_data(&data())))),
        ("FOX-T0095", None, {
            let template = engine().compile("<p>long enough</p>").unwrap();
            template.render_with(&data(), &json!({}), RenderOptions { limits: Some(limits(|l| l.output_bytes = 4)), ..RenderOptions::default() }).err().map(|e| from_template(&e, ""))
        }),
        ("FOX-T0096", None, registration(limited(limits(|l| l.work = 10)).and_then(|e| e.compile("<p>long enough to need work</p>").map(drop)))),
        ("FOX-T0097", None, registration(limited(limits(|l| l.depth = 2)).and_then(|e| e.validate_data(&json!({"title":"t", "url":"/", "tags":[], "labels":{}, "cards":[{"heading":"h"}]}))))),
        ("FOX-T0098", None, modules()),
    ]
}

fn config_cases() -> Vec<Case> {
    let app = || FoxFactory::create(ServerConfig::default()).unwrap();
    let renderer = || {
        let bundle = engine()
            .compile_bundle("page.fox", &sources(&[("page.fox", "<p>x</p>")]))
            .unwrap();
        config(HttpRenderer::new(Arc::new(bundle), 0))
    };
    vec![
        ("FOX-C0002", None, server(|c| c.max_body_bytes = 0)),
        (
            "FOX-C0003",
            None,
            server(|c| c.request_timeout = Duration::ZERO),
        ),
        (
            "FOX-C0004",
            None,
            server(|c| c.request_timeout = Duration::MAX),
        ),
        ("FOX-C0005", None, server(|c| c.max_connections = 0)),
        (
            "FOX-C0006",
            None,
            health_config(|c| c.liveness_path = "no-slash".into()),
        ),
        (
            "FOX-C0007",
            None,
            health_config(|c| c.readiness_path = c.liveness_path.clone()),
        ),
        (
            "FOX-C0008",
            None,
            health_config(|c| c.cache_ttl = Duration::from_secs(61)),
        ),
        (
            "FOX-C0009",
            None,
            health_config(|c| c.total_timeout = Duration::ZERO),
        ),
        (
            "FOX-C0010",
            None,
            health_config(|c| c.shutdown_grace = Duration::from_secs(301)),
        ),
        (
            "FOX-C0011",
            None,
            config(app().health_check(check("Bad Name"))),
        ),
        (
            "FOX-C0012",
            None,
            config(app().health_check(check("db").with_timeout(Duration::ZERO))),
        ),
        (
            "FOX-C0013",
            None,
            config((0..65).try_fold(app(), |app, i| app.health_check(check(&format!("c{i}"))))),
        ),
        (
            "FOX-C0014",
            None,
            config(
                app()
                    .health_check(check("db"))
                    .and_then(|a| a.health_check(check("db"))),
            ),
        ),
        (
            "FOX-C0015",
            None,
            config(
                app()
                    .health_endpoints(HealthConfig::default())
                    .and_then(|a| {
                        a.health_endpoints(HealthConfig {
                            liveness_path: "/l2".into(),
                            readiness_path: "/r2".into(),
                            ..HealthConfig::default()
                        })
                    }),
            ),
        ),
        ("FOX-C0016", None, config(Observability::new(5000))),
        ("FOX-C0017", None, renderer()),
        (
            "FOX-C0018",
            None,
            config(Realtime::new(StreamLimits {
                queue_capacity: 0,
                ..StreamLimits::default()
            })),
        ),
        (
            "FOX-C0019",
            None,
            config(WebSocketOrigins::new(["not a url".to_owned()])),
        ),
        (
            "FOX-C0020",
            None,
            config(WebSocketOrigins::new(["https://a.example/".to_owned()])),
        ),
        (
            "FOX-C0021",
            None,
            config(
                RoomsConfig {
                    max_connections: 0,
                    ..RoomsConfig::default()
                }
                .validate(),
            ),
        ),
        ("FOX-C0022", None, cors(|c| c.origins.clear())),
        (
            "FOX-C0023",
            None,
            cors(|c| c.origins = vec!["https://a.example/".into()]),
        ),
        (
            "FOX-C0025",
            None,
            cors(|c| c.methods = vec![Method::from_bytes(b"*").unwrap()]),
        ),
        (
            "FOX-C0027",
            None,
            cors(|c| c.headers = vec!["bad header".into()]),
        ),
        ("FOX-C0028", None, cors(|c| c.headers = vec!["*".into()])),
        ("FOX-C0030", None, rate(|c| c.capacity = 0)),
        ("FOX-C0031", None, rate(|c| c.refill_per_second = 1e-300)),
        ("FOX-C0032", None, rate(|c| c.refill_per_second = 1e300)),
        ("FOX-C0033", None, assets(&[("/.env", "text/plain")])),
        (
            "FOX-C0034",
            None,
            assets(&[("/a.css", "text/css"), ("/A.css", "text/css")]),
        ),
        ("FOX-C0035", None, assets(&[("/a.css", "not a mime")])),
    ]
}

fn contract_cases() -> Vec<Case> {
    let first = |manifest: &str| {
        let temp = Temp::new();
        temp.write("fox.site.json", manifest);
        site::check(temp.0.join("fox.site.json"))
            .diagnostics
            .into_iter()
            .next()
    };
    let site_error = |result: Result<site::Publication, site::SiteError>| {
        result
            .err()
            .map(|e| Diagnostic::new(e.fox_code(), e.to_string()))
    };
    vec![
        (
            "FOX-K0001",
            None,
            site_error(site::render("/nonexistent-fox-dir/fox.site.json")),
        ),
        (
            "FOX-K0002",
            Some((2, 23)),
            first("{\n  \"format_version\": 1,,\n}"),
        ),
        (
            "FOX-K0003",
            Some((1, 30)),
            first(r#"{"format_version": 1, "colour": "red"}"#),
        ),
        (
            "FOX-K0004",
            None,
            site_case(|m, _| m["format_version"] = json!(2)),
        ),
        (
            "FOX-K0005",
            None,
            site_case(|m, _| m["output"] = json!(".hidden")),
        ),
        (
            "FOX-K0006",
            None,
            site_case(|m, _| m["pages"][0]["data"] = json!("../page.json")),
        ),
        (
            "FOX-K0007",
            None,
            site_case(|m, _| m["pages"][0]["route"] = json!("no-slash")),
        ),
        (
            "FOX-K0008",
            None,
            site_case(|m, _| m["assets"][0]["route"] = json!("/")),
        ),
        (
            "FOX-K0009",
            None,
            site_case(|m, t| {
                t.write("secret.txt", "x");
                m["assets"][0]["source"] = json!("secret.txt");
            }),
        ),
        (
            "FOX-K0010",
            None,
            site_case(|m, _| {
                m["pages"] = json!([]);
                m["assets"] = json!([]);
            }),
        ),
        (
            "FOX-K0011",
            None,
            site_case(|m, _| m["pages"][0]["data"] = json!("missing.json")),
        ),
        (
            "FOX-K0012",
            None,
            site_case(|m, t| {
                t.write("dir.json/inner", "x");
                m["pages"][0]["data"] = json!("dir.json");
            }),
        ),
        (
            "FOX-K0013",
            None,
            site_case(|_, t| {
                t.write("page.fox", [0xff, 0xfe]);
            }),
        ),
        (
            "FOX-K0014",
            None,
            site_case(|m, t| {
                for width in 3..8 {
                    m["limits"] = json!({"input_bytes": 10usize.pow(width as u32) - 1});
                    let size = serde_json::to_vec_pretty(m).unwrap().len();
                    if size < 10usize.pow(width as u32) - 1 {
                        m["limits"] = json!({"input_bytes": size});
                        t.write("fox.site.json", serde_json::to_vec_pretty(m).unwrap());
                        return;
                    }
                }
            }),
        ),
        (
            "FOX-K0015",
            None,
            site_case(|m, _| {
                m["assets"] = json!([]);
                m["limits"] = json!({"files": 2});
            }),
        ),
        (
            "FOX-K0016",
            None,
            site_case(|m, _| m["limits"] = json!({"output_bytes": 4})),
        ),
        (
            "FOX-K0017",
            None,
            site_case(|m, _| m["pages"][0]["modules"] = json!({"page.fox": "page.fox"})),
        ),
        (
            "FOX-K0018",
            None,
            site_case(|m, t| {
                t.write("big.md", "a".repeat(300 * 1024));
                m["templates"]["big.fox"] = json!({"markdown": "big.md"});
            }),
        ),
        (
            "FOX-K0019",
            None,
            site_case(|m, t| {
                t.write("many.md", "a\n\n".repeat(30_000));
                m["templates"]["many.fox"] = json!({"markdown": "many.md"});
            }),
        ),
        (
            "FOX-K0020",
            None,
            site_case(|m, t| {
                t.write("dup.md", "# A {#x}\n\n# B {#x}\n");
                m["templates"]["dup.fox"] = json!({"markdown": "dup.md"});
            }),
        ),
        ("FOX-K0022", None, site_error(site::render(".."))),
        (
            "FOX-K0023",
            None,
            site_all(|m, _| m["records"]["Page"]["title"] = json!({"type": "string["}))
                .into_iter()
                .find(|d| d.code == "FOX-K0023"),
        ),
    ]
}

fn project_cases() -> Vec<Case> {
    let loose = Temp::new();
    loose.write("views/card.fox", "<p>card</p>");
    let deep = Temp::new();
    deep.write(&format!("{}x.txt", "d/".repeat(34)), "");
    let unreadable = Temp::new();
    unreadable
        .write("site/fox.site.json", "{")
        .write("site/locked/x.fox", "<p>x</p>");
    let locked = unreadable.0.join("site/locked");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    }
    let first = |temp: &Temp, code: &str| {
        check_project(&temp.0)
            .unwrap()
            .diagnostics
            .into_iter()
            .find(|d| d.code == code)
    };
    let broken = broken_records();
    let mut cases: Vec<Case> = vec![
        ("FOX-P0001", None, first(&loose, "FOX-P0001")),
        (
            "FOX-P0009",
            None,
            check_project(broken.0.join("site/page.fox"))
                .unwrap()
                .diagnostics
                .into_iter()
                .find(|d| d.code == "FOX-P0009"),
        ),
        ("FOX-P0004", None, first(&deep, "FOX-P0004")),
    ];
    #[cfg(unix)]
    {
        let links = Temp::new();
        links.write("site/page.fox", "<p>x</p>");
        std::os::unix::fs::symlink("missing.json", links.0.join("site/fox.site.json")).unwrap();
        std::os::unix::fs::symlink("/nonexistent-fox-dir", links.0.join("gone")).unwrap();
        cases.push(("FOX-P0005", None, first(&links, "FOX-P0005")));
        cases.push(("FOX-P0006", None, first(&links, "FOX-P0006")));
        let outside = Temp::new();
        let away = Temp::new();
        std::os::unix::fs::symlink(&away.0, outside.0.join("away")).unwrap();
        cases.push(("FOX-P0007", None, first(&outside, "FOX-P0007")));
        let named = Temp::new();
        use std::os::unix::ffi::OsStrExt;
        let name = std::ffi::OsStr::from_bytes(b"bad-\xff.fox");
        let image = std::ffi::OsStr::from_bytes(b"bad-\xff.png");
        if fs::write(named.0.join(name), "<p>x</p>").is_ok() {
            fs::write(named.0.join(image), "").unwrap();
            cases.push(("FOX-P0008", None, first(&named, "FOX-P0008")));
            cases.push(("FOX-P0011", None, first(&named, "FOX-P0011")));
        } else {
            // Some file systems refuse non-UTF-8 names outright.
            for code in ["FOX-P0008", "FOX-P0011"] {
                let skipped = Diagnostic::new(code, "skipped: no non-UTF-8 names here");
                cases.push((code, None, Some(skipped)));
            }
        }
    }
    // Root can read a mode-000 directory; the case only applies otherwise.
    let code = "FOX-P0003";
    if fs::read_dir(&locked).is_err() {
        cases.push((code, None, first(&unreadable, code)));
    } else {
        let skipped = "skipped: running with permission to read mode-000 directories";
        cases.push((code, None, Some(Diagnostic::new(code, skipped))));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    }
    cases
}

/// `fox gen <args> --json` in `directory`: its first diagnostic.
fn generator(directory: &Path, args: &[&str]) -> Option<Diagnostic> {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_fox"))
        .arg("gen")
        .args(args)
        .arg("--json")
        .current_dir(directory)
        .output()
        .unwrap();
    let plan: Value = serde_json::from_slice(&output.stdout).ok()?;
    serde_json::from_value(plan["diagnostics"].get(0)?.clone()).ok()
}

fn generator_cases() -> Vec<Case> {
    let library = include_str!("../src/scaffold/lib.rs");
    let manifest = "[package]\nname = \"app\"\n\n[dependencies]\nfox-framework = \"2\"\n";
    let project = Temp::new();
    project
        .write("Cargo.toml", manifest)
        .write("src/lib.rs", library)
        .write("src/routes/taken.rs", "");
    let unmarked = Temp::new();
    unmarked
        .write("Cargo.toml", manifest)
        .write("src/lib.rs", "pub fn app() {}\n");
    let table = Temp::new();
    table
        .write(
            "Cargo.toml",
            "[dependencies.fox-framework]\nversion = \"2\"\n",
        )
        .write("src/lib.rs", library);
    let empty = Temp::new();
    let dir = project.0.as_path();
    let mut cases: Vec<Case> = vec![
        ("FOX-G0001", None, generator(dir, &["route", "Users"])),
        ("FOX-G0002", None, generator(dir, &["route", "type"])),
        ("FOX-G0003", None, generator(dir, &["route", "taken"])),
        (
            "FOX-G0004",
            None,
            generator(dir, &["route", "a", "--method", "get"]),
        ),
        (
            "FOX-G0005",
            None,
            generator(dir, &["route", "a", "--path", "a"]),
        ),
        (
            "FOX-G0006",
            None,
            generator(dir, &["route", "a", "--path", "/hello/:x"]),
        ),
        (
            "FOX-G0007",
            None,
            generator(dir, &["plugin", "a", "--depends-on", "missing"]),
        ),
        ("FOX-G0008", None, generator(&empty.0, &["route", "a"])),
        ("FOX-G0009", None, generator(&unmarked.0, &["route", "a"])),
        ("FOX-G0010", None, generator(&table.0, &["adapter", "a"])),
        (
            "FOX-G0012",
            None,
            generator(dir, &["adapter", "a", "--timeout-ms", "0"]),
        ),
    ];
    #[cfg(unix)]
    {
        let linked = Temp::new();
        linked
            .write("Cargo.toml", manifest)
            .write("src/lib.rs", library);
        std::os::unix::fs::symlink(&empty.0, linked.0.join("src/adapters")).unwrap();
        cases.push(("FOX-G0011", None, generator(&linked.0, &["adapter", "a"])));
    }
    cases
}

fn all_cases() -> Vec<Case> {
    let mut cases = template_cases();
    cases.extend(config_cases());
    cases.extend(contract_cases());
    cases.extend(project_cases());
    cases.extend(generator_cases());
    cases
}

#[test]
fn every_code_is_triggered_with_its_code_span_and_hint() {
    let mut failures = Vec::new();
    for (code, span, diagnostic) in all_cases() {
        let Some(diagnostic) = diagnostic else {
            failures.push(format!("{code}: trigger produced no failure"));
            continue;
        };
        let info = lookup(code).unwrap_or_else(|| panic!("{code} is not catalogued"));
        let actual = diagnostic.span.map(|s| (s.line, s.column));
        if diagnostic.code != code || actual != span || diagnostic.hint != info.hint {
            failures.push(format!(
                "{code}: got {} span {actual:?} ({}), expected span {span:?}",
                diagnostic.code, diagnostic.message
            ));
        }
        assert!(!diagnostic.hint.is_empty());
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn every_catalogue_code_has_a_trigger_or_a_reason() {
    let triggered: BTreeSet<&str> = all_cases().iter().map(|(code, _, _)| *code).collect();
    let unreachable: BTreeSet<&str> = UNREACHABLE.iter().map(|(code, _)| *code).collect();
    for info in catalogue().iter().filter(|i| i.status == Status::Active) {
        assert!(
            triggered.contains(info.code) ^ unreachable.contains(info.code),
            "{} needs exactly one of: a trigger case, or an UNREACHABLE reason",
            info.code
        );
    }
    for (code, reason) in UNREACHABLE {
        assert!(lookup(code).is_some() && !reason.is_empty());
    }
}

/// The closest sources to the render-time guards fail earlier, at compile
/// time, with the code a person or model can act on.
#[test]
fn preempted_by_static_analysis() {
    for (source, code) in [
        (
            "Input::x: string | null = () => data.subtitle;<p>$x</p>",
            "FOX-T0030",
        ),
        (
            "Input::x: string = () => data.maybe[0] ?? \"none\";<p>$x</p>",
            "FOX-T0031",
        ),
        (
            "Input::i?: number;\nInput::x: string = () => data.tags[inputs.i] ?? \"none\";<p>$x</p>",
            "FOX-T0031",
        ),
        (
            "Input::o?: string;\nInput::x: string[] = () => [inputs.o];<p>x</p>",
            "FOX-T0030",
        ),
        (
            "Input::o?: string;\nInput::x: string = () => helpers.text.upper(inputs.o) ?? \"x\";<p>$x</p>",
            "FOX-T0028",
        ),
    ] {
        assert_eq!(
            compile(source).map(|d| d.code).as_deref(),
            Some(code),
            "{source}"
        );
    }
}

/// HTML rejections point at the line where the offending tag starts, and
/// line breaks are LF, CRLF or a lone CR, as the HTML tokenizer counts them.
#[test]
fn html_rejections_report_the_tag_start_line() {
    for (source, code, position) in [
        (
            "Input::x: string = \"a\";<video\n onclick=\"$x\"\n></video>",
            "FOX-T0067",
            (1, 24),
        ),
        (
            "<p>a</p>\n<script\n type=\"x\"\n>x</script>",
            "FOX-T0066",
            (2, 1),
        ),
        (
            "<p>a</p>\r<p>b</p>\r<script>x</script>",
            "FOX-T0066",
            (3, 1),
        ),
        (
            "<p>a</p>\r\n<p>b</p>\r\n<script>x</script>",
            "FOX-T0066",
            (3, 1),
        ),
        (
            "<p>a</p>\r<p>b</p>\n<SCRIPT\r>x</script>",
            "FOX-T0066",
            (3, 1),
        ),
        // Repeated tags on one line: the first one, not the last.
        (
            "<script>a()</script><p>x</p><script>b()</script>",
            "FOX-T0066",
            (1, 1),
        ),
        // Bogus and abrupt comments end where they are, not at a later
        // `<!--`, so the next tag is still found in place.
        (
            "<?x?>\n<script>a()</script>\n<!-- c -->\n<script>b()</script>",
            "FOX-T0066",
            (2, 1),
        ),
        (
            "<!-->\n<script>a()</script>\n<!-- c -->\n<script>b()</script>",
            "FOX-T0066",
            (2, 1),
        ),
        (
            "<!--->\n<script>a()</script>\n<!-- c -->\n<script>b()</script>",
            "FOX-T0066",
            (2, 1),
        ),
        (
            "<!x>\n</ 3>\n<script>a()</script>\n<!-- c -->\n<script>b()</script>",
            "FOX-T0066",
            (3, 1),
        ),
        // Look-alikes inside an attribute value or a comment are skipped.
        (
            "<p title=\"<script>\"></p><!-- <script> --><script>x</script>",
            "FOX-T0066",
            (1, 42),
        ),
        (
            "Input::x: string = \"a\";<p title='a>b'>x</p><p>y</p><video onclick=\"$x\"></video>",
            "FOX-T0067",
            (1, 52),
        ),
    ] {
        let diagnostic = compile(source).expect("rejected");
        assert_eq!(diagnostic.code, code, "{source:?}");
        let span = diagnostic.span.expect("span");
        assert_eq!(
            (span.line, span.column),
            position,
            "{source:?}: {}",
            diagnostic.message
        );
    }
}

#[test]
fn json_errors_point_at_the_broken_position() {
    let temp = Temp::new();
    temp.write(
        "fox.site.json",
        "{\n  \"format_version\": 1,\n  \"data_type\": \"Page\"\n  \"records\": {}\n}",
    );
    let diagnostic = &site::check(temp.0.join("fox.site.json")).diagnostics[0];
    assert_eq!(diagnostic.code, "FOX-K0002");
    assert_eq!(diagnostic.file.as_deref(), Some("fox.site.json"));
    assert_eq!(diagnostic.span.map(|s| (s.line, s.column)), Some((4, 3)));

    // Columns count characters, not bytes: `í` and `ñ` are two bytes each.
    let found = site_all(|_, temp| {
        temp.write("page.json", r#"{"título": "Añadir",, }"#);
    });
    let diagnostic = &found[0];
    assert_eq!(diagnostic.code, "FOX-K0002");
    assert_eq!(diagnostic.file.as_deref(), Some("page.json"));
    assert_eq!(diagnostic.span.map(|s| (s.line, s.column)), Some((1, 21)));
    assert!(
        diagnostic.message.ends_with("at line 1 column 21"),
        "{}",
        diagnostic.message
    );
}

/// The check reads inputs under the manifest's own `limits`, as the build
/// does: a page input larger than the default ceiling passes when the
/// manifest allows it, and fails when it does not.
#[test]
fn manifest_limits_apply_to_every_input() {
    let padded = |temp: &Temp| {
        let mut data = br#"{"title":"Fox"}"#.to_vec();
        data.resize(33 * 1024 * 1024, b' ');
        temp.write("page.json", data);
    };
    let allowed = site_all(|manifest, temp| {
        padded(temp);
        manifest["limits"] = json!({"input_bytes": 64 * 1024 * 1024});
    });
    assert!(allowed.is_empty(), "{allowed:?}");
    let refused = site_all(|_, temp| padded(temp));
    assert_eq!(refused.first().map(|d| d.code.as_str()), Some("FOX-K0014"));
}

/// A manifest with several bad records reports every one of them.
#[test]
fn every_bad_record_is_reported() {
    let found = site_all(|manifest, _| {
        manifest["records"]["Page"]["title"] = json!({"type": "string["});
        manifest["records"]["Other"] = json!({"count": {"type": "[]"}});
        manifest["records"]["Third"] = json!({"name": {"type": "string"}});
    });
    let found: Vec<_> = errors(found);
    let messages: Vec<_> = found.iter().map(|d| d.message.as_str()).collect();
    assert_eq!(found.len(), 2, "{messages:?}");
    assert!(
        messages
            .iter()
            .any(|m| m.contains("record `Page`, field `title`"))
    );
    assert!(
        messages
            .iter()
            .any(|m| m.contains("record `Other`, field `count`"))
    );
}

/// Templates a manifest names are never reported as unreferenced
/// (`FOX-P0001`), even when the manifest or its records are broken: page
/// modules count, a schema error still names its templates, and a manifest
/// that is not JSON covers every template under its directory.
#[test]
fn broken_manifests_do_not_report_their_templates_as_unreferenced() {
    let temp = Temp::new();
    temp.write("site/page.fox", PAGE)
        .write("site/part.fox", "<p>part</p>")
        .write("site/page.json", r#"{"title":"Fox"}"#)
        .write(
            "site/fox.site.json",
            serde_json::to_vec(&json!({
                "format_version": 1, "data_type": "Page",
                "records": {"Page": {"title": {"type": "strin"}}},
                "templates": {"page.fox": "page.fox"},
                "pages": [{"route": "/", "template": "page.fox", "data": "page.json",
                           "modules": {"part.fox": "part.fox"}}],
                "assets": [], "output": "dist"
            }))
            .unwrap(),
        )
        .write("schema/view.fox", "<p>view</p>")
        .write(
            "schema/fox.site.json",
            r#"{"format_version": 1, "unknown": true, "templates": {"view.fox": "view.fox"}}"#,
        )
        .write("syntax/a.fox", "<p>a</p>")
        .write("syntax/nested/b.fox", "<p>b</p>")
        .write("syntax/fox.site.json", r#"{"format_version": 1,,}"#)
        .write("loose/c.fox", "<p>c</p>");
    let report = check_project(&temp.0).unwrap();
    let unreferenced: Vec<_> = report
        .diagnostics
        .iter()
        .filter(|d| d.code == "FOX-P0001")
        .filter_map(|d| d.file.as_deref())
        .collect();
    assert_eq!(unreferenced, ["loose/c.fox"], "{:?}", report.diagnostics);
    let files: Vec<_> = report
        .diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .filter_map(|d| d.file.as_deref())
        .collect();
    for file in [
        "site/fox.site.json",
        "schema/fox.site.json",
        "syntax/fox.site.json",
    ] {
        assert!(files.contains(&file), "no error in {file}: {files:?}");
    }
}

/// A manifest that cannot be checked is an error, never a pass.
#[test]
fn an_unchecked_manifest_is_an_error() {
    assert_eq!(lookup("FOX-P0002").unwrap().severity, Severity::Error);
}

/// A walk cut short leaves files unchecked, so it fails the run.
#[test]
fn a_walk_limit_is_an_error() {
    let deep = Temp::new();
    deep.write(&format!("{}fox.site.json", "d/".repeat(34)), "{}");
    let report = check_project(&deep.0).unwrap();
    assert!(report.has_errors(), "{:?}", report.diagnostics);
    assert_eq!(lookup("FOX-P0004").unwrap().severity, Severity::Error);
}

/// Links inside the project are followed, each real file once, and loops
/// end; broken links and links that leave the project are reported, as an
/// error for a manifest and a warning otherwise.
#[cfg(unix)]
#[test]
fn symlinks_inside_the_project_are_followed_and_others_reported() {
    use std::os::unix::fs::symlink;
    let outside = Temp::new();
    outside
        .write("fox.site.json", "{")
        .write("views/x.fox", "<p>x</p>");
    let temp = Temp::new();
    temp.write("real/fox.site.json", r#"{"format_version": 1,,}"#)
        .write("shared/fox.site.json", "[")
        .write("linked/keep.txt", "");
    let root = &temp.0;
    symlink("real", root.join("alias")).unwrap();
    symlink("..", root.join("real/up")).unwrap();
    symlink(".", root.join("self")).unwrap();
    symlink("../shared/fox.site.json", root.join("linked/fox.site.json")).unwrap();
    symlink(outside.0.join("fox.site.json"), root.join("external.json")).unwrap();
    fs::create_dir(root.join("ext")).unwrap();
    symlink(
        outside.0.join("fox.site.json"),
        root.join("ext/fox.site.json"),
    )
    .unwrap();
    symlink(outside.0.join("views"), root.join("views")).unwrap();
    fs::create_dir(root.join("broken")).unwrap();
    symlink("missing.json", root.join("broken/fox.site.json")).unwrap();
    let report = check_project(root).unwrap();
    let found: Vec<_> = report
        .diagnostics
        .iter()
        .map(|d| (d.code.as_str(), d.severity, d.file.as_deref().unwrap_or("")))
        .collect();
    assert_eq!(
        found,
        [
            ("FOX-P0005", Severity::Error, "broken/fox.site.json"),
            ("FOX-P0005", Severity::Error, "ext/fox.site.json"),
            ("FOX-P0006", Severity::Warning, "external.json"),
            // `fox site build` refuses a linked manifest even inside the
            // project, so the check does not check it through the link.
            ("FOX-P0005", Severity::Error, "linked/fox.site.json"),
            ("FOX-K0002", Severity::Error, "real/fox.site.json"),
            ("FOX-K0002", Severity::Error, "shared/fox.site.json"),
            // Whatever is behind a directory link that leaves the project is
            // unchecked: an error.
            ("FOX-P0007", Severity::Error, "views"),
        ],
        "{:?}",
        report.diagnostics
    );
}

/// Every module a manifest names is compiled, even when no page imports it:
/// a broken unused template or page module fails the check, and a valid one
/// (a fragment that only compiles inside a bundle) passes.
#[test]
fn unused_templates_and_page_modules_are_compiled() {
    let valid = site_all(|manifest, temp| {
        temp.write("card.fox", CHILD);
        manifest["templates"]["card.fox"] = json!("card.fox");
    });
    assert!(valid.is_empty(), "{valid:?}");
    let found = site_all(|manifest, temp| {
        temp.write("unused.fox", "<main>\n<p>$nope</p>\n</main>")
            .write("extra.fox", "Fragment::flow;<p>$gone</p>");
        manifest["templates"]["unused.fox"] = json!("unused.fox");
        manifest["pages"][0]["modules"] = json!({"extra.fox": "extra.fox"});
    });
    let found: Vec<_> = errors(found);
    let found: Vec<_> = found
        .iter()
        .map(|d| {
            let span = d.span.map(|s| (s.line, s.column));
            (d.code.as_str(), d.file.as_deref(), span)
        })
        .collect();
    assert_eq!(
        found,
        [
            ("FOX-T0063", Some("extra.fox"), Some((1, 19))),
            ("FOX-T0063", Some("unused.fox"), Some((2, 4))),
        ]
    );
}

/// Errors only, without notes such as `FOX-K0023`.
fn errors(found: Vec<Diagnostic>) -> Vec<Diagnostic> {
    found
        .into_iter()
        .filter(|d| d.severity == Severity::Error)
        .collect()
}

fn codes(found: &[Diagnostic]) -> Vec<(&str, Option<&str>)> {
    found
        .iter()
        .map(|d| (d.code.as_str(), d.file.as_deref()))
        .collect()
}

/// An unreadable template skips only itself: the other unused templates are
/// still compiled, and so are a page's modules that do not import it.
#[test]
fn an_unreadable_module_skips_only_itself() {
    let found = site_all(|manifest, temp| {
        temp.write("broken.fox", "<main><p>$nope</p></main>")
            .write("fine.fox", "<main><p>ok</p></main>")
            .write("part.fox", "Fragment::flow;<p>$gone</p>");
        manifest["templates"]["missing.fox"] = json!("missing.fox");
        manifest["templates"]["broken.fox"] = json!("broken.fox");
        manifest["templates"]["fine.fox"] = json!("fine.fox");
        manifest["pages"][0]["modules"] = json!({"part.fox": "part.fox"});
    });
    let found = errors(found);
    assert_eq!(
        codes(&found),
        [
            ("FOX-K0011", Some("missing.fox")),
            ("FOX-T0063", Some("part.fox")),
            ("FOX-T0063", Some("broken.fox")),
        ],
        "{found:?}"
    );
}

/// Publication rules that need neither templates nor data are reported in
/// the same run as template errors; only the totals wait, with a note.
#[test]
fn publication_rules_are_reported_with_other_errors() {
    let found = site_all(|manifest, temp| {
        temp.write("page.fox", "<main><p>$nope</p></main>")
            .write("extra.fox", "<main></main>");
        manifest["output"] = json!(".hidden");
        manifest["assets"] = json!([
            {"route": "/", "source": "site.css"},
            {"route": "/x.css", "source": ".secret.css"}
        ]);
        manifest["pages"][0]["modules"] = json!({"page.fox": "extra.fox"});
    });
    let codes = codes(&found);
    for expected in [
        ("FOX-K0005", Some("fox.site.json")),
        ("FOX-K0008", Some("fox.site.json")),
        ("FOX-K0009", Some(".secret.css")),
        ("FOX-K0017", Some("fox.site.json")),
        ("FOX-T0063", Some("page.fox")),
        ("FOX-K0023", Some("fox.site.json")),
    ] {
        assert!(codes.contains(&expected), "{expected:?} missing: {found:?}");
    }
    let note = found.iter().find(|d| d.code == "FOX-K0023").unwrap();
    assert_eq!(note.severity, Severity::Info);
    assert!(
        note.message.contains("total input bytes"),
        "{}",
        note.message
    );
}

/// Limits are validated before they are used: an out-of-range limit is
/// reported and the default per-file ceiling still applies.
#[test]
fn invalid_limits_are_reported_and_never_used() {
    let padded = |temp: &Temp| {
        let mut data = br#"{"title":"Fox"}"#.to_vec();
        data.resize(33 * 1024 * 1024, b' ');
        temp.write("page.json", data);
    };
    let found = site_all(|manifest, temp| {
        padded(temp);
        manifest["limits"] = json!({"input_bytes": usize::MAX});
    });
    let codes = codes(&found);
    assert!(
        codes.contains(&("FOX-K0004", Some("fox.site.json"))),
        "{found:?}"
    );
    assert!(
        codes.contains(&("FOX-K0014", Some("page.json"))),
        "{found:?}"
    );
    let zero = site_all(|manifest, _| manifest["limits"] = json!({"files": 0}));
    assert_eq!(zero.first().map(|d| d.code.as_str()), Some("FOX-K0004"));
}

/// The check enforces the manifest's total output and input byte limits as
/// the build does: pages rendering more than `output_bytes` fail with
/// `FOX-K0016`, inputs over `input_bytes` with `FOX-K0014`.
#[test]
fn total_byte_limits_are_enforced() {
    let big = format!(r#"{{"title":"{}"}}"#, "x".repeat(2500));
    let output = site_all(|manifest, temp| {
        temp.write("page.json", &big);
        manifest["limits"] = json!({"output_bytes": 1000});
    });
    assert_eq!(
        codes(&output),
        [("FOX-K0016", Some("fox.site.json"))],
        "{output:?}"
    );
    // Every file fits the limit on its own; together they do not.
    let input = site_all(|manifest, temp| {
        temp.write("page.json", &big);
        manifest["limits"] = json!({"input_bytes": 2600});
    });
    assert_eq!(
        codes(&input),
        [("FOX-K0014", Some("fox.site.json"))],
        "{input:?}"
    );
    let fits = site_all(|manifest, temp| {
        temp.write("page.json", &big);
        manifest["limits"] = json!({"output_bytes": 20_000, "input_bytes": 20_000});
    });
    assert!(fits.is_empty(), "{fits:?}");
}

/// The walk's skip rules apply to link targets: links into `node_modules`,
/// `target` or a hidden directory are not followed. A directory link is
/// skipped silently, as the directory itself is, unless it leads straight to
/// a site, which would then go unchecked (an error).
#[cfg(unix)]
#[test]
fn links_into_skipped_directories_are_not_followed() {
    use std::os::unix::fs::symlink;
    let temp = Temp::new();
    let deep = "d/".repeat(34);
    for skipped in ["node_modules", "target", ".cache"] {
        temp.write(&format!("{skipped}/fox.site.json"), "{")
            .write(&format!("{skipped}/x.fox"), "<p>x</p>")
            .write(&format!("{skipped}/{deep}x.fox"), "<p>x</p>");
    }
    temp.write("site/keep.txt", "");
    let root = &temp.0;
    symlink("../node_modules", root.join("site/vendor")).unwrap();
    symlink("../target", root.join("site/build")).unwrap();
    symlink("../.cache", root.join("site/cache")).unwrap();
    symlink("../node_modules/x.fox", root.join("site/item.fox")).unwrap();
    symlink(
        "../node_modules/fox.site.json",
        root.join("site/fox.site.json"),
    )
    .unwrap();
    let report = check_project(root).unwrap();
    // Nothing behind the links is walked. Each directory link leads straight
    // to a `fox.site.json` that would go unchecked: an error. The linked
    // manifest is an error because `fox site build` refuses it.
    let found: Vec<_> = report
        .diagnostics
        .iter()
        .map(|d| (d.code.as_str(), d.severity, d.file.as_deref()))
        .collect();
    assert_eq!(
        found,
        [
            ("FOX-P0007", Severity::Error, Some("site/build")),
            ("FOX-P0007", Severity::Error, Some("site/cache")),
            ("FOX-P0005", Severity::Error, Some("site/fox.site.json")),
            ("FOX-P0006", Severity::Warning, Some("site/item.fox")),
            ("FOX-P0007", Severity::Error, Some("site/vendor")),
        ]
    );
    let project = fox_framework::diagnostics::Project::discover(root).unwrap();
    assert!(project.manifests().is_empty() && project.templates().is_empty());
}

/// A directory link to build output or a package's files inside a skipped
/// directory (`public -> node_modules/pkg/dist`, `out -> target/site`)
/// is skipped silently, as the directory itself is: a clean site stays clean.
#[cfg(unix)]
#[test]
fn links_to_build_output_in_skipped_directories_pass() {
    use std::os::unix::fs::symlink;
    let temp = Temp::new();
    clean_site(&temp, "site");
    temp.write("node_modules/pkg/dist/app.js", "")
        .write("node_modules/pkg/dist/part.fox", "<p>x</p>")
        .write("target/site/index.html", "");
    let without = check_project(&temp.0).unwrap();
    assert!(without.diagnostics.is_empty(), "{:?}", without.diagnostics);
    symlink("node_modules/pkg/dist", temp.0.join("public")).unwrap();
    symlink("target/site", temp.0.join("out")).unwrap();
    let report = check_project(&temp.0).unwrap();
    assert!(report.diagnostics.is_empty(), "{:?}", report.diagnostics);
    assert!(!report.has_errors());
}

/// A `.fox` path is checked through the nearest enclosing manifest that
/// references it, reporting only that file's diagnostics; without one it is
/// not checked (`FOX-P0001`). The search stops at a repository root.
#[test]
fn a_template_path_is_checked_through_its_manifest() {
    let temp = Temp::new();
    temp.write("outer/fox.site.json", "{")
        .write("outer/repo/.git/HEAD", "")
        .write("outer/repo/loose.fox", "<p>$nope</p>")
        .write("outer/repo/site/page.fox", "<main><p>$nope</p></main>")
        .write(
            "outer/repo/site/parts/card.fox",
            "<main><p>$gone</p></main>",
        )
        .write("outer/repo/site/page.json", r#"{"title":"Fox"}"#)
        .write("outer/repo/site/about.json", r#"{"title":"Fox","extra":1}"#)
        .write(
            "outer/repo/site/fox.site.json",
            serde_json::to_vec(&json!({
                "format_version": 1, "data_type": "Page",
                "records": {"Page": {"title": {"type": "string"}}},
                "templates": {"page.fox": "page.fox", "parts/card.fox": "parts/card.fox"},
                "pages": [
                    {"route": "/", "template": "page.fox", "data": "page.json"},
                    {"route": "/about/", "template": "page.fox", "data": "about.json"}
                ],
                "assets": [], "output": "dist"
            }))
            .unwrap(),
        );
    let repo = temp.0.join("outer/repo");
    let summary = |path: &str| {
        let report = check_project(repo.join(path)).unwrap();
        // One run per check, also for a single file.
        let checks: Vec<_> = report.checks.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(checks, ["site-manifests", "templates"]);
        let found: Vec<(String, Option<String>)> = report
            .diagnostics
            .iter()
            .map(|d| (d.code.clone(), d.file.clone()))
            .collect();
        (report.has_errors(), found)
    };
    let own = |code: &str, file: &str| (code.to_owned(), Some(file.to_owned()));
    // The file's own diagnostics and everything not about another template
    // (here a page's data and the note on unchecked totals); card.fox's
    // error is left out of page.fox's report and the other way round.
    assert_eq!(
        summary("site/page.fox"),
        (
            true,
            vec![
                own("FOX-T0024", "about.json"),
                own("FOX-K0023", "fox.site.json"),
                own("FOX-T0063", "page.fox"),
            ]
        )
    );
    assert_eq!(
        summary("site/parts/card.fox"),
        (
            true,
            vec![
                own("FOX-T0024", "../about.json"),
                own("FOX-K0023", "../fox.site.json"),
                own("FOX-T0063", "card.fox"),
            ]
        )
    );
    // outer/fox.site.json lies above the repository root: not used.
    assert_eq!(
        summary("loose.fox"),
        (false, vec![own("FOX-P0001", "loose.fox")])
    );
}

/// `fox check` follows links exactly as `fox site build` does: a manifest's
/// directory is opened through links, so a linked site directory builds and
/// checks clean; files inside a site are opened without following links, so
/// a linked template fails both.
#[cfg(unix)]
#[test]
fn links_are_followed_exactly_as_the_build_follows_them() {
    use std::os::unix::fs::symlink;
    let manifest = serde_json::to_vec(&json!({
        "format_version": 1, "data_type": "Page",
        "records": {"Page": {"title": {"type": "string"}}},
        "templates": {"page.fox": "page.fox"},
        "pages": [{"route": "/", "template": "page.fox", "data": "page.json"}],
        "assets": [], "output": "dist"
    }))
    .unwrap();
    let temp = Temp::new();
    temp.write("real/page.fox", PAGE)
        .write("real/page.json", r#"{"title":"Fox"}"#)
        .write("real/fox.site.json", &manifest)
        .write("shared/page.fox", PAGE)
        .write("other/page.json", r#"{"title":"Fox"}"#)
        .write("other/fox.site.json", &manifest);
    let root = &temp.0;
    symlink("real", root.join("alias")).unwrap();
    symlink("../shared/page.fox", root.join("other/page.fox")).unwrap();

    assert!(site::render(root.join("alias/fox.site.json")).is_ok());
    assert!(site::render(root.join("other/fox.site.json")).is_err());
    let report = check_project(root).unwrap();
    let found: Vec<_> = report
        .diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .map(|d| (d.code.as_str(), d.file.as_deref()))
        .collect();
    assert_eq!(
        found,
        [("FOX-K0011", Some("other/page.fox"))],
        "{:?}",
        report.diagnostics
    );
}

/// A template whose manifest fails before it is compiled is not passed:
/// the manifest's own errors are kept and the template is reported as not
/// compiled (`FOX-P0009`).
#[test]
fn a_template_behind_a_broken_manifest_is_an_error() {
    let report = check_project(broken_records().0.join("site/page.fox")).unwrap();
    assert!(report.has_errors());
    let found: Vec<_> = report
        .diagnostics
        .iter()
        .map(|d| (d.code.as_str(), d.file.as_deref()))
        .collect();
    assert_eq!(
        found,
        [
            ("FOX-K0023", Some("fox.site.json")),
            ("FOX-T0009", Some("fox.site.json")),
            ("FOX-P0009", Some("page.fox")),
        ],
        "{:?}",
        report.diagnostics
    );
}

/// A site whose record type is invalid, so no template compiles.
fn broken_records() -> Temp {
    let temp = Temp::new();
    temp.write(".git/HEAD", "")
        .write("site/page.fox", PAGE)
        .write("site/page.json", r#"{"title":"Fox"}"#)
        .write(
            "site/fox.site.json",
            serde_json::to_vec(&json!({
                "format_version": 1, "data_type": "Page",
                "records": {"Page": {"title": {"type": "string["}}},
                "templates": {"page.fox": "page.fox"},
                "pages": [{"route": "/", "template": "page.fox", "data": "page.json"}],
                "assets": [], "output": "dist"
            }))
            .unwrap(),
        );
    temp
}

/// A small site in a repository, with `page.fox` as its only page template;
/// `files` adds or replaces files under `site/`.
fn single_site(templates: Value, files: &[(&str, &str)]) -> Temp {
    let temp = Temp::new();
    temp.write(".git/HEAD", "")
        .write("site/page.json", r#"{"title":"Fox"}"#)
        .write(
            "site/fox.site.json",
            serde_json::to_vec(&json!({
                "format_version": 1, "data_type": "Page",
                "records": {"Page": {"title": {"type": "string"}}},
                "templates": templates,
                "pages": [{"route": "/", "template": "page.fox", "data": "page.json"}],
                "assets": [], "output": "dist"
            }))
            .unwrap(),
        );
    for (path, contents) in files {
        temp.write(&format!("site/{path}"), contents);
    }
    temp
}

fn errors_in(report: &fox_framework::diagnostics::Report) -> Vec<(&str, Option<&str>)> {
    report
        .diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .map(|d| (d.code.as_str(), d.file.as_deref()))
        .collect()
}

/// A linked template is looked up from the path as given, so the manifest
/// beside the link checks it and the build's no-follow rule rejects it,
/// exactly as when checking the whole site.
#[cfg(unix)]
#[test]
fn a_linked_template_path_fails_as_in_directory_mode() {
    let temp = single_site(json!({"page.fox": "link.fox"}), &[]);
    temp.write("shared/real.fox", PAGE);
    std::os::unix::fs::symlink("../shared/real.fox", temp.0.join("site/link.fox")).unwrap();
    let site = check_project(temp.0.join("site")).unwrap();
    assert_eq!(errors_in(&site), [("FOX-K0011", Some("link.fox"))]);
    let single = check_project(temp.0.join("site/link.fox")).unwrap();
    assert_eq!(errors_in(&single), [("FOX-K0011", Some("link.fox"))]);
}

/// A template that fails because a module it imports is broken shows that
/// module's error, not a misleading "not compiled" error.
#[test]
fn a_template_shows_errors_in_the_modules_it_imports() {
    let page = r#"Use::card = "card.fox";
<!DOCTYPE html><html><head><title>x</title></head><body><fox:component name="card" props='{"text":"x"}'></fox:component></body></html>"#;
    let temp = single_site(
        json!({"page.fox": "page.fox", "card.fox": "card.fox", "other.fox": "other.fox"}),
        &[
            ("page.fox", page),
            (
                "card.fox",
                "Fragment::flow;Input::text: string;<p>$txet</p>",
            ),
            ("other.fox", "Fragment::flow;<p>$gone</p>"),
        ],
    );
    let report = check_project(temp.0.join("site/page.fox")).unwrap();
    // card.fox is in page.fox's import closure; other.fox is not.
    assert_eq!(errors_in(&report), [("FOX-T0063", Some("card.fox"))]);
}

/// A module a template imports that cannot be read stays in the template's
/// import closure: checking the template reports that read error, not only
/// "not compiled" with nothing to fix.
#[test]
fn a_template_shows_read_errors_of_the_modules_it_imports() {
    let page = r#"Use::card = "card";
<!DOCTYPE html><html><head><title>x</title></head><body><fox:component name="card" props='{"text":"x"}'></fox:component></body></html>"#;
    let temp = single_site(
        json!({"page.fox": "page.fox", "card": "parts/card.fox"}),
        &[("page.fox", page)],
    );
    let report = check_project(temp.0.join("site/page.fox")).unwrap();
    assert_eq!(
        errors_in(&report),
        [("FOX-K0011", Some("parts/card.fox"))],
        "{:?}",
        report.diagnostics
    );
    assert!(report.has_errors());
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.message.contains("parts/card.fox")),
        "{:?}",
        report.diagnostics
    );
}

/// The same holds for a shared template in a manifest without pages, where
/// only the standalone check of unreached templates reads its imports.
#[test]
fn a_shared_template_without_pages_shows_read_errors_of_its_imports() {
    let layout = r#"Use::card = "card";
Fragment::flow;<section><fox:component name="card" props='{"text":"x"}'></fox:component></section>"#;
    let temp = Temp::new();
    temp.write(".git/HEAD", "")
        .write("site/layout.fox", layout)
        .write("site/site.css", "body{}")
        .write(
            "site/fox.site.json",
            serde_json::to_vec(&json!({
                "format_version": 1, "data_type": "Page",
                "records": {"Page": {"title": {"type": "string"}}},
                "templates": {"layout.fox": "layout.fox", "card": "parts/card.fox"},
                "pages": [],
                "assets": [{"route": "/site.css", "source": "site.css"}],
                "output": "dist"
            }))
            .unwrap(),
        );
    let report = check_project(temp.0.join("site/layout.fox")).unwrap();
    assert_eq!(
        errors_in(&report),
        [("FOX-K0011", Some("parts/card.fox"))],
        "{:?}",
        report.diagnostics
    );
}

/// A data-mismatch pointer names record fields and array indexes, but a
/// `map<…>` key or an unknown field comes from the data and is written `*`:
/// page data never reaches a diagnostic.
#[test]
fn data_mismatch_pointers_never_repeat_keys_from_the_data() {
    let found = site_all(|manifest, temp| {
        manifest["records"]["Page"]["emails"] = json!({"type": "map<boolean>"});
        temp.write(
            "page.json",
            r#"{"title":"Fox","emails":{"alice@corp.com":"yes"}}"#,
        );
    });
    let mismatch = found
        .iter()
        .find(|d| d.file.as_deref() == Some("page.json"))
        .unwrap_or_else(|| panic!("{found:?}"));
    assert!(
        mismatch.message.contains("at `/emails/*`"),
        "{}",
        mismatch.message
    );
    let unknown = site_all(|_, temp| {
        temp.write("page.json", r#"{"title":"Fox","bob@corp.com":true}"#);
    });
    let unknown = unknown
        .iter()
        .find(|d| d.file.as_deref() == Some("page.json"))
        .unwrap_or_else(|| panic!("{unknown:?}"));
    assert!(unknown.message.contains("at `/*`"), "{}", unknown.message);
    for diagnostic in found.iter().chain([unknown]) {
        let json = serde_json::to_string(diagnostic).unwrap();
        assert!(!json.contains("corp.com"), "{json}");
    }
}

/// The data-mismatch pointer names the field the engine's own validation
/// stops at: unknown keys first, then each record field in name order,
/// missing or with a wrong value, so the pointer and the code agree.
#[test]
fn data_mismatch_pointers_follow_the_engine_order() {
    let records = json!({
        "Page": {
            "a": {"type": "string"},
            "b": {"type": "string"},
            "c": {"type": "Item[]", "optional": true}
        },
        "Item": {"x": {"type": "number"}, "y": {"type": "string"}}
    });
    let cases: &[(&str, &str, &str)] = &[
        // A wrong `a` comes before a missing `b`.
        (r#"{"a": 1}"#, "FOX-T0077", "/a"),
        (r#"{"b": "x"}"#, "FOX-T0078", "/a"),
        (r#"{"a": "x", "b": true}"#, "FOX-T0077", "/b"),
        // An unknown key wins over every field, and is not named.
        (r#"{"a": 1, "zz": 1}"#, "FOX-T0024", "/*"),
        // Inside records in arrays: the first item, then name order.
        (
            r#"{"a": "x", "b": "y", "c": [{"x": 1, "y": "z"}, {"y": 2}]}"#,
            "FOX-T0078",
            "/c/1/x",
        ),
        (
            r#"{"a": "x", "b": "y", "c": [{"x": "1"}]}"#,
            "FOX-T0077",
            "/c/0/x",
        ),
    ];
    for (data, code, pointer) in cases {
        let found = site_all(|manifest, temp| {
            manifest["records"] = records.clone();
            temp.write("page.json", *data);
        });
        let mismatch = found
            .iter()
            .find(|d| d.file.as_deref() == Some("page.json"))
            .unwrap_or_else(|| panic!("{data}: {found:?}"));
        assert_eq!(mismatch.code, *code, "{data}: {}", mismatch.message);
        assert!(
            mismatch.message.contains(&format!("at `{pointer}` (")),
            "{data}: expected `{pointer}`, got {}",
            mismatch.message
        );
    }
}

/// A directory inside a site has no manifest of its own: its templates are
/// checked through the manifest above it, exactly as a single `.fox` path
/// in it is, instead of being listed as unreferenced.
#[test]
fn a_site_subdirectory_is_checked_through_its_manifest() {
    let page = r#"Use::card = "card";
<!DOCTYPE html><html><head><title>x</title></head><body><fox:component name="card" props='{"text":"x"}'></fox:component></body></html>"#;
    let temp = single_site(
        json!({"page.fox": "page.fox", "card": "pages/card.fox"}),
        &[
            ("page.fox", page),
            (
                "pages/card.fox",
                "Fragment::flow;Input::text: string;<p>$nope</p>",
            ),
            ("pages/loose.fox", "<p>x</p>"),
        ],
    );
    let directory = check_project(temp.0.join("site/pages")).unwrap();
    let single = check_project(temp.0.join("site/pages/card.fox")).unwrap();
    assert_eq!(errors_in(&single), [("FOX-T0063", Some("card.fox"))]);
    assert_eq!(errors_in(&directory), errors_in(&single));
    assert!(directory.has_errors());
    // A template there the manifest does not name is still unreferenced.
    let unreferenced: Vec<_> = directory
        .diagnostics
        .iter()
        .filter(|d| d.code == "FOX-P0001")
        .map(|d| d.file.as_deref())
        .collect();
    assert_eq!(unreferenced, [Some("loose.fox")]);
    // Fixed, both forms pass.
    temp.write(
        "site/pages/card.fox",
        "Fragment::flow;Input::text: string;<p>$text</p>",
    );
    let directory = check_project(temp.0.join("site/pages")).unwrap();
    assert!(!directory.has_errors(), "{:?}", directory.diagnostics);
}

/// A site nested below the checked directory does not hide the templates
/// around it from the manifest above: `fox check site/pages` with
/// `site/pages/blog/fox.site.json` still checks `site/pages/card.fox`
/// through `site/fox.site.json`, as `fox check site/pages/card.fox` does.
#[test]
fn templates_beside_a_nested_site_are_checked_through_the_manifest_above() {
    let temp = single_site(
        json!({"page.fox": "page.fox", "card": "pages/card.fox"}),
        &[
            ("page.fox", PAGE),
            (
                "pages/card.fox",
                "Fragment::flow;Input::text: string;<p>$titel</p>",
            ),
        ],
    );
    clean_site(&temp, "site/pages/blog");
    let directory = check_project(temp.0.join("site/pages")).unwrap();
    let single = check_project(temp.0.join("site/pages/card.fox")).unwrap();
    assert_eq!(errors_in(&single), [("FOX-T0063", Some("card.fox"))]);
    assert_eq!(
        errors_in(&directory),
        errors_in(&single),
        "{:?}",
        directory.diagnostics
    );
    assert!(directory.has_errors());
}

/// The upward search for a directory stops at a repository root, the
/// checked directory included: an app repository with `views/*.fox` and no
/// manifest is not checked against an unrelated `fox.site.json` above it.
#[test]
fn the_upward_search_stops_at_the_checked_repository() {
    let temp = Temp::new();
    temp.write("fox.site.json", "{")
        .write("app/.git/HEAD", "")
        .write("app/views/card.fox", "<p>$nope</p>");
    let report = check_project(temp.0.join("app")).unwrap();
    let found: Vec<_> = report
        .diagnostics
        .iter()
        .map(|d| (d.code.as_str(), d.file.as_deref()))
        .collect();
    assert_eq!(found, [("FOX-P0001", Some("views/card.fox"))]);
    assert!(!report.has_errors());
    // Inside the repository, a subdirectory stops there too.
    let report = check_project(temp.0.join("app/views")).unwrap();
    assert!(!report.has_errors(), "{:?}", report.diagnostics);
}

/// A copy of the clean fixture site under `dir` in `temp`.
fn clean_site(temp: &Temp, dir: &str) {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/check/clean");
    for entry in fs::read_dir(fixture).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap().to_owned();
        temp.write(&format!("{dir}/{name}"), fs::read(&path).unwrap());
    }
}

/// A non-UTF-8 file name outside every site, not named like a `.fox` file
/// or a manifest, is only a warning, so an unrelated Latin-1 file name does
/// not fail a clean project. A non-UTF-8 directory name and an unreadable
/// directory are errors anywhere: a site under them was never checked, and
/// unchecked is never a pass.
#[cfg(unix)]
#[test]
fn unreadable_and_non_utf8_paths_fail_only_where_a_site_can_use_them() {
    use std::os::unix::{ffi::OsStrExt, fs::PermissionsExt};
    let latin1 = |name: &[u8]| std::ffi::OsStr::from_bytes(name).to_owned();
    let temp = Temp::new();
    clean_site(&temp, "site");
    temp.write("pgdata/base/x", "").write("site/locked/x", "");
    let outside = temp.0.join("assets");
    fs::create_dir_all(&outside).unwrap();
    if fs::write(outside.join(latin1(b"caf\xe9.png")), "").is_err() {
        return; // The file system refuses non-UTF-8 names.
    }
    let report = check_project(&temp.0).unwrap();
    let only_warnings = report
        .diagnostics
        .iter()
        .all(|d| d.severity == Severity::Warning);
    assert!(
        only_warnings && !report.has_errors(),
        "{:?}",
        report.diagnostics
    );
    assert!(report.diagnostics.iter().any(|d| d.code == "FOX-P0011"));

    // A non-UTF-8 directory outside the site, a non-UTF-8 file inside it
    // and a `.fox` name outside it are errors.
    fs::create_dir_all(temp.0.join(latin1(b"sit\xe9")).join("inner")).unwrap();
    fs::write(temp.0.join("site").join(latin1(b"caf\xe9.png")), "").unwrap();
    fs::write(outside.join(latin1(b"p\xe1gina.fox")), "").unwrap();
    let report = check_project(&temp.0).unwrap();
    let errors: Vec<_> = report
        .diagnostics
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .map(|d| (d.code.as_str(), d.file.clone().unwrap_or_default()))
        .collect();
    assert_eq!(
        errors,
        [
            ("FOX-P0008", "assets/p\u{fffd}gina.fox".to_owned()),
            ("FOX-P0008", "site/caf\u{fffd}.png".to_owned()),
            ("FOX-P0008", "sit\u{fffd}".to_owned()),
        ],
        "{:?}",
        report.diagnostics
    );
    fs::remove_dir_all(temp.0.join(latin1(b"sit\xe9"))).unwrap();

    // Locked directories outside and inside the site are both errors.
    let lock = |path: &str, mode| {
        fs::set_permissions(temp.0.join(path), fs::Permissions::from_mode(mode)).unwrap();
    };
    lock("pgdata", 0o000);
    lock("site/locked", 0o000);
    let readable = fs::read_dir(temp.0.join("pgdata")).is_ok();
    let report = check_project(&temp.0).unwrap();
    lock("pgdata", 0o755);
    lock("site/locked", 0o755);
    if readable {
        return; // Root reads mode-000 directories.
    }
    let unreadable: Vec<_> = report
        .diagnostics
        .iter()
        .filter(|d| d.code == "FOX-P0003")
        .map(|d| (d.severity, d.file.as_deref()))
        .collect();
    assert_eq!(
        unreadable,
        [
            (Severity::Error, Some("pgdata")),
            (Severity::Error, Some("site/locked")),
        ],
        "{:?}",
        report.diagnostics
    );
    assert!(report.has_errors());
    assert!(!report.diagnostics.iter().any(|d| d.code == "FOX-P0010"));
}

/// A shared template that imports a module pages supply in `modules` is
/// compiled with that page's modules, not reported as importing an unknown
/// module; an import nothing supplies is still an error.
#[test]
fn shared_templates_compile_with_modules_pages_supply() {
    let layout = r#"Use::hero = "hero.fox";
Fragment::flow;<section><fox:component name="hero" props='{"text":"x"}'></fox:component></section>"#;
    let supplied = site_all(|manifest, temp| {
        temp.write("layout.fox", layout).write("hero.fox", CHILD);
        manifest["templates"]["layout.fox"] = json!("layout.fox");
        manifest["pages"][0]["modules"] = json!({"hero.fox": "hero.fox"});
    });
    assert!(errors(supplied.clone()).is_empty(), "{supplied:?}");
    let missing = site_all(|manifest, temp| {
        temp.write("layout.fox", layout);
        manifest["templates"]["layout.fox"] = json!("layout.fox");
    });
    assert_eq!(
        codes(&errors(missing.clone())),
        [("FOX-T0035", Some("layout.fox"))],
        "{missing:?}"
    );
}

/// Records are registered without resolving references, so a later record
/// that names an earlier valid one reports nothing after an earlier bad
/// record: only the bad record's error.
#[test]
fn a_bad_record_reports_no_errors_for_valid_later_records() {
    let found = site_all(|manifest, _| {
        manifest["records"] = json!({
            "A": {"x": {"type": "string["}},
            "B": {"x": {"type": "string"}},
            "C": {"b": {"type": "B"}, "list": {"type": "B[]"}},
            "Page": {"title": {"type": "string"}}
        });
    });
    let found = errors(found);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].message.contains("record `A`"), "{found:?}");
}

/// Each bad route is its own error naming the route, and a collision names
/// both pages and the output they share, so equal messages are not merged.
#[test]
fn every_bad_route_is_reported_by_name() {
    let found = errors(site_all(|manifest, _| {
        let page = manifest["pages"][0].clone();
        let mut pages = vec![page.clone()];
        for route in ["/a?x", "/b#y", "/c", "/c/"] {
            let mut page = page.clone();
            page["route"] = json!(route);
            pages.push(page);
        }
        manifest["pages"] = json!(pages);
    }));
    let routes: Vec<_> = found
        .iter()
        .filter(|d| d.code == "FOX-K0007")
        .map(|d| d.message.as_str())
        .collect();
    assert_eq!(
        routes,
        [
            "invalid publication route (route `/a?x`)",
            "invalid publication route (route `/b#y`)"
        ],
        "{found:?}"
    );
    let collisions: Vec<_> = found.iter().filter(|d| d.code == "FOX-K0008").collect();
    assert_eq!(collisions.len(), 1, "{found:?}");
    assert_eq!(
        collisions[0].message,
        "publication route/output collision (page `/c/` publishes `c/index.html`, \
         which collides with `c/index.html` from page `/c`)"
    );
    assert_eq!(collisions[0].file.as_deref(), Some("fox.site.json"));
    assert_eq!(found.len(), 3, "{found:?}");
}
