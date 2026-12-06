use super::payload::ProblemPayload;
use crate::config::settings::Configuration;
use crate::core::scaffold::Scaffold;
use crate::core::tester::Tester;
use crate::utils::ui::Ui;
use anyhow::{Context, Result};
use colored::Colorize;
use std::collections::HashMap;
use std::io::Read;
use tiny_http::{Method, Response, Server};

/// Maximum accepted HTTP request body size in bytes (10 MiB).
const MAX_PAYLOAD_SIZE: usize = 10 * 1024 * 1024;

/// Configuration options controlling Competitive Companion HTTP listener behavior.
#[derive(Debug, Clone, Copy, Default)]
pub struct ListenOptions {
    /// TCP port bound on `127.0.0.1` for incoming requests.
    pub port: u16,
    /// Force short URL-derived problem names regardless of configuration.
    pub short_override: bool,
    /// Nest batched problems inside a sanitized contest group subdirectory.
    pub group_batch: bool,
    /// Stop the HTTP server cleanly after an active batch finishes.
    pub exit_after_batch: bool,
}

/// Categorized errors produced while reading, parsing, or scaffolding an incoming request.
enum RequestError {
    /// Request body exceeded [`MAX_PAYLOAD_SIZE`].
    PayloadTooLarge(usize),
    /// Any other I/O, JSON decoding, or scaffolding failure.
    BadRequest(anyhow::Error),
}

/// HTTP listener that receives Competitive Companion problem payloads.
pub struct ProblemListener;

impl ProblemListener {
    /// Prints the listener banner and starts the Competitive Companion HTTP server.
    pub fn execute_listen(port: u16, short_override: bool, config: &Configuration) -> Result<()> {
        let options = ListenOptions {
            port,
            short_override,
            ..ListenOptions::default()
        };
        Self::execute_listen_with_options(options, config)
    }

    /// Prints the listener banner and starts the Competitive Companion HTTP server with `options`.
    pub fn execute_listen_with_options(
        options: ListenOptions,
        config: &Configuration,
    ) -> Result<()> {
        Ui::section("Problem Parser Server");
        Self::start_with_options(options, config)
    }

    /// Binds to `127.0.0.1:<port>` and processes incoming problem payloads in a loop.
    pub fn start(port: u16, use_short: bool, config: &Configuration) -> Result<()> {
        let options = ListenOptions {
            port,
            short_override: use_short,
            ..ListenOptions::default()
        };
        Self::start_inner(options, use_short, config)
    }

    /// Binds to `127.0.0.1:<options.port>` and processes incoming payloads honoring `options`.
    pub fn start_with_options(options: ListenOptions, config: &Configuration) -> Result<()> {
        let use_short = options.short_override || config.scaffold.short_name;
        Self::start_inner(options, use_short, config)
    }

    /// Runs the HTTP accept loop with resolved `use_short`, batch grouping, and auto-exit rules.
    fn start_inner(options: ListenOptions, use_short: bool, config: &Configuration) -> Result<()> {
        let server = Server::http(format!("127.0.0.1:{}", options.port)).map_err(|e| {
            anyhow::anyhow!(
                "Failed to start HTTP listener on port {}: {}",
                options.port,
                e
            )
        })?;

        Ui::info(format!(
            "Listening for Competitive Companion on port {}...",
            options.port
        ));
        Ui::info("Click the green plus icon in your browser to send a problem.");

        let mut batch_counts: HashMap<String, usize> = HashMap::new();
        for request in server.incoming_requests() {
            match Self::handle_request(request, use_short, options, &mut batch_counts, config) {
                Ok(true) => {
                    Ui::ok("Batch complete; stopping listener");
                    break;
                }
                Ok(false) => {}
                Err(e) => {
                    Ui::warn(format!("Parser request error: {:#}", e));
                }
            }
        }
        Ok(())
    }

    /// Validates an HTTP request, dispatches payload processing, writes the HTTP response, and
    /// returns `Ok(true)` when `options.exit_after_batch` triggers listener shutdown.
    fn handle_request(
        mut request: tiny_http::Request,
        use_short: bool,
        options: ListenOptions,
        batch_counts: &mut HashMap<String, usize>,
        config: &Configuration,
    ) -> Result<bool> {
        if request.method() != &Method::Post {
            let method_str = format!("{:?}", request.method());

            let response = Response::from_string("Method Not Allowed").with_status_code(405);
            let _ = request.respond(response);

            anyhow::bail!("Unsupported HTTP method: {}", method_str);
        }

        let content_length = request.body_length().unwrap_or(0);
        if content_length > MAX_PAYLOAD_SIZE {
            let response = Response::from_string("Payload Too Large").with_status_code(413);
            let _ = request.respond(response);

            anyhow::bail!(
                "Payload size ({} bytes) exceeds safety limit",
                content_length
            );
        }

        match Self::parse_and_process(&mut request, use_short, options, batch_counts, config) {
            Ok(should_exit) => {
                let response = Response::from_string("OK").with_status_code(200);
                let _ = request.respond(response);
                Ok(should_exit)
            }
            Err(RequestError::PayloadTooLarge(size)) => {
                let response = Response::from_string("Payload Too Large").with_status_code(413);
                let _ = request.respond(response);

                anyhow::bail!("Payload size ({} bytes) exceeds safety limit", size);
            }
            Err(RequestError::BadRequest(e)) => {
                let response =
                    Response::from_string(format!("Bad Request: {:#}", e)).with_status_code(400);
                let _ = request.respond(response);
                Err(e)
            }
        }
    }

    /// Reads the bounded request body stream, deserializes JSON, and scaffolds the problem.
    fn parse_and_process(
        request: &mut tiny_http::Request,
        use_short: bool,
        options: ListenOptions,
        batch_counts: &mut HashMap<String, usize>,
        config: &Configuration,
    ) -> std::result::Result<bool, RequestError> {
        let mut body = Vec::new();
        request
            .as_reader()
            .take((MAX_PAYLOAD_SIZE as u64) + 1)
            .read_to_end(&mut body)
            .context("Failed to read HTTP request body stream")
            .map_err(RequestError::BadRequest)?;

        if body.len() > MAX_PAYLOAD_SIZE {
            return Err(RequestError::PayloadTooLarge(body.len()));
        }

        let payload: ProblemPayload = serde_json::from_slice(&body)
            .context("Failed to deserialize JSON body into ProblemPayload")
            .map_err(RequestError::BadRequest)?;

        Self::process_problem(payload, use_short, options, batch_counts, config)
            .map_err(RequestError::BadRequest)
    }

    /// Resolves the problem workspace name and target directory, scaffolds the source file,
    /// saves sample tests, updates `batch_counts`, and reports whether the batch completed.
    fn process_problem(
        payload: ProblemPayload,
        use_short: bool,
        options: ListenOptions,
        batch_counts: &mut HashMap<String, usize>,
        config: &Configuration,
    ) -> Result<bool> {
        let (target_name, should_lowercase) = if use_short {
            match Self::generate_short_name(&payload.url) {
                Some(short) => (short, false),
                None => (payload.name.clone(), true),
            }
        } else {
            (payload.name.clone(), true)
        };

        let sanitized_name = Self::sanitize_name(&target_name, should_lowercase);
        let next_batch_count = payload
            .batch
            .as_ref()
            .map(|batch| batch_counts.get(&batch.id).copied().unwrap_or(0) + 1);

        Ui::section("Problem Received");
        if let Some(ref batch) = payload.batch {
            let count = next_batch_count.unwrap_or(1);
            Ui::meta("batch", format!("[{}/{}]", count, batch.size));
        }
        if target_name != payload.name {
            Ui::meta("name", format!("{} ({})", target_name, payload.name));
        } else {
            Ui::meta("name", &payload.name);
        }
        Ui::meta("group", &payload.group);
        Ui::meta(
            "limits",
            format!("{} ms / {} MB", payload.time_limit, payload.memory_limit),
        );

        let cwd = std::env::current_dir().context("Failed to determine current directory")?;
        let base_dir = match (&payload.batch, options.group_batch) {
            (Some(_), true) if !payload.group.trim().is_empty() => {
                let group_slug = Self::sanitize_name(&payload.group, true);
                Scaffold::validate_name(&group_slug)?;
                cwd.join(group_slug)
            }
            _ => cwd,
        };

        let _created = Scaffold::from_parsed_in_dir(&base_dir, &sanitized_name, &payload, config)?;

        Tester::save_tests_in_dir(&base_dir, &sanitized_name, &payload.tests)?;

        Ui::ok(format!("Saved {} test cases", payload.tests.len()));
        println!(
            "\n  {} Run {} to test against the cases.",
            "󰄘".green(),
            format!("argo test {}", sanitized_name).cyan().bold()
        );

        let batch_complete = match payload.batch {
            Some(batch) => {
                let count = next_batch_count.unwrap_or(1);
                batch_counts.insert(batch.id, count);
                options.exit_after_batch && batch.size > 0 && count >= batch.size
            }
            None => false,
        };

        Ok(batch_complete)
    }

    /// Converts an arbitrary problem title into a safe workspace identifier.
    pub fn sanitize_name(name: &str, lowercase: bool) -> String {
        let mut result = String::with_capacity(name.len());
        let mut prev_underscore = false;

        for ch in name.chars() {
            if ch.is_ascii_alphanumeric() {
                result.push(ch);
                prev_underscore = false;
            } else if !prev_underscore && !result.is_empty() {
                result.push('_');
                prev_underscore = true;
            }
        }

        while result.ends_with('_') {
            result.pop();
        }

        if result.is_empty() {
            return "problem".to_string();
        }

        if lowercase {
            result.to_lowercase()
        } else {
            result
        }
    }

    /// Extracts a compact contest/problem code from supported online judge URLs.
    pub fn generate_short_name(url: &str) -> Option<String> {
        let url_without_query = url.split(['?', '#']).next().unwrap_or(url);
        let url_lower = url_without_query.to_lowercase();

        let split_url = url_without_query.split('/');
        let filtered_parts = split_url.filter(|s| !s.is_empty());
        let parts: Vec<&str> = filtered_parts.collect();

        let get_after = |keyword: &str, offset: usize| {
            let position = parts.iter().position(|&p| p == keyword);
            position.and_then(|i| parts.get(i + offset).copied())
        };

        if url_lower.contains("codeforces.") {
            let contest_id = get_after("contest", 1);
            let problem_id = get_after("problem", 1);

            if let (Some(contest), Some(problem)) = (contest_id, problem_id) {
                let combined = format!("{}{}", contest, problem);
                return Some(combined.to_uppercase());
            }

            if parts.contains(&"problemset") {
                let problem_group = get_after("problem", 1);
                let problem_letter = get_after("problem", 2);

                if let (Some(group), Some(letter)) = (problem_group, problem_letter) {
                    let combined = format!("{}{}", group, letter);
                    return Some(combined.to_uppercase());
                }
            }
        }

        let domain_rules = [
            ("atcoder.jp", "tasks", false),
            ("cses.fi", "task", false),
            ("kattis.com", "problems", false),
            ("codechef.com", "problems", true),
            ("spoj.com", "problems", true),
            ("luogu.com.cn", "problem", true),
            ("qoj.ac", "problem", false),
            ("dmoj.ca", "problem", false),
        ];

        for (domain, keyword, uppercase) in domain_rules {
            if url_lower.contains(domain) {
                let target_part = get_after(keyword, 1);
                return target_part.map(|s| {
                    if uppercase {
                        s.to_uppercase()
                    } else {
                        s.to_lowercase()
                    }
                });
            }
        }

        None
    }
}
