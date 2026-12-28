const SEARCH_PREFIX: &str = "https://duckduckgo.com/?q=";

pub fn normalize_input(input: &str) -> String {
    let s = input.trim();
    if s.is_empty() {
        return "about:blank".to_string();
    }
    if has_scheme(s) {
        return s.to_string();
    }
    if looks_like_host(s) {
        return format!("https://{s}");
    }
    format!("{SEARCH_PREFIX}{}", percent_encode(s))
}

fn has_scheme(s: &str) -> bool {
    let Some((scheme, _)) = s.split_once("://") else {
        return s.starts_with("about:") || s.starts_with("data:");
    };
    !scheme.is_empty()
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '-' || c == '.')
}

fn looks_like_host(s: &str) -> bool {
    if s.chars().any(char::is_whitespace) {
        return false;
    }
    let authority = s.split(['/', '?', '#']).next().unwrap_or("");
    let host = match authority.rsplit_once(':') {
        Some((h, port)) if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => h,
        _ => authority,
    };
    if host == "localhost" || host.starts_with("localhost:") {
        return true;
    }
    host.contains('.') && !host.starts_with('.') && !host.ends_with('.')
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::normalize_input;

    #[test]
    fn keeps_full_urls() {
        assert_eq!(
            normalize_input("https://example.com/a?b=c#d"),
            "https://example.com/a?b=c#d"
        );
        assert_eq!(
            normalize_input("http://localhost:8080"),
            "http://localhost:8080"
        );
        assert_eq!(normalize_input("about:blank"), "about:blank");
    }

    #[test]
    fn adds_https_to_bare_hosts() {
        assert_eq!(normalize_input("example.com"), "https://example.com");
        assert_eq!(
            normalize_input("  docs.rs/egui?q=1 "),
            "https://docs.rs/egui?q=1"
        );
        assert_eq!(
            normalize_input("localhost:3000/x"),
            "https://localhost:3000/x"
        );
    }

    #[test]
    fn sends_everything_else_to_search() {
        assert_eq!(
            normalize_input("rust egui"),
            "https://duckduckgo.com/?q=rust+egui"
        );
        assert_eq!(
            normalize_input("what is 2+2?"),
            "https://duckduckgo.com/?q=what+is+2%2B2%3F"
        );
    }

    #[test]
    fn empty_input_is_blank() {
        assert_eq!(normalize_input("   "), "about:blank");
    }
}
