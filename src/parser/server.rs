// author: Walter Linhares
// created: 2026-07-11
// modified: 2026-12-19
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

/// maximum accepted HTTP request body size in bytes (10 mib).
const MAX_PAYLOAD_SIZE: usize = 10 * 1024 * 1024;

/// configuration options controlling Competitive Companion HTTP listener behavior.
#[derive(Debug, Clone, Copy, Default)]
pub struct ListenOptions {
    /// TCP port bound on `127.0.0.1` for incoming requests.
    pub port: u16,
    /// force short URL-derived problem names regardless of configuration.
    pub short_override: bool,
    /// nest batched problems inside a sanitized contest group subdirectory.
    pub group_batch: bool,
    /// stop the HTTP server cleanly after an active batch finishes.
    pub exit_after_batch: bool,
}

/// categorized errors produced while reading, parsing, or scaffolding an incoming request.
enum RequestError {
    /// request body exceeded [`MAX_PAYLOAD_SIZE`].
    PayloadTooLarge(usize),
    /// any other i/o, JSON decoding, or scaffolding failure.
    BadRequest(anyhow::Error),
}

/// HTTP listener that receives Competitive Companion problem payloads.
pub struct ProblemListener;

impl ProblemListener {
    /// prints the listener banner and starts the Competitive Companion HTTP server.
    pub fn execute_listen(port: u16, short_override: bool, config: &Configuration) -> Result<()> {
        let options = ListenOptions {
            port,
            short_override,
            ..ListenOptions::default()
        };
        Self::listen_with(options, config)
    }

    /// prints the listener banner and starts the Competitive Companion HTTP server with `options`.
    pub fn listen_with(options: ListenOptions, config: &Configuration) -> Result<()> {
        Ui::section("Problem Parser Server");
        Self::start_with(options, config)
    }

    /// binds to `127.0.0.1:<port>` and processes incoming problem payloads in a loop.
    pub fn start(port: u16, use_short: bool, config: &Configuration) -> Result<()> {
        let options = ListenOptions {
            port,
            short_override: use_short,
            ..ListenOptions::default()
        };
        Self::start_inner(options, use_short, config)
    }

    /// binds to `127.0.0.1:<options.port>` and processes incoming payloads honoring `options`.
    pub fn start_with(options: ListenOptions, config: &Configuration) -> Result<()> {
        let use_short = options.short_override || config.scaffold.short_name;
        Self::start_inner(options, use_short, config)
    }

    /// runs the HTTP accept loop with resolved `use_short`, batch grouping, and auto-exit rules.
    fn start_inner(options: ListenOptions, use_short: bool, config: &Configuration) -> Result<()> {
        let address = format!("127.0.0.1:{}", options.port);
        let server = match Server::http(&address) {
            Ok(server) => server,
            Err(error) => {
                let error_message = format!(
                    "Failed to start HTTP listener on port {}: {}",
                    options.port, error
                );
                anyhow::bail!("{error_message}");
            }
        };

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
                Err(error) => {
                    Ui::warn(format!("Parser request error: {:#}", error));
                }
            }
        }
        Ok(())
    }

    /// sends the response and warns for failures other than expected client disconnects.
    fn send_response<R>(request: tiny_http::Request, response: Response<R>)
    where
        R: Read + Send + 'static,
    {
        match request.respond(response) {
            Ok(()) => {}
            Err(error) if Self::client_disconnected(error.kind()) => {}
            Err(error) => Ui::warn(format!("Failed to write HTTP response: {error}")),
        }
    }

    /// identifies response errors caused by a client that has already disconnected.
    fn client_disconnected(error_kind: std::io::ErrorKind) -> bool {
        matches!(
            error_kind,
            std::io::ErrorKind::BrokenPipe
                | std::io::ErrorKind::ConnectionAborted
                | std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::NotConnected
        )
    }

    /// validates an HTTP request, dispatches payload processing, writes the HTTP response, and
    /// returns `ok(true)` when `options.exit_after_batch` triggers listener shutdown.
    fn handle_request(
        mut request: tiny_http::Request,
        use_short: bool,
        options: ListenOptions,
        batch_counts: &mut HashMap<String, usize>,
        config: &Configuration,
    ) -> Result<bool> {
        if request.method() != &Method::Post {
            let method_name = format!("{:?}", request.method());

            let response = Response::from_string("Method Not Allowed").with_status_code(405);
            Self::send_response(request, response);

            anyhow::bail!("Unsupported HTTP method: {}", method_name);
        }

        let content_length = request.body_length().unwrap_or(0);
        if content_length > MAX_PAYLOAD_SIZE {
            let response = Response::from_string("Payload Too Large").with_status_code(413);
            Self::send_response(request, response);

            anyhow::bail!(
                "Payload size ({} bytes) exceeds safety limit",
                content_length
            );
        }

        match Self::read_payload(&mut request, use_short, options, batch_counts, config) {
            Ok(should_exit) => {
                let response = Response::from_string("OK").with_status_code(200);
                Self::send_response(request, response);
                Ok(should_exit)
            }
            Err(RequestError::PayloadTooLarge(size)) => {
                let response = Response::from_string("Payload Too Large").with_status_code(413);
                Self::send_response(request, response);

                anyhow::bail!("Payload size ({} bytes) exceeds safety limit", size);
            }
            Err(RequestError::BadRequest(error)) => {
                let body = format!("Bad Request: {:#}", error);
                let response = Response::from_string(body).with_status_code(400);
                Self::send_response(request, response);
                Err(error)
            }
        }
    }

    /// reads the bounded request body stream, deserializes JSON, and scaffolds the problem.
    fn read_payload(
        request: &mut tiny_http::Request,
        use_short: bool,
        options: ListenOptions,
        batch_counts: &mut HashMap<String, usize>,
        config: &Configuration,
    ) -> std::result::Result<bool, RequestError> {
        let mut body = Vec::new();
        let limit = (MAX_PAYLOAD_SIZE as u64) + 1;
        request
            .as_reader()
            .take(limit)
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

    /// resolves the problem workspace name and target directory, scaffolds the source file,
    /// saves sample tests, updates `batch_counts`, and reports whether the batch completed.
    fn process_problem(
        payload: ProblemPayload,
        use_short: bool,
        options: ListenOptions,
        batch_counts: &mut HashMap<String, usize>,
        config: &Configuration,
    ) -> Result<bool> {
        let (target_name, should_lowercase) = if use_short {
            match Self::short_name(&payload.url) {
                Some(short) => (short, false),
                None => (payload.name.clone(), true),
            }
        } else {
            (payload.name.clone(), true)
        };

        let sanitized_name = Self::sanitize_name(&target_name, should_lowercase);
        let batch_count = payload
            .batch
            .as_ref()
            .map(|batch| batch_counts.get(&batch.id).copied().unwrap_or(0) + 1);

        Ui::section("Problem Received");
        if let Some(ref batch) = payload.batch {
            let count = batch_count.unwrap_or(1);
            Ui::meta("batch", format!("[{}/{}]", count, batch.size));
        }
        if target_name != payload.name {
            Ui::meta("name", format!("{} ({})", target_name, payload.name));
        } else {
            Ui::meta("name", &payload.name);
        }
        Ui::meta("group", &payload.group);
        let limits = format!("{} ms / {} MB", payload.time_limit, payload.memory_limit);
        Ui::meta("limits", limits);

        let working_directory =
            std::env::current_dir().context("Failed to determine current directory")?;
        let base_dir = match (&payload.batch, options.group_batch) {
            (Some(_), true) if !payload.group.trim().is_empty() => {
                let group_slug = Self::sanitize_name(&payload.group, true);
                Scaffold::validate_name(&group_slug)?;
                working_directory.join(group_slug)
            }
            _ => working_directory,
        };

        Scaffold::parsed_dir(&base_dir, &sanitized_name, &payload, config)?;

        Tester::save_dir(&base_dir, &sanitized_name, &payload.tests)?;

        Ui::ok(format!("Saved {} test cases", payload.tests.len()));
        let test_command = format!("argo test {}", sanitized_name).cyan().bold();
        println!(
            "\n  {} Run {} to test against the cases.",
            "󰄘".green(),
            test_command
        );

        let batch_complete = match payload.batch {
            Some(batch) => {
                let count = batch_count.unwrap_or(1);
                batch_counts.insert(batch.id, count);
                options.exit_after_batch && batch.size > 0 && count >= batch.size
            }
            None => false,
        };

        Ok(batch_complete)
    }

    /// converts an arbitrary problem title into a safe workspace identifier.
    pub fn sanitize_name(name: &str, lowercase: bool) -> String {
        let mut result = String::with_capacity(name.len());
        let mut previous_underscore = false;

        for character in name.chars() {
            if character.is_ascii_alphanumeric() {
                result.push(character);
                previous_underscore = false;
            } else if !previous_underscore && !result.is_empty() {
                result.push('_');
                previous_underscore = true;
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

    /// extracts a compact contest/problem code from supported online judge URLs.
    pub fn short_name(url: &str) -> Option<String> {
        let clean_url = url.split(['?', '#']).next().unwrap_or(url);
        let lower_url = clean_url.to_lowercase();

        let split_url = clean_url.split('/');
        let filtered_parts = split_url.filter(|part| !part.is_empty());
        let segments: Vec<&str> = filtered_parts.collect();

        if lower_url.contains("codeforces.") {
            let contest_id = Self::segment_after(&segments, "contest", 1);
            let problem_id = Self::segment_after(&segments, "problem", 1);

            if let (Some(contest), Some(problem)) = (contest_id, problem_id) {
                let combined = format!("{}{}", contest, problem);
                return Some(combined.to_uppercase());
            }

            if segments.contains(&"problemset") {
                let problem_group = Self::segment_after(&segments, "problem", 1);
                let problem_letter = Self::segment_after(&segments, "problem", 2);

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
            if lower_url.contains(domain) {
                let target_part = Self::segment_after(&segments, keyword, 1);
                return target_part.map(|part| {
                    if uppercase {
                        part.to_uppercase()
                    } else {
                        part.to_lowercase()
                    }
                });
            }
        }

        None
    }

    /// returns the requested URL segment after a matching path component.
    fn segment_after<'a>(segments: &[&'a str], keyword: &str, offset: usize) -> Option<&'a str> {
        let segment_index = segments.iter().position(|&segment| segment == keyword)?;
        let target_index = segment_index.checked_add(offset)?;
        segments.get(target_index).copied()
    }
}

/// tests listener error classification.
#[cfg(test)]
mod tests {
    use super::ProblemListener;
    use std::io::ErrorKind;

    /// expected peer disconnect errors are classified as harmless response failures.
    #[test]
    fn disconnect_kinds() {
        assert!(ProblemListener::client_disconnected(ErrorKind::BrokenPipe));
        assert!(ProblemListener::client_disconnected(
            ErrorKind::ConnectionReset
        ));
        assert!(ProblemListener::client_disconnected(
            ErrorKind::ConnectionAborted
        ));
        assert!(ProblemListener::client_disconnected(
            ErrorKind::NotConnected
        ));
    }

    /// unrelated response errors remain reportable.
    #[test]
    fn unexpected_errors() {
        assert!(!ProblemListener::client_disconnected(
            ErrorKind::PermissionDenied
        ));
        assert!(!ProblemListener::client_disconnected(ErrorKind::Other));
    }
}
