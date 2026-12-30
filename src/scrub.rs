use std::borrow::Cow;
use std::fmt;
use std::sync::LazyLock;

use regex::Regex;

/// Type of secret detected and scrubbed from memory text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretKind {
    CardNumber,
    Iban,
    Password,
}

impl fmt::Display for SecretKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::CardNumber => "card number",
            Self::Iban => "iban",
            Self::Password => "password",
        })
    }
}

static PASSWORD_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:password|passwd|pwd|mot\s+de\s+passe)\s*[:=].*")
        .expect("valid password regex")
});

static IBAN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b[A-Z]{2}[0-9]{2}(?:[ -]?[A-Z0-9]){11,30}\b").expect("valid iban regex")
});

static CARD_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b\d(?:[ -]?\d){12,18}\b").expect("valid card regex"));

/// Scrub card numbers, IBANs, and password lines from `text`.
///
/// Returns the scrubbed text and `(line_number, kind)` pairs with 1-based line numbers.
pub fn scrub(text: &str) -> (String, Vec<(usize, SecretKind)>) {
    let mut out = String::with_capacity(text.len());
    let mut removed = Vec::new();

    for (idx, raw_line) in text.split_inclusive('\n').enumerate() {
        let line_no = idx + 1;
        let (line, ending) = if let Some(s) = raw_line.strip_suffix("\r\n") {
            (s, "\r\n")
        } else if let Some(s) = raw_line.strip_suffix('\n') {
            (s, "\n")
        } else {
            (raw_line, "")
        };

        let line = redact(
            Cow::Borrowed(line),
            &PASSWORD_RE,
            SecretKind::Password,
            line_no,
            &mut removed,
            |_| true,
        );
        let line = redact(
            line,
            &IBAN_RE,
            SecretKind::Iban,
            line_no,
            &mut removed,
            is_valid_iban,
        );
        let line = redact(
            line,
            &CARD_RE,
            SecretKind::CardNumber,
            line_no,
            &mut removed,
            is_valid_luhn,
        );

        out.push_str(&line);
        out.push_str(ending);
    }

    (out, removed)
}

fn redact<'a>(
    line: Cow<'a, str>,
    re: &Regex,
    kind: SecretKind,
    line_no: usize,
    removed: &mut Vec<(usize, SecretKind)>,
    pred: impl Fn(&str) -> bool,
) -> Cow<'a, str> {
    let mut out = String::new();
    let mut last = 0;

    for m in re.find_iter(&line) {
        if !pred(m.as_str()) {
            continue;
        }
        if last == 0 {
            out.reserve(line.len());
        }
        out.push_str(&line[last..m.start()]);
        out.push_str(&format!("[removed by goggins: {kind}]"));
        last = m.end();
        removed.push((line_no, kind));
    }

    if last == 0 {
        line
    } else {
        out.push_str(&line[last..]);
        Cow::Owned(out)
    }
}

fn is_valid_luhn(s: &str) -> bool {
    let digits: Vec<u32> = s
        .bytes()
        .filter(u8::is_ascii_digit)
        .map(|b| u32::from(b - b'0'))
        .collect();
    if !(13..=19).contains(&digits.len()) {
        return false;
    }
    let sum: u32 = digits
        .iter()
        .rev()
        .enumerate()
        .map(|(i, &d)| {
            if i % 2 == 1 {
                let x = d * 2;
                if x > 9 { x - 9 } else { x }
            } else {
                d
            }
        })
        .sum();
    sum % 10 == 0
}

fn is_valid_iban(s: &str) -> bool {
    let cleaned: Vec<u8> = s.bytes().filter(u8::is_ascii_alphanumeric).collect();
    if !(15..=34).contains(&cleaned.len()) {
        return false;
    }
    let rem = cleaned[4..]
        .iter()
        .chain(&cleaned[..4])
        .fold(0u32, |acc, &b| match b {
            b'0'..=b'9' => (acc * 10 + u32::from(b - b'0')) % 97,
            b'A'..=b'Z' => (acc * 100 + u32::from(b - b'A' + 10)) % 97,
            _ => acc,
        });
    rem == 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn card_number_luhn_valid_is_scrubbed() {
        let (out, removed) = scrub("card: 4111 1111 1111 1111\n");
        assert_eq!(out, "card: [removed by goggins: card number]\n");
        assert_eq!(removed, vec![(1, SecretKind::CardNumber)]);

        let (dashes, removed) = scrub("4111-1111-1111-1111");
        assert_eq!(dashes, "[removed by goggins: card number]");
        assert_eq!(removed, vec![(1, SecretKind::CardNumber)]);
    }

    #[test]
    fn card_number_luhn_invalid_is_kept() {
        let input = "ref 4111 1111 1111 1112\n";
        let (out, removed) = scrub(input);
        assert_eq!(out, input);
        assert!(removed.is_empty());
    }

    #[test]
    fn iban_valid_is_scrubbed_and_invalid_kept() {
        let (out, removed) = scrub("pay to FR76 3000 6000 0112 3456 7890 189 please\n");
        assert_eq!(out, "pay to [removed by goggins: iban] please\n");
        assert_eq!(removed, vec![(1, SecretKind::Iban)]);

        let bad = "FR76 3000 6000 0112 3456 7890 188\n";
        let (out, removed) = scrub(bad);
        assert_eq!(out, bad);
        assert!(removed.is_empty());
    }

    #[test]
    fn password_lines_are_scrubbed_with_1_based_lines() {
        let input = "clean line\npassword: hunter2\nMot de passe = x\nPASSWD=secret\npwd: y\n";
        let (out, removed) = scrub(input);
        assert_eq!(
            out,
            "clean line\n[removed by goggins: password]\n[removed by goggins: password]\n[removed by goggins: password]\n[removed by goggins: password]\n"
        );
        assert_eq!(
            removed,
            vec![
                (2, SecretKind::Password),
                (3, SecretKind::Password),
                (4, SecretKind::Password),
                (5, SecretKind::Password),
            ]
        );
    }
}
