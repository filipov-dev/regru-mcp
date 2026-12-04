//! Фильтр ответа в стиле jq на базе jaq (в потоке или дочернем процессе `jq-worker`).

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use jaq_core::load::{self, Arena, File, Loader};
use jaq_core::native::{Fun, v};
use jaq_core::{Compiler, Ctx, Native, Vars, compile, data};
use jaq_json::Val;
use rmcp::model::JsonObject;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::error::ToolError;

pub const JQ_ARG: &str = "jq";
pub const MAX_FILTER_LEN: usize = 4096;
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);
pub const FILTER_INPUT_LIMIT: usize = 16 * 1024 * 1024;
const STACK_SIZE: usize = 256 * 1024 * 1024;
const MAX_ERROR_LEN: usize = 1000;
const EXCLUDED_FUNS: &[&str] = &["env", "debug_empty", "stderr_empty"];
const ARG_DESCRIPTION: &str = "Optional jq filter for the JSON response body, e.g. \
    `[.reglets[] | {id, name, status}]` (see server instructions).";

pub fn add_jq_argument(schema: &mut JsonObject) {
    if let Some(Value::Object(properties)) = schema.get_mut("properties") {
        properties.insert(
            JQ_ARG.to_owned(),
            json!({"type": "string", "description": ARG_DESCRIPTION}),
        );
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JqFilter(String);

impl JqFilter {
    pub fn parse(code: &str) -> Result<Self, ToolError> {
        let code = code.trim();
        if code.is_empty() {
            return Err(ToolError::new("argument `jq`: the filter is empty"));
        }
        if code.len() > MAX_FILTER_LEN {
            return Err(ToolError::new(format!(
                "argument `jq`: the filter is longer than {MAX_FILTER_LEN} bytes"
            )));
        }
        let owned = code.to_owned();
        on_big_stack(move || compile_filter(&owned).map(|_| ()))
            .and_then(|result| result)
            .map_err(|err| ToolError::new(format!("argument `jq`: {err}")))?;
        Ok(Self(code.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

pub fn take_jq(args: &mut JsonObject) -> Result<Option<JqFilter>, ToolError> {
    match args.remove(JQ_ARG) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(code)) => JqFilter::parse(&code).map(Some),
        Some(_) => Err(ToolError::new(
            "argument `jq` must be a string with a jq filter",
        )),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilterOutput {
    pub text: String,
    pub truncated: bool,
}

#[derive(Debug, Clone)]
pub struct JqRunner {
    worker: Option<WorkerCommand>,
    timeout: Duration,
}

#[derive(Debug, Clone)]
struct WorkerCommand {
    program: PathBuf,
    args: Vec<String>,
}

impl Default for JqRunner {
    fn default() -> Self {
        Self::in_process()
    }
}

impl JqRunner {
    pub fn in_process() -> Self {
        Self {
            worker: None,
            timeout: DEFAULT_TIMEOUT,
        }
    }

    pub fn subprocess(
        program: impl Into<PathBuf>,
        args: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        Self {
            worker: Some(WorkerCommand {
                program: program.into(),
                args: args.into_iter().map(Into::into).collect(),
            }),
            timeout: DEFAULT_TIMEOUT,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub async fn run(
        &self,
        filter: &JqFilter,
        input: Value,
        max_output_bytes: usize,
    ) -> Result<FilterOutput, String> {
        let request = WorkerRequest {
            filter: filter.as_str().to_owned(),
            input,
            max_output_bytes,
        };
        match &self.worker {
            Some(command) => run_subprocess(command, &request, self.timeout).await,
            None => run_in_thread(request, self.timeout).await,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct WorkerRequest {
    filter: String,
    input: Value,
    max_output_bytes: usize,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum WorkerResponse {
    Output(FilterOutput),
    Error(String),
}

pub fn run_worker(mut input: impl Read, mut output: impl Write) -> std::io::Result<()> {
    let mut buf = Vec::new();
    input.read_to_end(&mut buf)?;
    let response = match serde_json::from_slice::<WorkerRequest>(&buf) {
        Ok(request) => evaluate_on_big_stack(request),
        Err(err) => Err(format!("invalid filter request: {err}")),
    };
    let response = match response {
        Ok(out) => WorkerResponse::Output(out),
        Err(err) => WorkerResponse::Error(err),
    };
    serde_json::to_writer(&mut output, &response).map_err(std::io::Error::other)?;
    output.flush()
}

async fn run_in_thread(request: WorkerRequest, timeout: Duration) -> Result<FilterOutput, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("jq-filter".into())
        .stack_size(STACK_SIZE)
        .spawn(move || {
            let _ = tx.send(evaluate(request));
        })
        .map_err(|err| format!("cannot start the filter: {err}"))?;
    match tokio::time::timeout(timeout, rx).await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err("the filter crashed".into()),
        Err(_) => Err(timeout_message(timeout)),
    }
}

async fn run_subprocess(
    command: &WorkerCommand,
    request: &WorkerRequest,
    timeout: Duration,
) -> Result<FilterOutput, String> {
    let payload =
        serde_json::to_vec(request).map_err(|err| format!("cannot encode the input: {err}"))?;
    let mut cmd = tokio::process::Command::new(&command.program);
    cmd.args(&command.args)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    if let Some(root) = std::env::var_os("SystemRoot") {
        cmd.env("SystemRoot", root);
    }
    let mut child = cmd
        .spawn()
        .map_err(|err| format!("cannot start the filter process: {err}"))?;

    let cap = request
        .max_output_bytes
        .saturating_mul(6)
        .saturating_add(64 * 1024);
    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let exchange = async {
        let write = async {
            if let Some(mut stdin) = stdin {
                let _ = stdin.write_all(&payload).await;
                let _ = stdin.shutdown().await;
            }
        };
        let read = async {
            let mut out = Vec::new();
            if let Some(stdout) = stdout {
                let _ = stdout.take(cap as u64).read_to_end(&mut out).await;
            }
            out
        };
        let ((), out) = tokio::join!(write, read);
        let status = child.wait().await;
        (out, status)
    };
    let (out, status) = match tokio::time::timeout(timeout, exchange).await {
        Ok(result) => result,
        Err(_) => {
            let _ = child.start_kill();
            return Err(timeout_message(timeout));
        }
    };
    match serde_json::from_slice::<WorkerResponse>(&out) {
        Ok(WorkerResponse::Output(output)) => Ok(output),
        Ok(WorkerResponse::Error(err)) => Err(err),
        Err(_) => {
            let status = status.map_err(|err| format!("the filter process failed: {err}"))?;
            tracing::debug!(%status, "процесс jq-фильтра завершился без ответа");
            Err(
                "the filter process crashed (for example, because of unbounded recursion); \
                 simplify the filter"
                    .into(),
            )
        }
    }
}

fn timeout_message(timeout: Duration) -> String {
    format!(
        "the filter did not finish within {} s; simplify it",
        timeout.as_secs_f64()
    )
}

fn on_big_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    std::thread::Builder::new()
        .name("jq-filter".into())
        .stack_size(STACK_SIZE)
        .spawn(f)
        .map_err(|err| format!("cannot start the filter: {err}"))?
        .join()
        .map_err(|_| "the filter crashed".to_owned())
}

fn evaluate_on_big_stack(request: WorkerRequest) -> Result<FilterOutput, String> {
    on_big_stack(move || evaluate(request)).and_then(|result| result)
}

type Data = data::JustLut<Val>;

fn funs() -> impl Iterator<Item = Fun<Data>> {
    let silent: [Fun<Data>; 2] = [
        ("debug_empty", v(0), silent()),
        ("stderr_empty", v(0), silent()),
    ];
    jaq_core::funs()
        .chain(jaq_std::funs())
        .chain(jaq_json::funs())
        .filter(|(name, _, _)| !EXCLUDED_FUNS.contains(name))
        .chain(silent)
}

fn silent() -> Native<Data> {
    Native::new(|_| Box::new(std::iter::empty()))
}

fn compile_filter(code: &str) -> Result<jaq_core::Filter<Data>, String> {
    let defs = jaq_core::defs()
        .chain(jaq_std::defs())
        .chain(jaq_json::defs());
    let loader = Loader::new(defs);
    let arena = Arena::default();
    let modules = loader
        .load(&arena, File { code, path: () })
        .map_err(|errs| describe_load_errors(&errs))?;
    Compiler::default()
        .with_funs(funs())
        .compile(modules)
        .map_err(|errs| describe_compile_errors(&errs))
}

fn evaluate(request: WorkerRequest) -> Result<FilterOutput, String> {
    let filter = compile_filter(&request.filter)?;
    let input: Val = serde_json::from_value(request.input)
        .map_err(|err| format!("cannot convert the response: {err}"))?;
    let ctx = Ctx::<Data>::new(&filter.lut, Vars::new([]));
    let mut writer = OutputWriter::new(request.max_output_bytes);
    for item in filter.id.run((ctx, input)) {
        match item {
            Ok(value) => {
                if !writer.push(&value) {
                    break;
                }
            }
            Err(exn) => {
                return Err(match exn.get_err() {
                    Ok(err) => shorten(format!("runtime error: {err}")),
                    Err(exn) => match exn.get_halt() {
                        Ok(code) => format!("`halt` is not supported (exit code {code})"),
                        Err(_) => "internal filter error".to_owned(),
                    },
                });
            }
        }
    }
    Ok(writer.finish())
}

struct OutputWriter {
    max: usize,
    buf: Vec<u8>,
    count: usize,
    truncated: bool,
}

impl OutputWriter {
    fn new(max: usize) -> Self {
        Self {
            max,
            buf: Vec::new(),
            count: 0,
            truncated: false,
        }
    }

    fn push(&mut self, value: &Val) -> bool {
        if self.count > 0 {
            self.buf.push(b',');
        }
        self.buf.extend_from_slice(value.to_string().as_bytes());
        self.count += 1;
        if self.buf.len() + 2 > self.max {
            self.truncated = true;
            return false;
        }
        true
    }

    fn finish(self) -> FilterOutput {
        let mut text = if self.count == 1 && !self.truncated {
            String::from_utf8_lossy(&self.buf).into_owned()
        } else {
            let mut text = String::with_capacity(self.buf.len() + 2);
            text.push('[');
            text.push_str(&String::from_utf8_lossy(&self.buf));
            if !self.truncated {
                text.push(']');
            }
            text
        };
        let truncated = truncate_text(&mut text, self.max) || self.truncated;
        FilterOutput { text, truncated }
    }
}

pub fn truncate_text(text: &mut String, max: usize) -> bool {
    if text.len() <= max {
        return false;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    true
}

fn shorten(mut text: String) -> String {
    if truncate_text(&mut text, MAX_ERROR_LEN) {
        text.push('…');
    }
    text
}

fn near(rest: &str) -> String {
    let rest = rest.trim();
    if rest.is_empty() {
        return "at the end of the filter".to_owned();
    }
    let snippet: String = rest.chars().take(30).collect();
    format!("near `{snippet}`")
}

fn describe_load_errors(errs: &load::Errors<&str, ()>) -> String {
    let mut messages = Vec::new();
    for (_, err) in errs {
        match err {
            load::Error::Io(items) => {
                for (path, _) in items {
                    messages.push(format!(
                        "cannot load module `{path}`: modules are not supported"
                    ));
                }
            }
            load::Error::Lex(items) => {
                for (expect, rest) in items {
                    let what = match expect {
                        load::lex::Expect::Digit => "a digit",
                        load::lex::Expect::Ident => "an identifier",
                        load::lex::Expect::Delim("(") => "a closing parenthesis",
                        load::lex::Expect::Delim("[") => "a closing bracket",
                        load::lex::Expect::Delim("{") => "a closing brace",
                        load::lex::Expect::Delim("\"") => "a closing quote",
                        load::lex::Expect::Delim(_) => "a closing delimiter",
                        load::lex::Expect::Escape => "a string escape sequence",
                        load::lex::Expect::Unicode => "a 4-digit hexadecimal code point",
                        _ => "a valid token",
                    };
                    messages.push(format!("syntax error: expected {what} {}", near(rest)));
                }
            }
            load::Error::Parse(items) => {
                for (expect, rest) in items {
                    messages.push(format!(
                        "syntax error: expected {} {}",
                        expect.as_str(),
                        near(rest)
                    ));
                }
            }
        }
    }
    if messages.is_empty() {
        messages.push("invalid filter".to_owned());
    }
    shorten(messages.join("; "))
}

fn describe_compile_errors(errs: &compile::Errors<&str, ()>) -> String {
    let mut messages = Vec::new();
    for (_, items) in errs {
        for (name, undefined) in items {
            let detail = match undefined {
                compile::Undefined::Filter(arity) => format!("filter `{name}/{arity}`"),
                other => format!("{} `{name}`", other.as_str()),
            };
            messages.push(format!("undefined {detail}"));
        }
    }
    if messages.is_empty() {
        messages.push("cannot compile filter".to_owned());
    }
    shorten(messages.join("; "))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[tokio::test]
    async fn filter_runs_and_blocks_env() {
        assert!(JqFilter::parse("env").is_err());
        let filter = JqFilter::parse(".items[] | .name").unwrap();
        let out = JqRunner::in_process()
            .run(
                &filter,
                json!({"items": [{"name": "a"}, {"name": "b"}]}),
                1024,
            )
            .await
            .unwrap();
        assert_eq!(out.text, r#"["a","b"]"#);
        assert!(!out.truncated);
    }
}
