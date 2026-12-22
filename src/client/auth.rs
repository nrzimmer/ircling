//! Logging in to an account, by SASL or with the Q bot of QuakeNet.

use std::fmt;

use aws_lc_rs::{digest, hmac};
use base64::prelude::{Engine, BASE64_STANDARD};
use serde::{Deserialize, Serialize};

use crate::client::state::ServerFeatures;
use crate::client::Source;

/// With the server in the address, the network only delivers to the real bot.
pub const Q_ADDRESS: &str = "Q@CServe.quakenet.org";
const Q_ALGORITHM: &str = "HMAC-SHA-256";
/// Q ignores the rest of the password.
const Q_PASSWORD_LEN: usize = 10;
const SASL_CHUNK: usize = 400;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AuthMethod {
    /// SASL PLAIN, only used with TLS because it sends the password
    Sasl,
    /// CHALLENGEAUTH with Q, which doesn't send the password
    Q,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Auth {
    pub method: AuthMethod,
    pub account: String,
    pub password: String,
}

/// Leaves the password out, since the configuration is printed on start.
impl fmt::Debug for Auth {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_struct("Auth")
            .field("method", &self.method)
            .field("account", &self.account)
            .finish_non_exhaustive()
    }
}

impl Auth {
    /// The AUTHENTICATE lines with the PLAIN response.
    pub fn sasl_plain(&self) -> Vec<String> {
        let response = BASE64_STANDARD.encode(format!("\0{}\0{}", self.account, self.password));
        let mut lines: Vec<String> = response
            .as_bytes()
            .chunks(SASL_CHUNK)
            .map(|chunk| format!("AUTHENTICATE {}", String::from_utf8_lossy(chunk)))
            .collect();
        // A full chunk means that there is more, so the end must be explicit
        if response.len() % SASL_CHUNK == 0 {
            lines.push("AUTHENTICATE +".to_string());
        }
        lines
    }

    /// The command that answers a `CHALLENGE <challenge> <algorithms...>` from Q.
    pub fn q_answer(&self, challenge: &str) -> Option<String> {
        let mut words = challenge.split_whitespace().skip(1);
        let value = words.next()?;
        if !words.any(|algorithm| algorithm == Q_ALGORITHM) {
            return None;
        }
        let response = q_response(&self.account, &self.password, value);
        Some(format!("CHALLENGEAUTH {} {response} {Q_ALGORITHM}", self.account))
    }
}

/// See <https://www.quakenet.org/development/challengeauth>
fn q_response(account: &str, password: &str, challenge: &str) -> String {
    // The default case mapping is the one of RFC 1459, as Q requires
    let account = ServerFeatures::default().fold(account);
    let password = &password.as_bytes()[..password.len().min(Q_PASSWORD_LEN)];
    let password_hash = hex(digest::digest(&digest::SHA256, password).as_ref());
    let key = hex(digest::digest(&digest::SHA256, format!("{account}:{password_hash}").as_bytes()).as_ref());
    let key = hmac::Key::new(hmac::HMAC_SHA256, key.as_bytes());
    hex(hmac::sign(&key, challenge.as_bytes()).as_ref())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn is_q(source: &Source) -> bool {
    let host = source.host.as_deref().unwrap_or_default();
    source.nick == "Q" && host.eq_ignore_ascii_case("CServe.quakenet.org")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn auth(account: &str, password: &str) -> Auth {
        Auth {
            method: AuthMethod::Sasl,
            account: account.into(),
            password: password.into(),
        }
    }

    #[test]
    fn q_test_vectors() {
        // From the page above
        let challenge = "12345678901234567890123456789012";
        let expected = "f6eced34321a69c270472d06c50e959c48e9fd323b2c5d3194f44b50a118a7ea";
        assert_eq!(q_response("mooking", "0000000000", challenge), expected);
        let expected = "504056d53b2fc4fd783dc4f086dabc59f845d201e650b96dfa95dacc8cac2892";
        assert_eq!(q_response("fishking", "ZZZZZZZZZZ", challenge), expected);
        // Lower case account and truncated password
        assert_eq!(q_response("FishKing", "ZZZZZZZZZZignored", challenge), expected);
    }

    #[test]
    fn q_needs_a_known_algorithm() {
        assert_eq!(auth("a", "b").q_answer("CHALLENGE abc HMAC-MD5 LEGACY-MD5"), None);
        assert_eq!(auth("a", "b").q_answer("CHALLENGE"), None);
    }

    #[test]
    fn sasl_plain_is_split() {
        assert_eq!(auth("jilles", "sesame").sasl_plain(), ["AUTHENTICATE AGppbGxlcwBzZXNhbWU="]);
        // 300 bytes are exactly 400 characters
        let lines = auth("a", &"p".repeat(297)).sasl_plain();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1], "AUTHENTICATE +");
        assert_eq!(auth("a", &"p".repeat(298)).sasl_plain().len(), 2);
    }

    #[test]
    fn debug_hides_the_password() {
        assert!(!format!("{:?}", auth("a", "secret")).contains("secret"));
    }
}
