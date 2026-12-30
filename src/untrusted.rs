//! Sanitization and nonce-fencing for untrusted external content (invariant 7).

use std::io::Read;

/// Strip invisible formatting, bidi controls, zero-width chars, Unicode tags, and ASCII control chars.
pub fn strip_invisible(input: &str) -> String {
    input
        .chars()
        .filter(|&c| !is_invisible(c))
        .collect()
}

fn is_invisible(c: char) -> bool {
    let code = c as u32;
    matches!(
        code,
        0x00..=0x08
            | 0x0B..=0x0C
            | 0x0E..=0x1F
            | 0x7F
            | 0x00AD
            | 0x061C
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x206F
            | 0xFE00..=0xFE0F
            | 0xFEFF
            | 0xE0000..=0xE007F
    )
}

/// Generate a 16-byte lowercase hex nonce.
pub fn random_nonce() -> String {
    let mut buf = [0u8; 16];
    if std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut buf))
        .is_ok()
    {
        buf.iter().map(|b| format!("{b:02x}")).collect()
    } else {
        uuid::Uuid::new_v4().simple().to_string()
    }
}

/// Strip invisible chars and wrap `raw` in `<untrusted-content-NONCE>` delimiters.
pub fn wrap(raw: &str) -> String {
    wrap_with_nonce(raw, &random_nonce())
}

/// Strip invisible chars, neutralize any embedded matching delimiter tag, and wrap with `nonce`.
pub fn wrap_with_nonce(raw: &str, nonce: &str) -> String {
    let clean = strip_invisible(raw);
    let tag = format!("untrusted-content-{nonce}");
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let neutralized = clean
        .replace(&tag, &format!("untrusted_content_{nonce}"));
    format!("{open}\n{neutralized}\n{close}")
}
