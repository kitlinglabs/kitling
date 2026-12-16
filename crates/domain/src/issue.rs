//! A link that opens a new public issue in Kitling's issue tracker with its title and body filled
//! in. Opening it sends nothing: the user reads the issue and submits it there.

use std::fmt::Write as _;

/// The repository the issues go to, as `gh issue create --repo` takes it.
pub const REPO: &str = "kitlinglabs/kitling";

pub const NEW_ISSUE_URL: &str = "https://github.com/kitlinglabs/kitling/issues/new";

/// The longest link Kitling hands out; browsers and the issue tracker cut longer ones.
pub const URL_LIMIT: usize = 7_500;

/// The issue title for `description`: its first line, at most 80 characters.
#[must_use]
pub fn title(description: &str) -> String {
    const MOST: usize = 80;
    let first = description.trim().lines().next().unwrap_or_default().trim();
    if first.chars().count() <= MOST {
        return first.to_owned();
    }
    let mut cut = first.chars().take(MOST - 1).collect::<String>();
    cut.push('…');
    cut
}

/// The link that opens a new issue with `title` and `body`. Callers check it against
/// [`URL_LIMIT`].
#[must_use]
pub fn new_issue_url(title: &str, body: &str) -> String {
    format!(
        "{NEW_ISSUE_URL}?title={}&body={}",
        percent_encoded(title),
        percent_encoded(body)
    )
}

fn percent_encoded(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::{new_issue_url, title};

    #[test]
    fn the_title_is_the_descriptions_first_line() {
        assert_eq!(title("Sync stopped\nmore detail"), "Sync stopped");
        assert_eq!(title("   "), "");
        let long = "x".repeat(100);
        assert_eq!(title(&long).chars().count(), 80);
        assert!(title(&long).ends_with('…'));
    }

    #[test]
    fn the_title_and_body_are_percent_encoded() {
        assert_eq!(
            new_issue_url("It froze", "a b&c=d\n~é"),
            "https://github.com/kitlinglabs/kitling/issues/new?title=It%20froze&body=a%20b%26c%3Dd%0A~%C3%A9"
        );
    }
}
