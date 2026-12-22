//! RFC 6238 codes from a stored key: the TUI can answer GitHub's two-factor questions with one
//! keypress instead of reaching for a phone. The key lives in the OS keychain (Credential
//! Manager on Windows), never in a config file.
//!
//! A key is either a bare base32 secret (what GitHub's authenticator setup shows) or a whole
//! `otpauth://` URI as authenticator apps export it - the secret is taken out of it, and its
//! digits/period are honored (the algorithm must be SHA1, the only one generated here).

use hmac::{Hmac, KeyInit, Mac};
use serde_json::{json, Value};
use sha1::Sha1;

const SERVICE: &str = "easy-mcp";
/// Where the key lived before the rename to Easy MCP. Read once, then saved under [`SERVICE`],
/// so a rename does not lose the two-factor key.
const LEGACY_SERVICE: &str = "github-mcp";
const ENTRY: &str = "totp";

type HmacSha1 = Hmac<Sha1>;

/// Seconds a code stays valid when the key does not say otherwise.
pub const PERIOD: u64 = 30;

#[derive(Clone)]
pub struct Key {
    secret: String,
    digits: u32,
    period: u64,
}

// Never prints the secret: a debug line of this type could end up in a log.
impl std::fmt::Debug for Key {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Key").field("secret", &"***").field("digits", &self.digits).field("period", &self.period).finish()
    }
}

impl Key {
    /// A bare secret or an `otpauth://totp/...` URI, validated by making one code.
    pub fn parse(input: &str) -> Result<Key, String> {
        let input = input.trim();
        let key = if input.to_lowercase().starts_with("otpauth://") {
            parse_otpauth(input)?
        } else {
            Key { secret: normalize(input), digits: 6, period: PERIOD }
        };
        if key.secret.is_empty() {
            return Err("the key is empty".into());
        }
        key.code(now())?;
        Ok(key)
    }

    /// The six-digit (or as configured) code for a moment in time.
    pub fn code(&self, unix_seconds: u64) -> Result<String, String> {
        let key = decode_base32(&self.secret)?;
        let counter = (unix_seconds / self.period).to_be_bytes();
        let mut mac = HmacSha1::new_from_slice(&key).map_err(|error| format!("bad key: {error}"))?;
        mac.update(&counter);
        let digest = mac.finalize().into_bytes();
        let offset = (digest[19] & 0x0f) as usize;
        let value = u32::from_be_bytes([digest[offset], digest[offset + 1], digest[offset + 2], digest[offset + 3]]) & 0x7fff_ffff;
        Ok(format!("{:0width$}", value % 10u32.pow(self.digits), width = self.digits as usize))
    }

    pub fn seconds_left(&self, unix_seconds: u64) -> u64 {
        self.period - unix_seconds % self.period
    }

    /// What the keyring holds: the secret and its code shape, as JSON.
    fn serialized(&self) -> String {
        json!({ "secret": self.secret, "digits": self.digits, "period": self.period }).to_string()
    }

    /// A stored value: JSON from this version, or the bare secret older ones wrote.
    fn from_stored(text: &str) -> Option<Key> {
        if text.trim_start().starts_with('{') {
            let value: Value = serde_json::from_str(text).ok()?;
            let key = Key {
                secret: value.get("secret")?.as_str()?.to_string(),
                // A damaged keychain value must not overflow the code arithmetic later.
                digits: value.get("digits").and_then(Value::as_u64).unwrap_or(6).clamp(6, 8) as u32,
                period: value.get("period").and_then(Value::as_u64).unwrap_or(PERIOD).clamp(10, 120),
            };
            key.code(now()).ok()?;
            Some(key)
        } else {
            Key::parse(text).ok()
        }
    }
}

fn parse_otpauth(uri: &str) -> Result<Key, String> {
    let rest = uri.get("otpauth://".len()..).ok_or("not an otpauth URI")?;
    let (kind, rest) = rest.split_once('/').ok_or("not an otpauth URI")?;
    if !kind.eq_ignore_ascii_case("totp") {
        return Err(format!("otpauth {kind} is not TOTP"));
    }
    let query = rest.split_once('?').map(|(_, query)| query).unwrap_or("");
    let mut secret = None;
    let mut digits = 6u32;
    let mut period = PERIOD;
    let mut algorithm = "SHA1".to_string();
    for pair in query.split('&').filter(|pair| !pair.is_empty()) {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        match name.to_lowercase().as_str() {
            "secret" => secret = Some(percent_decode(value)),
            "digits" => digits = value.parse().map_err(|_| format!("bad digits: {value}"))?,
            "period" => period = value.parse().map_err(|_| format!("bad period: {value}"))?,
            "algorithm" => algorithm = value.to_uppercase(),
            _ => {}
        }
    }
    if algorithm != "SHA1" {
        return Err(format!("the URI asks for {algorithm}; only SHA1 codes can be generated here"));
    }
    if !(6..=8).contains(&digits) {
        return Err(format!("unsupported digits: {digits}"));
    }
    if !(10..=120).contains(&period) {
        return Err(format!("unsupported period: {period}"));
    }
    let secret = secret.ok_or("the otpauth URI has no secret")?;
    Ok(Key { secret: normalize(&secret), digits, period })
}

/// `%XX` escapes in the URI's query (a base32 secret rarely needs any, but the label part can).
fn percent_decode(text: &str) -> String {
    // Byte-wise: slicing the &str at a byte offset would panic in the middle of a multi-byte
    // character (a pasted URI with a non-ASCII label, say).
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).ok();
            if let Some(byte) = hex.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
                decoded.push(byte);
                index += 3;
                continue;
            }
        }
        decoded.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&decoded).to_string()
}

fn entry_in(service: &str) -> Result<keyring::Entry, String> {
    keyring::Entry::new(service, ENTRY).map_err(|error| format!("no system keychain: {error}"))
}

fn entry() -> Result<keyring::Entry, String> {
    entry_in(SERVICE)
}

/// The stored key, if one was saved - under the current name, or the pre-rename one, which is
/// moved over on the first read.
pub fn stored() -> Option<Key> {
    if let Ok(entry) = entry() {
        if let Ok(text) = entry.get_password() {
            if let Some(key) = Key::from_stored(&text) {
                return Some(key);
            }
        }
    }
    let legacy = entry_in(LEGACY_SERVICE).ok()?;
    let key = Key::from_stored(&legacy.get_password().ok()?)?;
    if let Ok(entry) = entry() {
        if entry.set_password(&key.serialized()).is_ok() {
            // The old entry is gone only once the new one works.
            let _ = legacy.delete_credential();
        }
    }
    Some(key)
}

/// Saves a pasted secret or otpauth URI, and hands back what it means.
pub fn store(input: &str) -> Result<Key, String> {
    let key = Key::parse(input)?;
    entry()?.set_password(&key.serialized()).map_err(|error| format!("could not save the key: {error}"))?;
    Ok(key)
}

pub fn forget() -> Result<(), String> {
    for service in [SERVICE, LEGACY_SERVICE] {
        match entry_in(service)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => {}
            Err(error) => return Err(format!("could not remove the key: {error}")),
        }
    }
    Ok(())
}

pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|elapsed| elapsed.as_secs()).unwrap_or(0)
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

#[cfg(test)]
mod tests {
    use super::*;

    // RFC 6238's SHA-1 seed ("12345678901234567890") as base32, with its vectors cut to the six
    // digits GitHub asks for.
    const SEED: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";

    #[test]
    fn rfc_vectors() {
        let key = Key::parse(SEED).unwrap();
        let expected = [
            (59, "287082"),
            (1_111_111_109, "081804"),
            (1_111_111_111, "050471"),
            (1_234_567_890, "005924"),
            (2_000_000_000, "279037"),
            (20_000_000_000, "353130"),
        ];
        for (at, digits) in expected {
            assert_eq!(key.code(at).unwrap(), digits, "at {at}");
        }
    }

    #[test]
    fn grouped_and_lowercase_secrets_read_the_same() {
        let grouped = Key::parse("gezd gnbv gy3t qojq gezd gnbv gy3t qojq").unwrap();
        assert_eq!(grouped.code(59).unwrap(), Key::parse(SEED).unwrap().code(59).unwrap());
        assert!(Key::parse("not-base32!").is_err());
    }

    #[test]
    fn an_otpauth_uri_is_understood() {
        let uri = "otpauth://totp/github.com%3ATerramin?secret=PXMMPJPBTWQNRPFZ&period=30&digits=6&issuer=github.com&algorithm=SHA1";
        let key = Key::parse(uri).unwrap();
        assert_eq!(key.secret, "PXMMPJPBTWQNRPFZ");
        assert_eq!(key.digits, 6);
        assert_eq!(key.period, 30);
        // The same secret pasted bare makes the same code.
        assert_eq!(key.code(1_234_567_890).unwrap(), Key::parse("PXMMPJPBTWQNRPFZ").unwrap().code(1_234_567_890).unwrap());
    }

    #[test]
    fn a_uri_can_change_the_code_shape() {
        let uri = "otpauth://totp/x?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&digits=8&period=60";
        let key = Key::parse(uri).unwrap();
        assert_eq!(key.code(59).unwrap().len(), 8);
        assert_eq!(key.seconds_left(70), 50);
    }

    #[test]
    fn an_unsupported_uri_is_refused() {
        let sha256 = "otpauth://totp/x?secret=PXMMPJPBTWQNRPFZ&algorithm=SHA256";
        assert!(Key::parse(sha256).unwrap_err().contains("SHA256"));
        assert!(Key::parse("otpauth://hotp/x?secret=PXMMPJPBTWQNRPFZ").is_err());
        assert!(Key::parse("otpauth://totp/x?digits=6").unwrap_err().contains("secret"));
    }

    #[test]
    fn stored_values_round_trip() {
        let key = Key::parse("otpauth://totp/x?secret=PXMMPJPBTWQNRPFZ&digits=8&period=60").unwrap();
        let restored = Key::from_stored(&key.serialized()).unwrap();
        assert_eq!(restored.code(1_000).unwrap(), key.code(1_000).unwrap());
        // An older entry is the bare secret.
        assert!(Key::from_stored(SEED).is_some());
        assert!(Key::from_stored("garbage!").is_none());
    }
}
