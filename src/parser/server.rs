use super::payload::ProblemPayload;
use crate::config::settings::Configuration;
use crate::core::scaffold::Scaffold;
use crate::utils::ui::Ui;
use anyhow::{Context, Result};
use colored::Colorize;
use std::io::Read;
use tiny_http::{Method, Response, Server};

/// Maximum accepted HTTP request body size in bytes (10 MiB).
const MAX_PAYLOAD_SIZE: usize = 10 * 1024 * 1024;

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
        Ui::section("Problem Parser Server");
        let use_short = short_override || config.scaffold.short_name;
        Self::start(port, use_short, config)
    }

    /// Binds to `127.0.0.1:<port>` and processes incoming problem payloads in a loop.
    pub fn start(port: u16, use_short: bool, config: &Configuration) -> Result<()> {
        let server = Server::http(format!("127.0.0.1:{}", port)).map_err(|e| {
            anyhow::anyhow!("Failed to start HTTP listener on port {}: {}", port, e)
        })?;

        Ui::info(format!(
            "Listening for Competitive Companion on port {}...",
            port
        ));
        Ui::info("Click the green plus icon in your browser to send a problem.");

        for request in server.incoming_requests() {
            if let Err(e) = Self::handle_request(request, use_short, config) {
                Ui::warn(format!("Parser request error: {:#}", e));
            }
        }
        Ok(())
    }

    /// Validates an HTTP request, dispatches payload processing, and writes the HTTP response.
    fn handle_request(
        mut request: tiny_http::Request,
        use_short: bool,
        config: &Configuration,
    ) -> Result<()> {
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

        match Self::parse_and_process(&mut request, use_short, config) {
            Ok(()) => {
                let response = Response::from_string("OK").with_status_code(200);
                let _ = request.respond(response);
                Ok(())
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
        config: &Configuration,
    ) -> std::result::Result<(), RequestError> {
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

        Self::process_problem(payload, use_short, config).map_err(RequestError::BadRequest)
    }

    /// Resolves the problem workspace name, scaffolds the source file, and saves sample tests.
    fn process_problem(
        payload: ProblemPayload,
        use_short: bool,
        config: &Configuration,
    ) -> Result<()> {
        let (target_name, should_lowercase) = if use_short {
            match Self::generate_short_name(&payload.url) {
                Some(short) => (short, false),
                None => (payload.name.clone(), true),
            }
        } else {
            (payload.name.clone(), true)
        };

        let sanitized_name = Self::sanitize_name(&target_name, should_lowercase);

        Ui::section("Problem Received");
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

        let _created = Scaffold::from_parsed(&sanitized_name, &payload, config)?;

        crate::core::tester::Tester::save_tests(&sanitized_name, &payload.tests)?;

        Ui::ok(format!("Saved {} test cases", payload.tests.len()));
        println!(
            "\n  {} Run {} to test against the cases.",
            "󰄘".green(),
            format!("argo test {}", sanitized_name).cyan().bold()
        );

        Ok(())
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
        let url_lower = url.to_lowercase();

        let split_url = url.split('/');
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

        let simple_domains = [
            ("atcoder.jp", "tasks"),
            ("cses.fi", "task"),
            ("kattis.com", "problems"),
        ];

        for (domain, keyword) in simple_domains {
            if url_lower.contains(domain) {
                let target_part = get_after(keyword, 1);
                return target_part.map(|s| s.to_lowercase());
            }
        }

        None
    }
}
