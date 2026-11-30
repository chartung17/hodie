//! Signing in to Google, the way Google recommends for desktop apps:
//! Hodie opens Google's sign-in page in your browser, and Google sends the
//! result back to a temporary address on your own computer
//! (http://127.0.0.1:<port>) that Hodie listens on. PKCE (a one-time secret
//! made fresh for each sign-in) makes sure only Hodie can use the result.
//!
//! Hodie then keeps a "refresh token" (a long-lived key that lets it get
//! short-lived access without signing in again) in the operating system's
//! credential store: Windows Credential Manager, the macOS Keychain, or the
//! Linux Secret Service (GNOME Keyring, KWallet).

use super::sync::ApiError;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Full access to the user's calendars: needed to read and change events,
/// list calendars and create a new one.
pub const SCOPE: &str = "https://www.googleapis.com/auth/calendar";
const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const REVOKE_URL: &str = "https://oauth2.googleapis.com/revoke";
/// How long to wait for the user to finish signing in.
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// Hodie's Google Cloud OAuth client. These are built into the app from the
/// HODIE_GOOGLE_CLIENT_ID / HODIE_GOOGLE_CLIENT_SECRET environment variables
/// (a .env file for local builds, GitHub secrets for releases). Google treats
/// a desktop app's "secret" as public; PKCE is what protects the sign-in.
fn client_id() -> Option<&'static str> {
    option_env!("HODIE_GOOGLE_CLIENT_ID").filter(|id| !id.trim().is_empty())
}

fn client_secret() -> &'static str {
    option_env!("HODIE_GOOGLE_CLIENT_SECRET").unwrap_or("")
}

/// Whether this copy of Hodie was built with a Google client ID.
pub fn available() -> bool {
    client_id().is_some()
}

#[derive(Debug, Clone)]
pub struct Tokens {
    pub access_token: String,
    pub expires_in: Duration,
    pub refresh_token: Option<String>,
}

fn random_text(bytes: usize) -> Result<String, String> {
    let mut buf = vec![0u8; bytes];
    getrandom::fill(&mut buf).map_err(|e| format!("Couldn't make a random code: {e}"))?;
    Ok(URL_SAFE_NO_PAD.encode(buf))
}

/// The PKCE pair: a random "verifier" kept by Hodie, and its SHA-256
/// "challenge" sent to Google.
fn pkce_pair() -> Result<(String, String), String> {
    let verifier = random_text(32)?;
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    Ok((verifier, challenge))
}

/// Sign in. `open_browser` is called with the address of Google's sign-in
/// page; set `cancelled` to stop waiting.
pub fn sign_in(open_browser: impl FnOnce(&str) -> Result<(), String>, cancelled: &AtomicBool) -> Result<Tokens, String> {
    let client_id = client_id().ok_or("Google sign-in isn't set up in this copy of Hodie.")?;
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("Couldn't start sign-in: {e}"))?;
    let redirect_uri = format!("http://127.0.0.1:{}", listener.local_addr().map_err(|e| e.to_string())?.port());
    let (verifier, challenge) = pkce_pair()?;
    let state = random_text(16)?;

    let mut url = reqwest::Url::parse(AUTH_URL).map_err(|e| e.to_string())?;
    url.query_pairs_mut()
        .append_pair("client_id", client_id)
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("response_type", "code")
        .append_pair("scope", SCOPE)
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("state", &state)
        // Ask for a refresh token, so Hodie stays signed in.
        .append_pair("access_type", "offline")
        .append_pair("prompt", "consent");
    open_browser(url.as_str())?;

    let code = wait_for_code(&listener, &state, cancelled)?;
    exchange_code(&code, &verifier, &redirect_uri)
}

/// Wait for Google to send the browser back to our local address.
fn wait_for_code(listener: &TcpListener, state: &str, cancelled: &AtomicBool) -> Result<String, String> {
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let deadline = Instant::now() + SIGN_IN_TIMEOUT;
    loop {
        if cancelled.load(Ordering::Relaxed) {
            return Err("Sign-in was cancelled.".into());
        }
        if Instant::now() > deadline {
            return Err("Sign-in timed out. Please try again.".into());
        }
        match listener.accept() {
            Ok((stream, _)) => {
                if let Some(result) = handle_redirect(stream, state) {
                    return result;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(format!("Sign-in failed: {e}")),
        }
    }
}

/// Read one request to the local address. Returns `None` for requests that
/// aren't the sign-in result (e.g. the browser asking for a favicon).
fn handle_redirect(mut stream: TcpStream, expected_state: &str) -> Option<Result<String, String>> {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut buf = [0u8; 8192];
    let mut request = Vec::new();
    while !request.windows(4).any(|w| w == b"\r\n\r\n") && request.len() < buf.len() {
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => request.extend_from_slice(&buf[..n]),
        }
    }
    let text = String::from_utf8_lossy(&request);
    let path = text.lines().next()?.split_whitespace().nth(1)?.to_string();
    let url = reqwest::Url::parse(&format!("http://127.0.0.1{path}")).ok()?;
    let param = |name: &str| url.query_pairs().find(|(k, _)| k == name).map(|(_, v)| v.into_owned());

    let (code, error) = (param("code"), param("error"));
    if code.is_none() && error.is_none() {
        let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return None;
    }
    let result = if let Some(error) = error {
        Err(if error == "access_denied" { "Sign-in was cancelled.".to_string() } else { format!("Google said: {error}") })
    } else if param("state").as_deref() != Some(expected_state) {
        Err("The sign-in reply didn't match. Please try again.".to_string())
    } else {
        Ok(code.unwrap_or_default())
    };

    let (title, message) = match &result {
        Ok(_) => ("You can go back to Hodie", "Hodie is finishing signing in. You can close this tab."),
        Err(_) => ("Sign-in didn't finish", "You can close this tab and try again from Hodie."),
    };
    let page = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>{title}</title></head>\
         <body style=\"font-family: system-ui, sans-serif; text-align: center; padding-top: 15vh\">\
         <h1>{title}</h1><p>{message}</p></body></html>"
    );
    let _ = stream.write_all(
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}",
            page.len()
        )
        .as_bytes(),
    );
    Some(result)
}

fn read_tokens(response: reqwest::blocking::Response) -> Result<Tokens, ApiError> {
    let status = response.status();
    let body: serde_json::Value = response.json().map_err(|e| ApiError::Other(e.to_string()))?;
    if !status.is_success() {
        let error = body.get("error").and_then(|e| e.as_str()).unwrap_or("unknown error");
        // The refresh token was revoked or expired.
        if error == "invalid_grant" {
            return Err(ApiError::Unauthorized);
        }
        let detail = body.get("error_description").and_then(|e| e.as_str()).unwrap_or(error);
        return Err(ApiError::Other(format!("Google sign-in failed: {detail}")));
    }
    let access_token = body.get("access_token").and_then(|t| t.as_str()).ok_or(ApiError::Other("No access token".into()))?;
    Ok(Tokens {
        access_token: access_token.to_string(),
        expires_in: Duration::from_secs(body.get("expires_in").and_then(|t| t.as_u64()).unwrap_or(3600)),
        refresh_token: body.get("refresh_token").and_then(|t| t.as_str()).map(String::from),
    })
}

fn exchange_code(code: &str, verifier: &str, redirect_uri: &str) -> Result<Tokens, String> {
    let client_id = client_id().ok_or("Google sign-in isn't set up in this copy of Hodie.")?;
    let mut form = vec![
        ("client_id", client_id),
        ("code", code),
        ("code_verifier", verifier),
        ("grant_type", "authorization_code"),
        ("redirect_uri", redirect_uri),
    ];
    if !client_secret().is_empty() {
        form.push(("client_secret", client_secret()));
    }
    let response = reqwest::blocking::Client::new()
        .post(TOKEN_URL)
        .form(&form)
        .send()
        .map_err(|e| format!("Couldn't reach Google: {e}"))?;
    read_tokens(response).map_err(|e| e.describe())
}

/// Get a fresh access token using the refresh token.
pub fn refresh(http: &reqwest::blocking::Client, refresh_token: &str) -> Result<Tokens, ApiError> {
    let client_id = client_id().ok_or(ApiError::Other("Google sign-in isn't set up.".into()))?;
    let mut form = vec![("client_id", client_id), ("refresh_token", refresh_token), ("grant_type", "refresh_token")];
    if !client_secret().is_empty() {
        form.push(("client_secret", client_secret()));
    }
    let response = http
        .post(TOKEN_URL)
        .form(&form)
        .send()
        .map_err(|e| ApiError::Other(format!("Couldn't reach Google: {e}")))?;
    read_tokens(response)
}

/// Tell Google to cancel Hodie's access (on sign-out). Best effort.
pub fn revoke(token: &str) {
    let _ = reqwest::blocking::Client::new().post(REVOKE_URL).form(&[("token", token)]).send();
}

/// The refresh token, kept in the operating system's credential store.
pub mod keychain {
    const SERVICE: &str = "io.github.chartung17.hodie";
    const USER: &str = "google-refresh-token";

    fn entry() -> Result<keyring::Entry, String> {
        keyring::Entry::new(SERVICE, USER).map_err(|e| format!("Couldn't open the system's password store: {e}"))
    }

    pub fn save(token: &str) -> Result<(), String> {
        entry()?.set_password(token).map_err(|e| format!("Couldn't save the Google sign-in: {e}"))
    }

    pub fn load() -> Option<String> {
        entry().ok()?.get_password().ok()
    }

    pub fn delete() {
        if let Ok(e) = entry() {
            let _ = e.delete_credential();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_challenge_is_the_sha256_of_the_verifier() {
        let (verifier, challenge) = pkce_pair().unwrap();
        assert_eq!(verifier.len(), 43);
        assert_eq!(challenge, URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())));
        // RFC 7636's example.
        let known = URL_SAFE_NO_PAD.encode(Sha256::digest(b"dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"));
        assert_eq!(known, "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    }

    /// Simulate the browser coming back to the local address.
    fn redirect(path: &str, state: &str) -> Option<Result<String, String>> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let path = path.to_string();
        let browser = std::thread::spawn(move || {
            let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
            s.write_all(format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").as_bytes()).unwrap();
            let mut reply = String::new();
            let _ = s.read_to_string(&mut reply);
            reply
        });
        let (stream, _) = listener.accept().unwrap();
        let result = handle_redirect(stream, state);
        let reply = browser.join().unwrap();
        assert!(reply.starts_with("HTTP/1.1"));
        result
    }

    #[test]
    fn reads_the_code_from_googles_redirect() {
        assert_eq!(redirect("/?state=abc&code=4%2F0Axyz&scope=x", "abc"), Some(Ok("4/0Axyz".into())));
    }

    #[test]
    fn rejects_a_mismatched_state() {
        assert!(matches!(redirect("/?state=evil&code=x", "abc"), Some(Err(_))));
    }

    #[test]
    fn reports_a_cancelled_sign_in() {
        assert_eq!(redirect("/?error=access_denied&state=abc", "abc"), Some(Err("Sign-in was cancelled.".into())));
    }

    #[test]
    fn ignores_other_requests() {
        assert_eq!(redirect("/favicon.ico", "abc"), None);
    }
}
