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
    // `get`, not `url[..8]`: that ends the program when the eighth byte is
    // in the middle of a character, as in "http://é".
    if url.len() > "https://".len() && url.get(..8).is_some_and(|scheme| scheme.eq_ignore_ascii_case("https://")) {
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

/// A time from VRChat's log, which is written in this computer's own time
/// zone and doesn't say so.
///
/// An hour that happens twice, when the clocks go back, is taken as the one
/// nearer to now; one that never happens, when they go forward, as if they
/// hadn't.
pub fn log_time_to_utc(at: chrono::NaiveDateTime) -> chrono::DateTime<chrono::Utc> {
    use chrono::{Local, LocalResult, TimeZone, Utc};
    match Local.from_local_datetime(&at) {
        LocalResult::Single(at) => at.with_timezone(&Utc),
        LocalResult::Ambiguous(first, second) => {
            let now = Utc::now();
            let (first, second) = (first.with_timezone(&Utc), second.with_timezone(&Utc));
            if (now - first).abs() <= (now - second).abs() { first } else { second }
        }
        LocalResult::None => {
            let hour = chrono::Duration::hours(1);
            Local.from_local_datetime(&(at - hour)).earliest().map_or_else(|| at.and_utc(), |at| at.with_timezone(&Utc) + hour)
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_log_time_is_this_computers_own_time() {
        let now = chrono::Local::now();
        assert_eq!(super::log_time_to_utc(now.naive_local()), now);
    }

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

    #[test]
    fn an_odd_character_in_an_address_is_not_fatal() {
        assert!(!super::is_encrypted_or_local_url("http://\u{e9}.example"));
        assert!(!super::is_encrypted_or_local_url("https:/\u{200d}/example.com"));
    }
}
