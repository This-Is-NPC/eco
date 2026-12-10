//! Query strings for the URLs the STT adapters open.

/// `text` percent-encoded for a query value: everything outside RFC 3986's
/// unreserved set, a space as `%20`.
pub fn value(text: &str) -> String {
    let mut encoded = String::new();
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                encoded.push(byte as char);
            }
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_url_cannot_hold_is_encoded() {
        assert_eq!(value("Kubernetes"), "Kubernetes");
        assert_eq!(value("São Paulo"), "S%C3%A3o%20Paulo");
        assert_eq!(value("a&b=c+d"), "a%26b%3Dc%2Bd");
        assert_eq!(value("日本語"), "%E6%97%A5%E6%9C%AC%E8%AA%9E");
    }
}
