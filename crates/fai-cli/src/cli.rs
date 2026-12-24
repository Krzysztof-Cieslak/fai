//! Native requests produced by `CliActions` in the installed Fai compiler.

use camino::Utf8PathBuf;
use fai_driver::{OutputFormat, ProjectOptions, QueryRequest};
use serde::Deserialize;

#[derive(Deserialize)]
pub(crate) enum Action {
    Display(String),
    Usage(String),
    Workspace { message: String, format: OutputFormat, color: bool },
    Execute(Box<Cli>),
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
pub(crate) enum Delivery {
    Standalone,
    Local,
    Daemon,
}

#[derive(Deserialize)]
pub(crate) struct Cli {
    pub global: GlobalArgs,
    pub command: Command,
}

#[derive(Deserialize)]
pub(crate) struct GlobalArgs {
    pub root: Utf8PathBuf,
    pub package: Option<String>,
    pub targets: Vec<String>,
    pub options: ProjectOptions,
    pub select_compiler: bool,
    pub message_format: OutputFormat,
    pub color: bool,
    pub verbose: u8,
    pub quiet: bool,
    pub delivery: Delivery,
    pub protocol_log: Option<Utf8PathBuf>,
}

#[derive(Deserialize)]
pub(crate) enum Command {
    Toolchain(ToolchainCommand),
    Publish(PublishArgs),
    Init { path: Utf8PathBuf, name: Option<String>, library: bool },
    Add(AddArgs),
    Remove { alias: String, dev: bool },
    Resolve,
    Fetch,
    Vendor { directory: Option<String> },
    Update { packages: Vec<String> },
    Deps { why: Option<String> },
    BuildInfo,
    Build(BuildArgs),
    Run(RunArgs),
    DaemonServe,
    Check { path: Option<Utf8PathBuf>, examples: bool },
    Test(TestArgs),
    Fmt { path: Option<Utf8PathBuf>, check: bool },
    Lsp,
    Query(QueryRequest),
    Daemon(DaemonCommand),
}

#[derive(Deserialize)]
pub(crate) enum ToolchainCommand {
    List,
    Register { executable: Utf8PathBuf },
}

#[derive(Deserialize)]
pub(crate) struct PublishArgs {
    pub intents: Vec<String>,
    pub plan: bool,
    pub resume: bool,
    pub remote: Option<String>,
    pub branch: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct AddArgs {
    pub source: Option<String>,
    pub path: Option<Utf8PathBuf>,
    pub subdir: Option<String>,
    pub version: Option<String>,
    pub branch: Option<String>,
    pub rev: Option<String>,
    pub alias: Option<String>,
    pub dev: bool,
}

#[derive(Deserialize)]
pub(crate) struct BuildArgs {
    pub path: Utf8PathBuf,
    pub bin: Option<String>,
    pub out: Option<Utf8PathBuf>,
    pub release: bool,
}

#[derive(Deserialize)]
pub(crate) struct RunArgs {
    pub path: Utf8PathBuf,
    pub bin: Option<String>,
    pub args: Vec<String>,
}

#[derive(Deserialize)]
pub(crate) struct TestArgs {
    pub list: bool,
    pub deny_focused: bool,
    pub junit: Option<Utf8PathBuf>,
    pub path: Option<Utf8PathBuf>,
    pub r#match: Option<String>,
    pub seed: Option<i64>,
    pub count: Option<i64>,
    pub max_size: Option<i64>,
}

#[derive(Deserialize)]
pub(crate) enum DaemonCommand {
    Status,
    Start,
    Stop,
    Restart,
    Tap,
}
