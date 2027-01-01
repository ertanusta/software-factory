//! Masking secrets in free text (documents, PRs, commits). `model::mask_secrets` knows inline
//! `password=` and URL passwords; token formats, PEM blocks, Turkish labels and values with special
//! characters are added here.

/// Token prefixes and the minimum length expected after the prefix
const PREFIXES: [(&str, usize); 18] = [
    ("ghp_", 20), ("gho_", 20), ("ghu_", 20), ("ghs_", 20), ("ghr_", 20), ("github_pat_", 20), ("glpat-", 16), ("npm_", 20),
    ("xoxb-", 10), ("xoxp-", 10), ("xoxa-", 10), ("sk_live_", 10), ("rk_live_", 10), ("sk-", 20), ("AIza", 30), ("AKIA", 16), ("ASIA", 16), ("eyJ", 30),
];

/// Endings of labels whose value counts as secret (prefixes like `AWS_SECRET_ACCESS_KEY` are free)
const LABELS: [&str; 16] = [
    "password", "passwd", "pass", "pwd", "parola", "parolası", "şifre", "şifresi", "sifre", "sifresi", "secret", "token", "api_key", "apikey", "access_key", "private_key",
];

const MASK: &str = "***";

fn token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | '+' | '=')
}

fn looks_like_token(w: &str) -> bool {
    PREFIXES.iter().any(|(p, min)| w.strip_prefix(p).is_some_and(|r| r.len() >= *min && r.chars().any(|c| c.is_ascii_digit() || c.is_ascii_uppercase())))
}

/// Does the labelled value look like a secret (not a plain word)
fn looks_secret(v: &str) -> bool {
    v.chars().count() >= 6 && !v.starts_with("***") && v.chars().any(|c| c.is_ascii_digit() || "!@#$%^&*".contains(c))
}

/// Is the word before the separator (`:`/`=`) at `at` a secret label
fn labelled(line: &str, at: usize) -> bool {
    let word: String = line[..at].trim_end_matches(['"', '\'', '`', '*', ' ']).chars().rev().take_while(|c| c.is_alphanumeric() || matches!(c, '_' | '-')).collect();
    let word: String = word.chars().rev().collect::<String>().to_lowercase().replace('-', "_");
    LABELS.iter().any(|l| word == *l || word.strip_suffix(l).is_some_and(|p| p.ends_with('_')))
}

fn mask_line(line: &str, any: &mut bool) -> String {
    // 1) Labelled values
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while let Some(d) = line[i..].find([':', '=']) {
        let sep = i + d;
        out.push_str(&line[i..=sep]);
        i = sep + 1;
        if !labelled(line, sep) {
            continue;
        }
        let rest = &line[i..];
        let pad = rest.len() - rest.trim_start_matches([' ', '\t', '"', '\'', '`', '*', '=']).len();
        let value = &rest[pad..];
        let end = value.find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '`' | ',' | ';')).unwrap_or(value.len());
        if looks_secret(&value[..end]) {
            out.push_str(&rest[..pad]);
            out.push_str(MASK);
            *any = true;
            i += pad + end;
        }
    }
    out.push_str(&line[i..]);
    // 2) Tokens recognized by their format, and `Bearer …`
    let line = out;
    let mut out = String::with_capacity(line.len());
    let mut rest = line.as_str();
    let mut bearer = false;
    while let Some(c) = rest.chars().next() {
        if !token_char(c) {
            if !c.is_whitespace() {
                bearer = false;
            }
            out.push(c);
            rest = &rest[c.len_utf8()..];
            continue;
        }
        let end = rest.find(|c: char| !token_char(c)).unwrap_or(rest.len());
        let w = &rest[..end];
        // `KEY=ghp_…` and `/ghp_…`: a token can start in the middle of a word
        let hit = w.char_indices().filter(|(k, _)| *k == 0 || !w.as_bytes()[k - 1].is_ascii_alphanumeric()).map(|(k, _)| k).find(|k| looks_like_token(&w[*k..]));
        match hit {
            Some(k) => {
                out.push_str(&w[..k]);
                out.push_str(MASK);
                *any = true;
            }
            None if bearer && w.len() >= 16 => {
                out.push_str(MASK);
                *any = true;
            }
            None => out.push_str(w),
        }
        bearer = w.eq_ignore_ascii_case("bearer");
        rest = &rest[end..];
    }
    out
}

/// Removes private key blocks: up to the first closing marker after the header; with no closing, the
/// rest of the text goes too (so a truncated key does not leak).
fn drop_keys(s: &str, any: &mut bool) -> String {
    const BEGIN: &str = "-----BEGIN ";
    const END: &str = "-----END ";
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(b) = rest.find(BEGIN) {
        let label = &rest[b + BEGIN.len()..];
        let head = &label[..label.find(['\n', '\r']).unwrap_or(label.len())];
        let head = &head[..head.find("-----").unwrap_or(head.len())];
        if !head.contains("PRIVATE KEY") {
            out.push_str(&rest[..b + BEGIN.len()]);
            rest = label;
            continue;
        }
        *any = true;
        out.push_str(&rest[..b]);
        out.push_str("[private key removed]");
        let Some(e) = label.find(END) else { return out };
        let tail = &label[e + END.len()..];
        // The closing label ends with "-----"; if it doesn't, up to end of line
        let line = tail.find('\n').unwrap_or(tail.len());
        rest = match tail[..line].find("-----") {
            Some(k) => &tail[k + 5..],
            None => &tail[line..],
        };
    }
    out.push_str(rest);
    out
}

/// The masked text, and whether anything was hidden
pub fn mask(s: &str) -> (String, bool) {
    let mut any = false;
    let s = drop_keys(s, &mut any);
    let out = s.split_inclusive('\n').map(|l| mask_line(l, &mut any)).collect();
    (out, any)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_secrets_in_prose() {
        let gh = format!("ghp_{}", "a1B2".repeat(9));
        for (s, secret) in [
            ("şifre: Abc123!x", "Abc123!x"),
            ("Admin Parola = `Gizli!42`", "Gizli!42"),
            ("export AWS_SECRET_ACCESS_KEY=abc/123+XYZ", "abc/123"),
            ("password: \"open99 quote", "open99"),
            ("| **token**: s3cr3t@x |", "s3cr3t@x"),
            ("Authorization: Bearer abcdefghijklmnop1234", "abcdefghijklmnop1234"),
            ("key AKIAIOSFODNN7EXAMPLE here", "AKIAIOSFODNN7EXAMPLE"),
            (&format!("use {gh}, please"), &gh),
            (&format!("url?x={gh}&y=1"), &gh),
        ] {
            let (m, any) = mask(s);
            assert!(any && !m.contains(secret), "{s} -> {m}");
        }
        let pem = "a\n-----BEGIN RSA PRIVATE KEY-----\nMIIabc\nxyz==\n-----END RSA PRIVATE KEY-----\nb\n";
        assert_eq!(mask(pem).0, "a\n[private key removed]\nb\n");
        for body in [
            "-----BEGIN RSA PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\nDEK-Info: AES-128-CBC,AB12\n\nMIIabc\n-----END RSA PRIVATE KEY-----\n",
            "-----BEGIN PGP PRIVATE KEY BLOCK-----\n\nMIIabc\n=x1\n-----END PGP PRIVATE KEY BLOCK-----\n",
        ] {
            assert_eq!(mask(&format!("a\n{body}plain text\n")).0, "a\n[private key removed]\nplain text\n", "{body}");
        }
        for t in [
            "> -----BEGIN PRIVATE KEY-----\n> MIIabc\n> -----END PRIVATE KEY-----\nend",
            "-----BEGIN CERTIFICATE-----\nx\n-----END CERTIFICATE----------BEGIN PRIVATE KEY-----\nMIIabc\n-----END PRIVATE KEY-----\nend",
            "-----BEGIN PRIVATE KEY-----\nMIIabc\n-----END PRIVATE KEY----------BEGIN PRIVATE KEY-----\nMIIdef\n-----END PRIVATE KEY-----\nend",
            "-----BEGIN PGP PRIVATE KEY BLOCK-----\nCharset: utf-8\n\n1 MIIabc\n2 MIIdef",
        ] {
            let m = mask(t).0;
            assert!(!m.contains("MII") && (m.ends_with("\nend") || !t.ends_with("end")), "{t} -> {m}");
        }
        assert_eq!(mask("-----BEGIN CERTIFICATE-----\nx\n").0, "-----BEGIN CERTIFICATE-----\nx\n");
    }

    #[test]
    fn leaves_normal_text() {
        for s in ["token: refresh tokens rotate daily", "Bearer tokens are short lived", "The şifre alanı zorunlu: evet", "see src/sk-utils/a.rs: line 10", "compass: north12", "ş: ı=1\n"] {
            assert_eq!(mask(s), (s.to_string(), false));
        }
    }
}
