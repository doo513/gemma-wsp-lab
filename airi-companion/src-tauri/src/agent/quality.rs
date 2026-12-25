//! Structural checks, shared by the observer and the response lane.
//! These never route a natural language request or decide the truth of a claim.
use std::collections::HashSet;

fn words(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

pub(super) fn looped(s: &str) -> bool {
    let w = words(s);
    if w.len() >= 6 && w.iter().collect::<HashSet<_>>().len() * 4 <= w.len() {
        return true;
    }
    if s.chars()
        .filter(|c| !c.is_whitespace())
        .collect::<Vec<_>>()
        .windows(12)
        .any(|w| w.iter().all(|c| *c == w[0]))
    {
        return true;
    }
    (1..=5).any(|size| {
        w.windows(size * 4)
            .any(|slice| slice.chunks(size).all(|v| v == &slice[..size]))
    })
}

// Detect a literal template fragment without a collection of blocked phrases.
// Real speech may legitimately contain instructional wording.
pub(super) fn echoes(text: &str, source: &str, prompt: &str) -> bool {
    if source.to_lowercase().contains(&text.to_lowercase()) {
        return false;
    }
    let w = words(text);
    if w.len() < 2 {
        return false;
    }
    let prompt_words = words(prompt);
    let input = words(source);
    let n = w.len().min(5);
    w.windows(n)
        .any(|x| prompt_words.windows(n).any(|p| p == x) && !input.windows(n).any(|i| i == x))
}

// Reject IDs copied from the protocol, not an ordinary name with a digit.
pub(super) fn internal(text: &str) -> bool {
    let tokens: Vec<_> = text.split_whitespace().collect();
    tokens.iter().enumerate().any(|(i, t)| {
        let tag = t.trim_matches(|c: char| !c.is_alphanumeric());
        let numbered = |p| {
            tag.strip_prefix(p)
                .is_some_and(|v: &str| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
        };
        (numbered('S')
            && (i == 0
                || t.starts_with(['[', '('])
                || tokens.get(i + 1).is_some_and(|s| s.contains(':'))))
            || (numbered('F')
                && tokens
                    .get(i + 1)
                    .is_some_and(|s| s.starts_with('+') && s.contains("ms")))
    })
}

pub(super) fn quantities(text: &str) -> Vec<String> {
    let mut values = Vec::new();
    let chars = text.chars().collect::<Vec<_>>();
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let start = i;
        i += 1;
        while i < chars.len() {
            if chars[i].is_ascii_digit() {
                i += 1
            } else if matches!(chars[i], '.' | '/' | ':' | '-' | ',')
                && chars.get(i + 1).is_some_and(|c| c.is_ascii_digit())
            {
                i += 1
            } else {
                break;
            }
        }
        if chars.get(i) == Some(&'%') {
            i += 1
        }
        values.push(chars[start..i].iter().collect())
    }
    values
}

// Literal quantity checks, not an inference about meaning. Percent and
// compound quantities must survive as a unit. Permit the separate parts of
// a fraction because the rendered phrase can reverse their presentation.
pub(super) fn grounded_numbers(text: &str, source: &str) -> bool {
    let originals = quantities(source);
    let fractions = originals
        .iter()
        .filter(|s| s.contains('/'))
        .flat_map(|s| s.split('/'))
        .collect::<HashSet<_>>();
    if !quantities(text)
        .iter()
        .all(|x| originals.contains(x) || fractions.contains(x.as_str()))
    {
        return false;
    }
    let bound = |s: &str| {
        let mut pairs = Vec::new();
        for (idx, ch) in s.char_indices() {
            if !ch.is_ascii_digit() || (idx > 0 && s.as_bytes()[idx - 1].is_ascii_digit()) {
                continue;
            }
            let rest = &s[idx..];
            let len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
            let unit = rest[len..]
                .trim_start()
                .chars()
                .take_while(|c| c.is_ascii_alphabetic() || matches!(c, '%' | '°' | '/' | '²' | '³'))
                .collect::<String>();
            if matches!(
                unit.as_str(),
                "%" | "kg"
                    | "g"
                    | "mg"
                    | "km"
                    | "m"
                    | "cm"
                    | "mm"
                    | "km/h"
                    | "m/s"
                    | "s"
                    | "ms"
                    | "Hz"
                    | "GHz"
                    | "MB"
                    | "GB"
                    | "°C"
                    | "°F"
                    | "m²"
                    | "m³"
            ) {
                pairs.push(format!("{}{}", &rest[..len], unit));
            }
        }
        pairs
    };
    let known = bound(source);
    bound(text).iter().all(|p| known.contains(p))
}

pub(super) fn complete_line(text: &str, width: usize) -> bool {
    let s = text.trim();
    s.chars().any(char::is_alphanumeric)
        && !s.ends_with([',', '，', '/', '(', '[', ':', '…', '-'])
        && !s.ends_with("...")
        && !looped(s)
        && !internal(s)
        && s.chars().count() <= width
        && (text.chars().count() < width || s.ends_with(['.', '!', '?', '。', '”', '"', ')']))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn checks_are_structural_and_allow_actual_quotes() {
        assert!(!complete_line("12345", 5));
        assert!(!complete_line("- ?", 78));
        assert!(complete_line("2/3", 78));
        assert!(grounded_numbers("5 kg", "5kg"));
        assert!(!grounded_numbers("5 mg", "5 kg"));
        assert!(!grounded_numbers("35", "35.5"));
        assert!(!grounded_numbers("10 %", "10 kg"));
        assert!(internal("F1 +0ms ..."));
        assert!(internal("a source S3 02:11"));
        assert!(!internal("F1 race won by driver 4"));
        assert!(looped("abc def abc def abc def abc def"));
        assert!(echoes("input labels", "demo", "avoid input labels please"));
        assert!(!echoes(
            "input labels",
            "the input labels matter",
            "avoid input labels please"
        ));
        assert!(grounded_numbers("2/3", "row 2/3 and 1%"));
        assert!(!grounded_numbers("3/2", "row 2/3"));
        assert!(!grounded_numbers("3%", "row 3"));
    }
}
