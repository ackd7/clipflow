//! URL extraction from free-form clipboard text.
//!
//! Supported schemes: `http://`, `https://`, `ftp://`, `mailto:`.
//!
//! Rules:
//! * A candidate starts at a scheme prefix that is not preceded by an ASCII
//!   alphanumeric character (so `xhttp://` is not treated as a link).
//! * A candidate ends at whitespace, ASCII control characters, any non-ASCII
//!   character (which covers CJK and full-width punctuation) or one of
//!   `< > " ` \ | ^ { }`.
//! * Trailing sentence punctuation (`. , ; : ! ? ' " ` *` and the CJK/full-width
//!   equivalents) is trimmed.
//! * Closing brackets `) ] }` are kept only when they balance an opening
//!   bracket inside the URL. This keeps Wikipedia links such as
//!   `https://en.wikipedia.org/wiki/Rust_(programming_language)` intact while
//!   still stripping the `)` of a wrapping `(see https://example.com)`.
//! * Duplicates are removed, keeping the first occurrence order.

use std::collections::HashSet;

/// Schemes in match order.
const SCHEMES: [&str; 4] = ["https://", "http://", "ftp://", "mailto:"];

/// Extract all URLs from `text`.
pub fn extract_urls(text: &str) -> Vec<String> {
    let mut urls: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut i = 0usize;

    while i < text.len() {
        if !text.is_char_boundary(i) {
            i += 1;
            continue;
        }
        let rest = &text[i..];

        let Some(scheme) = SCHEMES
            .iter()
            .find(|s| starts_with_ignore_ascii_case(rest, s))
        else {
            i += char_len_at(text, i);
            continue;
        };

        // Reject scheme prefixes glued to a preceding word, e.g. `xhttps://`.
        let prev_is_word = text[..i]
            .chars()
            .next_back()
            .map(|c| c.is_ascii_alphanumeric())
            .unwrap_or(false);
        if prev_is_word {
            i += char_len_at(text, i);
            continue;
        }

        let end = candidate_end(text, i);
        let candidate = trim_trailing_punctuation(&text[i..end]);
        if is_valid(candidate, scheme) && seen.insert(candidate.to_string()) {
            urls.push(candidate.to_string());
        }

        // Continue scanning right after the candidate so a URL body is never
        // re-scanned for embedded schemes (e.g. `?redirect=https://...`).
        i = if end > i {
            end
        } else {
            i + char_len_at(text, i)
        };
    }

    urls
}

fn char_len_at(text: &str, i: usize) -> usize {
    text[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(1)
}

fn starts_with_ignore_ascii_case(s: &str, prefix: &str) -> bool {
    s.len() >= prefix.len() && s.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
}

/// Returns the byte offset (relative to the whole `text`) where the candidate
/// URL starting at `start` ends.
fn candidate_end(text: &str, start: usize) -> usize {
    for (offset, c) in text[start..].char_indices() {
        if is_terminator(c) {
            return start + offset;
        }
    }
    text.len()
}

fn is_terminator(c: char) -> bool {
    if !c.is_ascii() {
        // Any CJK / full-width character or punctuation ends the URL.
        return true;
    }
    if c.is_ascii_whitespace() || c.is_ascii_control() {
        return true;
    }
    matches!(c, '<' | '>' | '"' | '`' | '\\' | '|' | '^' | '{' | '}')
}

/// Trim sentence punctuation and unbalanced closing brackets from the end.
fn trim_trailing_punctuation(mut url: &str) -> &str {
    loop {
        let Some(last) = url.chars().next_back() else {
            break;
        };
        let should_trim = if is_trailing_punctuation(last) {
            true
        } else if let Some(open) = matching_open(last) {
            let closes = url.chars().filter(|&c| c == last).count();
            let opens = url.chars().filter(|&c| c == open).count();
            // Unbalanced closing bracket => it belongs to the surrounding text.
            closes > opens
        } else {
            false
        };
        if should_trim {
            url = &url[..url.len() - last.len_utf8()];
        } else {
            break;
        }
    }
    url
}

fn is_trailing_punctuation(c: char) -> bool {
    matches!(
        c,
        '.' | ','
            | ';'
            | ':'
            | '!'
            | '?'
            | '\''
            | '"'
            | '`'
            | '*'
            | '。'
            | '，'
            | '、'
            | '；'
            | '：'
            | '！'
            | '？'
            | '．'
            | '…'
            | '”'
            | '’'
    )
}

fn matching_open(close: char) -> Option<char> {
    match close {
        ')' => Some('('),
        ']' => Some('['),
        '}' => Some('{'),
        '）' => Some('（'),
        '】' => Some('【'),
        '》' => Some('《'),
        '」' => Some('「'),
        '』' => Some('『'),
        '”' => Some('“'),
        '’' => Some('‘'),
        _ => None,
    }
}

/// Minimal sanity checks so bare scheme prefixes are not reported as links.
fn is_valid(url: &str, scheme: &str) -> bool {
    if !starts_with_ignore_ascii_case(url, scheme) {
        return false;
    }
    let rest = &url[scheme.len()..];
    if rest.is_empty() {
        return false;
    }
    if scheme == "mailto:" {
        // Require at least one alphanumeric character after `mailto:`.
        return rest.chars().any(|c| c.is_ascii_alphanumeric());
    }
    // Authority is everything up to the first path/query/fragment delimiter.
    let authority_end = rest
        .find(|c| matches!(c, '/' | '?' | '#'))
        .unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty() || authority.starts_with(':') {
        return false;
    }
    authority.chars().any(|c| c.is_ascii_alphanumeric())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn single_link() {
        assert_eq!(
            extract_urls("https://example.com"),
            v(&["https://example.com"])
        );
        assert_eq!(
            extract_urls("https://example.com/path/to/page?q=rust&lang=zh#section-2"),
            v(&["https://example.com/path/to/page?q=rust&lang=zh#section-2"])
        );
        assert_eq!(
            extract_urls("http://example.com/"),
            v(&["http://example.com/"])
        );
        assert_eq!(
            extract_urls("ftp://ftp.example.com/pub/file.zip"),
            v(&["ftp://ftp.example.com/pub/file.zip"])
        );
    }

    #[test]
    fn multiple_links_in_sentence() {
        let text = "参考 https://a.example.com/x 和 http://b.example.org/y?z=1 ，还有 ftp://files.example.net/a.bin 以及 mailto:ops@example.com 谢谢";
        assert_eq!(
            extract_urls(text),
            v(&[
                "https://a.example.com/x",
                "http://b.example.org/y?z=1",
                "ftp://files.example.net/a.bin",
                "mailto:ops@example.com",
            ])
        );
    }

    #[test]
    fn english_trailing_punctuation_is_trimmed() {
        assert_eq!(
            extract_urls("Visit https://example.com/page."),
            v(&["https://example.com/page"])
        );
        assert_eq!(
            extract_urls("See https://example.com/a, then https://example.com/b; also https://example.com/c!"),
            v(&["https://example.com/a", "https://example.com/b", "https://example.com/c"])
        );
        assert_eq!(
            extract_urls("Really? https://example.com/q? Is it https://example.com/r: yes"),
            v(&["https://example.com/q", "https://example.com/r"])
        );
        assert_eq!(
            extract_urls(
                "She said \"https://example.com/quoted\" and 'https://example.com/single'."
            ),
            v(&["https://example.com/quoted", "https://example.com/single"])
        );
        assert_eq!(
            extract_urls("(see https://example.com/wrapped)"),
            v(&["https://example.com/wrapped"])
        );
        assert_eq!(
            extract_urls("Link in angle brackets <https://example.com/angle>."),
            v(&["https://example.com/angle"])
        );
    }

    #[test]
    fn chinese_trailing_punctuation_is_trimmed() {
        assert_eq!(
            extract_urls("请访问 https://example.com/zh 。"),
            v(&["https://example.com/zh"])
        );
        assert_eq!(
            extract_urls("请访问https://example.com/zh。"),
            v(&["https://example.com/zh"])
        );
        assert_eq!(
            extract_urls("链接：https://example.com/a，然后看https://example.com/b；还有https://example.com/c！真的吗？https://example.com/d？"),
            v(&[
                "https://example.com/a",
                "https://example.com/b",
                "https://example.com/c",
                "https://example.com/d",
            ])
        );
        assert_eq!(
            extract_urls("（https://example.com/paren）"),
            v(&["https://example.com/paren"])
        );
        assert_eq!(
            extract_urls("见《https://example.com/book》、【https://example.com/ref】"),
            v(&["https://example.com/book", "https://example.com/ref"])
        );
        assert_eq!(
            extract_urls("直接粘在中文里https://example.com/glued获取更多"),
            v(&["https://example.com/glued"])
        );
    }

    #[test]
    fn wikipedia_parentheses_are_preserved() {
        let url = "https://en.wikipedia.org/wiki/Rust_(programming_language)";
        assert_eq!(extract_urls(url), v(&[url]));
        // Followed by sentence punctuation.
        let text = format!("Read {url}.");
        assert_eq!(extract_urls(&text), v(&[url]));
        // Wrapped in an extra pair of parentheses: only the wrapper is removed.
        let text = format!("(see {url})");
        assert_eq!(extract_urls(&text), v(&[url]));
        // Nested parentheses.
        let nested = "https://en.wikipedia.org/wiki/Foo_(bar_(baz))";
        assert_eq!(extract_urls(nested), v(&[nested]));
        // Parentheses in the middle are untouched.
        let mid = "https://example.com/a(b)c/d";
        assert_eq!(extract_urls(mid), v(&[mid]));
        // Unbalanced trailing bracket is stripped.
        assert_eq!(
            extract_urls("https://example.com/foo)"),
            v(&["https://example.com/foo"])
        );
    }

    #[test]
    fn plain_text_without_links_yields_nothing() {
        assert!(extract_urls("").is_empty());
        assert!(extract_urls("这里没有任何链接，只有文字。").is_empty());
        assert!(
            extract_urls("Just some plain text, e.g. example.com or www.example.com").is_empty()
        );
        assert!(extract_urls("http:// https:// ftp:// mailto:").is_empty());
        assert!(extract_urls("xhttps://example.com nothttp://a.com").is_empty());
    }

    #[test]
    fn deduplicates_and_preserves_order() {
        let text = "https://b.example.com https://a.example.com https://b.example.com/ https://a.example.com";
        assert_eq!(
            extract_urls(text),
            v(&[
                "https://b.example.com",
                "https://a.example.com",
                "https://b.example.com/",
            ])
        );
        let text = "https://dup.example.com. https://dup.example.com, https://dup.example.com";
        assert_eq!(extract_urls(text), v(&["https://dup.example.com"]));
    }

    #[test]
    fn mailto_and_case_insensitive_schemes() {
        assert_eq!(
            extract_urls("Contact mailto:user@example.com."),
            v(&["mailto:user@example.com"])
        );
        assert_eq!(
            extract_urls("mailto:a@b.com?subject=Hello%20World"),
            v(&["mailto:a@b.com?subject=Hello%20World"])
        );
        assert_eq!(
            extract_urls("HTTPS://Example.com/Path"),
            v(&["HTTPS://Example.com/Path"])
        );
    }

    #[test]
    fn query_and_fragment_punctuation_is_kept() {
        let url = "https://example.com/search?q=a,b;c:d&x=1+2#frag";
        assert_eq!(extract_urls(&format!("{url}.")), v(&[url]));
        let url2 = "https://example.com/a(b)/c[d]";
        assert_eq!(extract_urls(url2), v(&[url2]));
    }
}
