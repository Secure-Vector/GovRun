//! Checks on what leaves for the web: a URL `fetch` sends (the first one
//! and every redirect hop) and a query `search` sends. Shared by the
//! safety floor and the fetch tool, so both refuse the same things.

use crate::secrets::redact;

/// The longest URL sent: a longer one could carry data out.
pub const URL_MAX: usize = 2000;
/// The longest search query sent, for the same reason.
pub const QUERY_MAX: usize = 2000;

/// `%XX` sequences decoded (others kept as written), as UTF-8 lossily.
pub fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = |c: u8| (c as char).to_digit(16);
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// True when `text`, as written, decoded once, or (when one decode
/// changed it) decoded twice, holds something the redactor removes.
pub fn holds_secret(text: &str) -> bool {
    if redact(text).1 > 0 {
        return true;
    }
    let once = percent_decode(text);
    if once == text {
        return false;
    }
    redact(&once).1 > 0 || redact(&percent_decode(&once)).1 > 0
}

/// True when an absolute URL names a user or password before its host.
pub fn has_userinfo(url: &str) -> bool {
    let Some((_, rest)) = url.split_once("://") else {
        return false;
    };
    rest.split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .contains('@')
}

/// Why `url` may not be sent, or `None`: over [`URL_MAX`] characters, a
/// user name or password in it, or a secret in it (also once decoded).
pub fn url_refusal(url: &str) -> Option<String> {
    if url.chars().count() > URL_MAX {
        return Some(format!(
            "possible secret in the URL (over {URL_MAX} characters)"
        ));
    }
    if has_userinfo(url) {
        return Some("the URL carries a user name or password".to_string());
    }
    holds_secret(url).then(|| "possible secret in the URL".to_string())
}

/// Why a search query may not be sent, or `None`.
pub fn query_refusal(q: &str) -> Option<String> {
    if q.chars().count() > QUERY_MAX {
        return Some(format!(
            "possible secret in the search query (over {QUERY_MAX} characters)"
        ));
    }
    holds_secret(q).then(|| "possible secret in the search query".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoded_secrets_are_found_once_or_twice_encoded() {
        assert_eq!(percent_decode("a%5Fb%zz%4"), "a_b%zz%4");
        let tok = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
        assert!(url_refusal(&format!("https://x.example/?t={tok}")).is_some());
        let once = tok.replace('_', "%5F");
        assert!(url_refusal(&format!("https://x.example/?t={once}")).is_some());
        let twice = tok.replace('_', "%255F");
        assert!(url_refusal(&format!("https://x.example/?t={twice}")).is_some());
        assert!(url_refusal("https://x.example/?k=%41KIAABCDEFGHIJKLMNOP").is_some());
        assert!(query_refusal("why %41KIAABCDEFGHIJKLMNOP").is_some());
        assert_eq!(url_refusal("https://x.example/a%20b?q=rust"), None);
        assert!(url_refusal("https://u:p@x.example/").is_some());
    }
}
