use serde::Deserialize;

/// A single sample input/output pair received from Competitive Companion.
#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct TestCase {
    /// Standard input text for the test case.
    pub input: String,
    /// Expected standard output text for the test case.
    pub output: String,
}

/// Competitive Companion JSON problem payload.
#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct ProblemPayload {
    /// Full problem title or identifier.
    pub name: String,
    /// Contest or judge group name.
    pub group: String,
    /// Canonical problem URL used for short-name extraction and metadata headers.
    pub url: String,
    /// Execution time limit in milliseconds.
    pub time_limit: u64,
    /// Memory limit in megabytes.
    pub memory_limit: u64,
    /// Sample test cases included with the problem.
    pub tests: Vec<TestCase>,
}
