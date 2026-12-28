use serde::{Deserialize, Serialize};
use std::fmt;

pub const SKY_TURBO_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const MAX_REQUEST_ID_LEN: usize = 64;
pub const MAX_TASK_CHARS: usize = 1000;
pub const MAX_PATH_LEN: usize = 240;
pub const MAX_WRITABLE_PATHS: usize = 64;
pub const MAX_CHECKS: usize = 16;
pub const MAX_FILE_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_TOTAL_SNAPSHOT_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_RETURN_ARTIFACT_BYTES: usize = 4096;
pub const DEFAULT_MAX_CONTEXT_BYTES: usize = 192_000;
pub const MAX_CONTEXT_BYTES_CEILING: usize = 512_000;
/// Total generated tokens for one delegation, across all turns.
pub const DEFAULT_MAX_OUTPUT_TOKENS: u64 = 24_000;
pub const MAX_OUTPUT_TOKENS_CEILING: u64 = 64_000;
pub const DEFAULT_MAX_TURNS: usize = 16;
pub const DEFAULT_CHECK_TIMEOUT_MS: u64 = 30_000;
pub const DEFAULT_COMPUTE_TIMEOUT_MS: u64 = 5_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkyError {
    InvalidContract(String),
    ScopeViolation {
        path: String,
        message: String,
    },
    Io(String),
    Json(String),
    Provider(String),
    BudgetExceeded(String),
    Store(String),
    NotFound(String),
    #[allow(dead_code)]
    Cancelled(String),
}

impl SkyError {
    pub fn code(&self) -> &'static str {
        match self {
            SkyError::InvalidContract(_) => "INVALID_CONTRACT",
            SkyError::ScopeViolation { .. } => "SCOPE_VIOLATION",
            SkyError::Io(_) => "IO_ERROR",
            SkyError::Json(_) => "JSON_ERROR",
            SkyError::Provider(_) => "PROVIDER_ERROR",
            SkyError::BudgetExceeded(_) => "BUDGET_EXCEEDED",
            SkyError::Store(_) => "STORE_ERROR",
            SkyError::NotFound(_) => "NOT_FOUND",
            SkyError::Cancelled(_) => "CANCELLED",
        }
    }
}

impl fmt::Display for SkyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SkyError::InvalidContract(m)
            | SkyError::Io(m)
            | SkyError::Json(m)
            | SkyError::Provider(m)
            | SkyError::BudgetExceeded(m)
            | SkyError::Store(m)
            | SkyError::NotFound(m) => write!(f, "{m}"),
            SkyError::ScopeViolation { path, message } => write!(f, "{path}: {message}"),
            SkyError::Cancelled(id) => write!(f, "run '{id}' was cancelled"),
        }
    }
}

impl std::error::Error for SkyError {}

pub type SkyResult<T> = Result<T, SkyError>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Contract {
    pub project: String,
    pub request_id: String,
    pub task: String,
    #[serde(default, alias = "read")]
    pub read_paths: Vec<String>,
    #[serde(default)]
    pub check_inputs: Vec<String>,
    #[serde(default, alias = "write")]
    pub write_paths: Vec<String>,
    #[serde(default, alias = "create")]
    pub create_paths: Vec<String>,
    #[serde(default)]
    pub checks: Vec<String>,
    #[serde(default)]
    pub return_file: Option<String>,
    #[serde(default = "default_max_turns")]
    pub max_turns: usize,
    #[serde(default = "default_max_context_bytes")]
    pub max_context_bytes: usize,
    #[serde(default = "default_max_output_tokens")]
    pub max_output_tokens: u64,
    #[serde(default = "default_check_timeout_ms")]
    pub check_timeout_ms: u64,
    #[serde(default = "default_true")]
    pub turbo_mode: bool,
    #[serde(default = "default_true")]
    pub enable_cache: bool,
    #[serde(default)]
    pub enable_sandbox: bool,
    #[serde(default)]
    pub auto_context: bool,
    #[serde(default)]
    pub scope_dir: Option<String>,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub auto_checks: bool,
    #[serde(default)]
    pub auto_apply: bool,
}

fn default_max_turns() -> usize {
    DEFAULT_MAX_TURNS
}
fn default_max_context_bytes() -> usize {
    DEFAULT_MAX_CONTEXT_BYTES
}
fn default_max_output_tokens() -> u64 {
    DEFAULT_MAX_OUTPUT_TOKENS
}
fn default_check_timeout_ms() -> u64 {
    DEFAULT_CHECK_TIMEOUT_MS
}
fn default_true() -> bool {
    true
}

impl Default for Contract {
    fn default() -> Self {
        Self {
            project: String::new(),
            request_id: String::new(),
            task: String::new(),
            read_paths: Vec::new(),
            check_inputs: Vec::new(),
            write_paths: Vec::new(),
            create_paths: Vec::new(),
            checks: Vec::new(),
            return_file: None,
            max_turns: DEFAULT_MAX_TURNS,
            max_context_bytes: DEFAULT_MAX_CONTEXT_BYTES,
            max_output_tokens: DEFAULT_MAX_OUTPUT_TOKENS,
            check_timeout_ms: DEFAULT_CHECK_TIMEOUT_MS,
            turbo_mode: true,
            enable_cache: true,
            enable_sandbox: false,
            auto_context: false,
            scope_dir: None,
            query: None,
            auto_checks: false,
            auto_apply: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub kind: String,
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    pub max_output_tokens: u64,
    pub reasoning_effort: String,
    #[serde(default)]
    pub chatgpt_base_dir: String,
    #[serde(default)]
    pub prompt_cache_key: String,
}

impl Default for ProviderConfig {
    fn default() -> Self {
        Self {
            kind: "openai".into(),
            base_url: "https://api.openai.com/v1".into(),
            model: "gpt-4.1-mini".into(),
            api_key: String::new(),
            max_output_tokens: DEFAULT_MAX_OUTPUT_TOKENS,
            reasoning_effort: String::new(),
            chatgpt_base_dir: String::new(),
            prompt_cache_key: "sky-turbo-v1".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckResult {
    pub id: String,
    pub command: String,
    pub exit_code: i64,
    pub passed: bool,
    pub timed_out: bool,
    pub elapsed_ms: u64,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedArtifact {
    pub path: String,
    pub bytes: usize,
    pub sha256: String,
    pub untrusted_content: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageSummary {
    /// Worker gateway attempts, including failed requests. Never add reasoning to output.
    #[serde(default)]
    pub attempts: u64,
    #[serde(default)]
    pub reasoning_tokens: u64,
    #[serde(default)]
    pub missing_reasoning: u64,
    #[serde(default)]
    pub incomplete_usage: u64,
    pub turns: u64,
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    pub output_tokens: u64,
    pub tool_calls: u64,
    pub cache_hit: bool,
    pub check_cache_hits: u64,
    pub estimated_cost_micros: u64,
}

impl UsageSummary {
    /// Standard frontier-model cost in micro-USD ($3/1M uncached in, $0.30/1M cached, $15/1M out).
    pub fn estimate_frontier_micros(&self) -> u64 {
        let cached = self.cached_input_tokens.min(self.input_tokens);
        let uncached = self.input_tokens - cached;
        let scaled = u128::from(uncached) * 30
            + u128::from(cached) * 3
            + u128::from(self.output_tokens) * 150;
        (scaled / 10).min(u128::from(u64::MAX)) as u64
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Receipt {
    pub request_id: String,
    pub project: String,
    pub state: String,
    pub candidate_dir: String,
    pub changed_files: Vec<String>,
    /// Content of each original input when the candidate was created.
    /// None is a create-only target that must remain absent until apply.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub baseline: std::collections::BTreeMap<String, Option<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub applied_files: Vec<String>,
    pub checks: Vec<CheckResult>,
    pub usage: UsageSummary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_artifact: Option<VerifiedArtifact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unified_diff: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apply_token: Option<String>,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    pub created_at_ns: u64,
    pub updated_at_ns: u64,
}
