//! Port of the string helpers in `net.sybyline.scarlet.util.MiscUtils`.

/// Port of `MiscUtils.maybeEllipsis(int, String)`:
/// ```java
/// return string == null || string.length() <= maxLength
///     ? string
///     : (string.substring(0, maxLength - 1) + '…');
/// ```
///
/// Java measures and slices in UTF-16 code units; Rust cannot slice mid-`char`,
/// so this counts `char`s and truncates on a `char` boundary. For the ASCII
/// reasons and display names these limits guard (embed fields, button custom
/// ids) the two agree; for astral-plane text Rust keeps slightly more content
/// than Java would, which is the safe direction for a length *limit* only
/// because every call site's real budget is counted the same way by Discord.
pub fn maybe_ellipsis(max_length: usize, value: &str) -> String {
    if max_length == 0 {
        return String::new();
    }
    if value.chars().count() <= max_length {
        return value.to_string();
    }
    let mut out: String = value.chars().take(max_length - 1).collect();
    out.push('\u{2026}');
    out
}

/// Whether a service address is safe to trust over the network: `https://`
/// anywhere, or plain `http://` only to this machine itself. Anything on
/// the path between can read and rewrite a plain http answer, which for an
/// avatar search provider means the matches Celeste shows moderators.
pub fn is_encrypted_or_local_url(url: &str) -> bool {
    let url = url.trim();
    if url.len() > "https://".len() && url[..8].eq_ignore_ascii_case("https://") {
        return true;
    }
    let Some(rest) = url.get(..7).filter(|scheme| scheme.eq_ignore_ascii_case("http://")).map(|_| &url[7..]) else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.contains('@') {
        return false;
    }
    let host = if let Some(bracketed) = authority.strip_prefix('[') {
        bracketed.split(']').next().unwrap_or_default()
    } else {
        authority.split(':').next().unwrap_or_default()
    };
    host.eq_ignore_ascii_case("localhost")
        || host == "::1"
        || host.parse::<std::net::Ipv4Addr>().is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
mod tests {
    #[test]
    fn plain_http_is_only_trusted_to_this_machine() {
        assert!(is_encrypted_or_local_url("https://api.avtrdb.com/v2/avatar/search/vrcx"));
        assert!(is_encrypted_or_local_url("HTTPS://example.com/x"));
        assert!(is_encrypted_or_local_url("http://localhost:8080/vrcx"));
        assert!(is_encrypted_or_local_url("http://127.0.0.1/vrcx"));
        assert!(is_encrypted_or_local_url("http://[::1]:9000/vrcx"));
        assert!(!is_encrypted_or_local_url("http://example.com/vrcx"));
        assert!(!is_encrypted_or_local_url("http://localhost.evil.com/vrcx"));
        assert!(!is_encrypted_or_local_url("http://localhost@evil.com/vrcx"));
        assert!(!is_encrypted_or_local_url("http://192.168.1.10/vrcx"));
        assert!(!is_encrypted_or_local_url("ftp://localhost/x"));
        assert!(!is_encrypted_or_local_url("https://"));
    }

    use super::*;

    #[test]
    fn shorter_than_the_limit_is_returned_unchanged() {
        assert_eq!(maybe_ellipsis(10, "abc"), "abc");
        assert_eq!(maybe_ellipsis(3, "abc"), "abc");
    }

    #[test]
    fn longer_than_the_limit_keeps_max_minus_one_chars_plus_the_ellipsis() {
        assert_eq!(maybe_ellipsis(3, "abcd"), "ab\u{2026}");
        assert_eq!(maybe_ellipsis(1, "abcd"), "\u{2026}");
        // The result is exactly `max_length` characters long, like Java's.
        assert_eq!(maybe_ellipsis(5, "abcdefgh").chars().count(), 5);
    }

    #[test]
    fn truncates_on_a_char_boundary() {
        assert_eq!(maybe_ellipsis(3, "héllo"), "hé\u{2026}");
    }
}
