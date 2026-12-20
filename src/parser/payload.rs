// author: Walter Linhares
// created: 2026-07-11
// modified: 2026-12-19
use serde::Deserialize;

/// a sample input and expected output pair from Competitive Companion.
#[derive(Deserialize, Debug, Clone)]
pub struct TestCase {
    /// standard input text for the test case.
    pub input: String,
    /// expected standard output text for the test case.
    pub output: String,
}

/// batch metadata for multi-problem Competitive Companion payloads.
#[derive(Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BatchInfo {
    /// identifier shared across problems parsed in the same batch.
    pub id: String,
    /// number of problems expected in the batch.
    pub size: usize,
}

/// JSON problem data received from Competitive Companion.
#[derive(Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct ProblemPayload {
    /// full problem title or identifier.
    pub name: String,
    /// contest or judge group name.
    pub group: String,
    /// canonical problem URL used for name extraction and metadata headers.
    pub url: String,
    /// execution time limit in milliseconds.
    pub time_limit: u64,
    /// memory limit in megabytes.
    pub memory_limit: u64,
    /// sample test cases included with the problem.
    pub tests: Vec<TestCase>,
    /// optional batch metadata for an entire contest.
    #[serde(default)]
    pub batch: Option<BatchInfo>,
}
