//! Resilient HTTP for provider calls.
//!
//! A transient DNS or connect failure (seen in the field: Windows
//! `os error 11001` resolving generativelanguage.googleapis.com
//! mid-job, after download and transcription had already succeeded)
//! must not kill a long Auto Clip job. Requests retry up to three
//! attempts with backoff. Transport failures retry, and so do the
//! transient HTTP statuses a busy provider answers with — 429 (rate
//! limited) and 500/502/503/504 (overloaded, seen in the field as
//! Gemini's 503 "high demand" at Find moments). Other statuses are
//! the server speaking plainly and are returned as-is.
//!
//! The agent resolves through the system resolver (ureq's
//! StdResolver, i.e. the OS) and honours `HTTPS_PROXY`/`HTTP_PROXY`
//! from the environment (`proxy-from-env`), so a machine whose
//! network only works through a proxy works here too.

use std::time::Duration;

/// Attempts per request, first try included.
pub const MAX_ATTEMPTS: u32 = 3;
/// Backoff before attempt 2 and 3 after a transport failure.
const BACKOFF: [Duration; 2] = [Duration::from_secs(2), Duration::from_secs(5)];
/// Backoff before attempt 2 and 3 after a busy-provider status:
/// "high demand" rarely clears in two seconds.
const STATUS_BACKOFF: [Duration; 2] = [Duration::from_secs(10), Duration::from_secs(30)];

/// An agent with the given overall timeout, system DNS and
/// proxy-from-environment.
pub fn agent(timeout: Duration) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout(timeout)
        // A dead route (Windows os error 10060) must fail in
        // seconds so the retry can run, not hang for the overall
        // timeout first.
        .timeout_connect(Duration::from_secs(15))
        .try_proxy_from_env(true)
        .build()
}

/// Whether a failed request is worth sending again: DNS, connect,
/// proxy-connect and I/O (which is where ureq surfaces read/write
/// timeouts) are transient network trouble, and 429/500/502/503/504
/// are a busy provider asking for a moment. Other HTTP statuses and
/// malformed URLs/proxies are not.
pub fn retryable(error: &ureq::Error) -> bool {
    match error {
        ureq::Error::Status(code, _) => retryable_status(*code),
        ureq::Error::Transport(transport) => retryable_kind(transport.kind()),
    }
}

/// The HTTP statuses worth another attempt after a pause.
pub fn retryable_status(code: u16) -> bool {
    matches!(code, 429 | 500 | 502 | 503 | 504)
}

/// The transport kinds worth another attempt. Connect timeouts
/// surface as `ConnectionFailed` (Windows os error 10060) or `Io`
/// depending on where the clock ran out; both retry.
pub fn retryable_kind(kind: ureq::ErrorKind) -> bool {
    matches!(
        kind,
        ureq::ErrorKind::Dns
            | ureq::ErrorKind::ConnectionFailed
            | ureq::ErrorKind::ProxyConnect
            | ureq::ErrorKind::Io
    )
}

/// Send a request, retrying transient transport failures with
/// backoff. `send` builds and sends the same request each attempt
/// (same URL, headers and body — the provider calls here are safe
/// to repeat). On final failure the error is the last attempt's,
/// wrapped by [`unreachable_message`] at the call site.
pub fn send_with_retry(
    mut send: impl FnMut() -> Result<ureq::Response, Box<ureq::Error>>,
) -> Result<ureq::Response, Box<ureq::Error>> {
    send_with_retry_sleeping(&mut send, std::thread::sleep)
}

fn send_with_retry_sleeping(
    send: &mut impl FnMut() -> Result<ureq::Response, Box<ureq::Error>>,
    mut sleep: impl FnMut(Duration),
) -> Result<ureq::Response, Box<ureq::Error>> {
    let mut attempt = 1;
    loop {
        match send() {
            Ok(response) => return Ok(response),
            Err(error) => {
                if attempt >= MAX_ATTEMPTS || !retryable(&error) {
                    return Err(error);
                }
                let backoff = if matches!(*error, ureq::Error::Status(..)) {
                    &STATUS_BACKOFF
                } else {
                    &BACKOFF
                };
                sleep(backoff[(attempt - 1) as usize]);
                attempt += 1;
            }
        }
    }
}

/// The user-facing message when a provider cannot be reached after
/// retries: plain Indonesian first, technical detail kept for the
/// technical log.
pub fn unreachable_message(label: &str, error: &ureq::Error) -> String {
    format!(
        "Tidak bisa menjangkau {label} — cek koneksi/DNS, lalu Render ulang. \
         (detail: {error})"
    )
}

/// Read a response body, mapping a status answer to the existing
/// "API returned HTTP …" shape and a transport failure to
/// [`unreachable_message`].
pub fn read_response(
    response: Result<ureq::Response, Box<ureq::Error>>,
    label: &str,
) -> Result<String, String> {
    let response = match response {
        Ok(response) => response,
        Err(error) if matches!(*error, ureq::Error::Status(..)) => {
            let ureq::Error::Status(code, response) = *error else {
                unreachable!()
            };
            if retryable_status(code) {
                // Retries already ran; say it plainly, never the
                // provider's raw JSON error body.
                return Err(format!(
                    "{label} lagi penuh (HTTP {code}) — tunggu sebentar, lalu Render ulang."
                ));
            }
            let detail = response.into_string().unwrap_or_default();
            let detail: String = detail.chars().take(300).collect();
            return Err(format!("{label} API returned HTTP {code}: {detail}"));
        }
        Err(error) => return Err(unreachable_message(label, &error)),
    };
    response
        .into_string()
        .map_err(|error| format!("Failed to read the {label} response: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// A real DNS transport error: ureq has no public Transport
    /// constructor, and `.invalid` never resolves (RFC 2606).
    fn dns_error() -> ureq::Error {
        ureq::get("https://clipcut.invalid.example/")
            .call()
            .unwrap_err()
    }

    #[test]
    fn dns_failure_is_retryable() {
        // .invalid never resolves (RFC 2606); no real network needed
        // beyond the resolver answering NXDOMAIN.
        let error = dns_error();
        // The exact kind depends on the resolver (Dns, or
        // ConnectionFailed/Io behind a wildcard answer); all are
        // the transient network trouble this retry exists for.
        assert!(retryable(&error), "kind: {:?}", error.kind());
    }

    #[test]
    fn transient_kinds_retry_and_the_rest_do_not() {
        for kind in [
            ureq::ErrorKind::Dns,
            ureq::ErrorKind::ConnectionFailed,
            ureq::ErrorKind::ProxyConnect,
            ureq::ErrorKind::Io,
        ] {
            assert!(retryable_kind(kind), "{kind:?}");
        }
        for kind in [
            ureq::ErrorKind::InvalidUrl,
            ureq::ErrorKind::UnknownScheme,
            ureq::ErrorKind::TooManyRedirects,
            ureq::ErrorKind::BadStatus,
            ureq::ErrorKind::InvalidProxyUrl,
            ureq::ErrorKind::ProxyUnauthorized,
            ureq::ErrorKind::HTTP,
        ] {
            assert!(!retryable_kind(kind), "{kind:?}");
        }
    }

    #[test]
    fn busy_statuses_retry_and_plain_refusals_do_not() {
        // 429/503 are a busy provider (Gemini "high demand"); a 400
        // is the request itself being refused, and repeating it
        // would only repeat the refusal.
        for code in [429, 500, 502, 503, 504] {
            let response = ureq::Response::new(code, "Busy", "slow").expect("response");
            assert!(retryable(&ureq::Error::Status(code, response)), "{code}");
        }
        for code in [400, 401, 403, 404] {
            let response = ureq::Response::new(code, "No", "nope").expect("response");
            assert!(!retryable(&ureq::Error::Status(code, response)), "{code}");
        }
    }

    #[test]
    fn busy_status_retries_with_the_long_backoff_then_reads_friendly() {
        let calls = Cell::new(0);
        let sleeps = std::cell::RefCell::new(Vec::new());
        let result = send_with_retry_sleeping(
            &mut || {
                calls.set(calls.get() + 1);
                let response = ureq::Response::new(
                    503,
                    "Service Unavailable",
                    "{\"error\":{\"message\":\"high demand\"}}",
                )
                .expect("response");
                Err(Box::new(ureq::Error::Status(503, response)))
            },
            |delay| sleeps.borrow_mut().push(delay),
        );
        assert_eq!(calls.get(), MAX_ATTEMPTS);
        assert_eq!(*sleeps.borrow(), STATUS_BACKOFF.to_vec());
        let message = read_response(result, "Gemini").expect_err("still busy");
        assert!(message.contains("lagi penuh"), "{message}");
        assert!(!message.contains("high demand"), "{message}");
        assert!(!message.contains('{'), "{message}");
    }

    #[test]
    fn retry_stops_after_max_attempts_with_backoff() {
        let calls = Cell::new(0);
        let sleeps = std::cell::RefCell::new(Vec::new());
        let result = send_with_retry_sleeping(
            &mut || {
                calls.set(calls.get() + 1);
                Err(Box::new(dns_error()))
            },
            |delay| sleeps.borrow_mut().push(delay),
        );
        assert!(result.is_err());
        assert_eq!(calls.get(), MAX_ATTEMPTS);
        assert_eq!(*sleeps.borrow(), BACKOFF.to_vec());
    }

    #[test]
    fn retry_succeeds_when_a_later_attempt_answers() {
        let calls = Cell::new(0);
        let result = send_with_retry_sleeping(
            &mut || {
                calls.set(calls.get() + 1);
                if calls.get() < 3 {
                    Err(Box::new(dns_error()))
                } else {
                    Ok(ureq::Response::new(200, "OK", "halo").expect("response"))
                }
            },
            |_| {},
        );
        assert_eq!(result.expect("ok").into_string().expect("body"), "halo");
        assert_eq!(calls.get(), 3);
    }

    #[test]
    fn unreachable_message_is_friendly_and_keeps_detail() {
        let error = dns_error();
        let message = unreachable_message("Gemini", &error);
        assert!(
            message.starts_with("Tidak bisa menjangkau Gemini"),
            "{message}"
        );
        assert!(message.contains("cek koneksi/DNS"), "{message}");
        assert!(message.contains("detail:"), "{message}");
    }
}
