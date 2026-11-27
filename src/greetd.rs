//! greetd client for `wayhoe --greeter`: length-prefixed JSON over $GREETD_SOCK.
use serde_json::{json, Value};
use std::{io::{Read, Write}, os::unix::net::UnixStream};

fn send(s: &mut UnixStream, v: &Value) -> Result<Value, String> {
    let body = v.to_string();
    s.write_all(&(body.len() as u32).to_ne_bytes()).map_err(|e| e.to_string())?;
    s.write_all(body.as_bytes()).map_err(|e| e.to_string())?;
    let mut len = [0u8; 4];
    s.read_exact(&mut len).map_err(|e| e.to_string())?;
    let mut buf = vec![0u8; u32::from_ne_bytes(len) as usize];
    s.read_exact(&mut buf).map_err(|e| e.to_string())?;
    serde_json::from_slice(&buf).map_err(|e| e.to_string())
}

/// Authenticates `user` and starts the Wayhoe session. Ok(true) = started,
/// Ok(false) = wrong password, Err = greetd problem.
pub fn login(user: &str, password: &str) -> Result<bool, String> {
    let path = std::env::var("GREETD_SOCK").map_err(|_| "GREETD_SOCK is not set (run under greetd)".to_string())?;
    let mut s = UnixStream::connect(path).map_err(|e| e.to_string())?;
    let mut reply = send(&mut s, &json!({"type": "create_session", "username": user}))?;
    loop {
        match reply["type"].as_str() {
            Some("auth_message") => {
                // secrets get the password; info/error messages just need an empty answer
                let response = match reply["auth_message_type"].as_str() {
                    Some("secret") | Some("visible") => json!(password),
                    _ => Value::Null,
                };
                reply = send(&mut s, &json!({"type": "post_auth_message_response", "response": response}))?;
            }
            Some("success") => break,
            _ => {
                let _ = send(&mut s, &json!({"type": "cancel_session"}));
                return if reply["error_type"] == "auth_error" { Ok(false) } else { Err(reply["description"].as_str().unwrap_or("greetd error").to_string()) };
            }
        }
    }
    let r = send(&mut s, &json!({"type": "start_session", "cmd": ["wayhoe-session"], "env": []}))?;
    if r["type"] == "success" { Ok(true) } else { Err(r["description"].as_str().unwrap_or("could not start session").to_string()) }
}
