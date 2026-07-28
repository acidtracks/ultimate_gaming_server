//! Minimal loopback HTTP client for talking to the GameStream service (the `ugs-frontend`
//! binary, built by `ugs-protocol`) -- specifically its `/admin-api/pending-pairings` and
//! `/submit-pin` endpoints, so this admin UI can let an admin type in a Moonlight PIN without
//! needing to separately visit the GameStream port's own `/pin` page.
//!
//! Hand-rolled rather than pulling in a full HTTP client crate: both calls are a single
//! trusted, plain-HTTP, same-host request/response with no redirects, auth, or streaming body
//! to worry about.

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

async fn request(port: u16, request: &str) -> Result<(u16, String), String> {
	let mut stream = TcpStream::connect(("127.0.0.1", port))
		.await
		.map_err(|e| format!("Failed to connect to GameStream service on port {port}: {e}"))?;
	stream
		.write_all(request.as_bytes())
		.await
		.map_err(|e| format!("Failed to send request: {e}"))?;
	// Deliberately no write-half shutdown here: half-closing confuses the server's HTTP/1
	// parser into treating it as a dropped connection mid-request. `Connection: close` above
	// is what makes the server close its end once it's written the response, which is what
	// unblocks the read below.
	let mut response = String::new();
	stream
		.read_to_string(&mut response)
		.await
		.map_err(|e| format!("Failed to read response: {e}"))?;

	let mut lines = response.splitn(2, "\r\n");
	let status_line = lines.next().unwrap_or_default();
	let status: u16 = status_line
		.split_whitespace()
		.nth(1)
		.and_then(|s| s.parse().ok())
		.ok_or_else(|| format!("Malformed HTTP response: {status_line}"))?;

	let body = response
		.split_once("\r\n\r\n")
		.map(|(_, body)| body.to_string())
		.unwrap_or_default();

	Ok((status, body))
}

/// Fetch the unique ids currently mid-pairing (waiting for a PIN).
pub async fn pending_pairings(webserver_port: u16) -> Result<Vec<String>, String> {
	let http_request = "GET /admin-api/pending-pairings HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n";
	let (status, body) = request(webserver_port, http_request).await?;
	if status != 200 {
		return Err(format!("GameStream service returned HTTP {status} for pending-pairings"));
	}

	#[derive(serde::Deserialize)]
	struct PendingPairings {
		pending: Vec<String>,
	}
	let parsed: PendingPairings =
		serde_json::from_str(&body).map_err(|e| format!("Failed to parse pending-pairings response: {e}"))?;
	Ok(parsed.pending)
}

/// Submit a PIN for a client that's mid-pairing (the "type the PIN Moonlight showed you" step).
pub async fn submit_pin(webserver_port: u16, unique_id: &str, pin: &str) -> Result<(), String> {
	let form_body = format!(
		"uniqueid={}&pin={}",
		urlencoding_encode(unique_id),
		urlencoding_encode(pin)
	);
	let http_request = format!(
		"POST /submit-pin HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
		form_body.len(),
		form_body
	);
	let (status, body) = request(webserver_port, &http_request).await?;
	if status != 200 {
		return Err(format!("PIN rejected (HTTP {status}): {body}"));
	}
	Ok(())
}

/// Percent-encode a value for use in a `application/x-www-form-urlencoded` body. Unique ids are
/// hex digits and PINs are decimal digits in practice, but encode properly regardless of what a
/// client actually sends.
fn urlencoding_encode(value: &str) -> String {
	let mut encoded = String::with_capacity(value.len());
	for byte in value.bytes() {
		match byte {
			b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => encoded.push(byte as char),
			_ => encoded.push_str(&format!("%{byte:02X}")),
		}
	}
	encoded
}
