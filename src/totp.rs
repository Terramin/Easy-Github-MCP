//! RFC 6238 codes from a stored secret: the TUI can answer GitHub's two-factor questions with one
//! keypress instead of reaching for a phone. The secret lives in the OS keychain (Credential
//! Manager on Windows), never in a config file.

use hmac::{Hmac, KeyInit, Mac};
use sha1::Sha1;

const SERVICE: &str = "github-mcp";
const ENTRY: &str = "totp";

type HmacSha1 = Hmac<Sha1>;

/// Seconds a code stays valid.
pub const PERIOD: u64 = 30;

fn entry() -> Result<keyring::Entry, String> {
    keyring::Entry::new(SERVICE, ENTRY).map_err(|error| format!("no system keychain: {error}"))
}

/// The stored secret, if one was saved.
pub fn stored() -> Option<String> {
    entry().ok()?.get_password().ok().filter(|secret| !secret.is_empty())
}

pub fn store(secret: &str) -> Result<(), String> {
    let secret = normalize(secret);
    // Refuse a secret that cannot produce a code now, rather than discovering it mid-call.
    code(&secret, now())?;
    entry()?.set_password(&secret).map_err(|error| format!("could not save the key: {error}"))
}

pub fn forget() -> Result<(), String> {
    match entry()?.delete_credential() {
        Ok(()) => Ok(()),
        Err(keyring::Error::NoEntry) => Ok(()),
        Err(error) => Err(format!("could not remove the key: {error}")),
    }
}

pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|elapsed| elapsed.as_secs()).unwrap_or(0)
}

pub fn seconds_left(unix_seconds: u64) -> u64 {
    PERIOD - unix_seconds % PERIOD
}

/// The usual otpauth secret: base32, often grouped with spaces or dashes, maybe padded.
fn normalize(secret: &str) -> String {
    secret
        .chars()
        .filter(|character| !character.is_whitespace() && *character != '-')
        .collect::<String>()
        .trim_end_matches('=')
        .to_uppercase()
}

fn decode_base32(secret: &str) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    let mut buffer: u32 = 0;
    let mut bits = 0;
    for character in normalize(secret).chars() {
        let value = match character {
            'A'..='Z' => character as u32 - 'A' as u32,
            '2'..='7' => character as u32 - '2' as u32 + 26,
            other => return Err(format!("'{other}' is not base32")),
        };
        buffer = (buffer << 5) | value;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            bytes.push((buffer >> bits) as u8);
        }
    }
    if bytes.is_empty() {
        Err("the key is empty".into())
    } else {
        Ok(bytes)
    }
}

/// The six-digit code for a moment in time (RFC 6238, SHA-1, 30-second steps).
pub fn code(secret: &str, unix_seconds: u64) -> Result<String, String> {
    let key = decode_base32(secret)?;
    let counter = (unix_seconds / PERIOD).to_be_bytes();
    let mut mac = HmacSha1::new_from_slice(&key).map_err(|error| format!("bad key: {error}"))?;
    mac.update(&counter);
    let digest = mac.finalize().into_bytes();
    let offset = (digest[19] & 0x0f) as usize;
    let value = u32::from_be_bytes([digest[offset], digest[offset + 1], digest[offset + 2], digest[offset + 3]]) & 0x7fff_ffff;
    Ok(format!("{:06}", value % 1_000_000))
}

#[cfg(test)]
mod tests {
    use super::*;

    // RFC 6238's SHA-1 seed ("12345678901234567890") as base32, with its vectors cut to the six
    // digits GitHub asks for.
    const SEED: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";

    #[test]
    fn rfc_vectors() {
        let expected = [
            (59, "287082"),
            (1_111_111_109, "081804"),
            (1_111_111_111, "050471"),
            (1_234_567_890, "005924"),
            (2_000_000_000, "279037"),
            (20_000_000_000, "353130"),
        ];
        for (at, digits) in expected {
            assert_eq!(code(SEED, at).unwrap(), digits, "at {at}");
        }
    }

    #[test]
    fn grouped_and_lowercase_secrets_read_the_same() {
        assert_eq!(code("gezd gnbv gy3t qojq gezd gnbv gy3t qojq", 59), code(SEED, 59));
        assert!(decode_base32("not-base32!").is_err());
    }
}
