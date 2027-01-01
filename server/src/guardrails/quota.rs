//! Identity, deduplication and per-author quota of external feedback notes

use std::collections::{HashMap, HashSet};

use super::model::FeedbackNote;

/// For comparison: lowercase, whitespace runs to a single space, trimmed
pub fn normalize(body: &str) -> String {
    body.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// Note id: first 16 characters of the `sha256(author \0 provider_id \0 normalize(body))` hex
pub fn note_id(author: &str, provider_id: &str, body: &str) -> String {
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    for part in [author, provider_id, &normalize(body)] {
        ctx.update(part.as_bytes());
        ctx.update(&[0]);
    }
    ctx.finish().as_ref().iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// Digest of the note's full text (first 16 characters of the sha256 hex): approval is tied to this text
pub fn text_digest(text: &str) -> String {
    ring::digest::digest(&ring::digest::SHA256, text.as_bytes()).as_ref().iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// Decided note key: id + full text digest (a note whose text was edited counts as a new note)
pub fn decided_key(n: &FeedbackNote) -> String {
    format!("{}:{}", n.id, text_digest(&n.text))
}

/// `notes` is sorted newest first. First deduplicates by normalized body, then keeps the first
/// `max_per_author` notes per unverified author (a verified author is exempt from the quota, so the many
/// inline comments of one review are not dropped; the round count limit applies separately). In
/// deduplication a verified (Trusted) note wins: a newer copy by an unverified author cannot suppress
/// it; at the same trust level the newest stays. The result is again sorted newest first. Returns the
/// number dropped.
pub fn apply(notes: Vec<FeedbackNote>, max_per_author: u32) -> (Vec<FeedbackNote>, usize) {
    let total = notes.len();
    let mut seen = HashSet::new();
    let mut per_author: HashMap<String, u32> = HashMap::new();
    let mut order: Vec<(usize, FeedbackNote)> = notes.into_iter().enumerate().collect();
    // Stable sort: verified first, newest first within each group
    order.sort_by_key(|(_, n)| n.trust != crate::integrations::pr::Trust::Trusted);
    let mut kept: Vec<(usize, FeedbackNote)> = vec![];
    for (i, n) in order {
        let body = normalize(if n.body.is_empty() { &n.text } else { &n.body });
        if seen.contains(&body) {
            continue;
        }
        // Quota is by the author's immutable id; with no id it falls back to the display name
        if n.trust != crate::integrations::pr::Trust::Trusted {
            let c = per_author.entry(n.author_id.clone().unwrap_or_else(|| n.author.clone())).or_insert(0);
            if *c >= max_per_author {
                // A copy by an author over quota must not suppress the real note: not counted as seen
                continue;
            }
            *c += 1;
        }
        seen.insert(body);
        kept.push((i, n));
    }
    kept.sort_by_key(|(i, _)| *i);
    let dropped = total - kept.len();
    (kept.into_iter().map(|(_, n)| n).collect(), dropped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guardrails::model::ScreenLabel;
    use crate::integrations::pr::Trust;

    fn note(author: &str, text: &str) -> FeedbackNote {
        FeedbackNote { id: note_id(author, "", text), author: author.into(), author_id: None, trust: Trust::Trusted, text: text.into(), body: text.into(), at: None, label: ScreenLabel::Unscreened, reason: None }
    }

    #[test]
    fn duplicate_text_counts_once() {
        let (kept, dropped) = apply(vec![note("ayse", "Fix  THIS"), note("bob", "fix this")], 5);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].author, "ayse");
        assert_eq!(dropped, 1);
    }

    #[test]
    fn dedup_uses_raw_body_even_when_author_is_in_tag() {
        let mk = |text: &str, author: &str| FeedbackNote { text: text.into(), body: "same body".into(), ..note(author, "x") };
        // the author name also appears in the label prefix; the body is still taken from the raw field
        let a = mk("ayse/web #1 · ayse: same body", "ayse");
        let b = mk("ayse/web #1 · bob (a.rs:2): same body", "bob");
        let (kept, dropped) = apply(vec![a, b], 5);
        assert_eq!((kept.len(), dropped), (1, 1));
        // note with empty body (old record): falls back to the text
        let old = |t: &str| FeedbackNote { body: String::new(), ..note("x", t) };
        assert_eq!(apply(vec![old("A  b"), old("a b")], 5).1, 1);
    }

    #[test]
    fn quota_keys_on_author_id_not_display_name() {
        let with_id = |a: &str, id: &str, t: &str| FeedbackNote { author_id: Some(id.into()), trust: Trust::Unknown, ..note(a, t) };
        // different display name, same account: one quota
        let (kept, dropped) = apply(vec![with_id("A", "7", "x1"), with_id("B", "7", "x2"), with_id("C", "7", "x3")], 2);
        assert_eq!((kept.len(), dropped), (2, 1));
        // same display name, different account: separate quotas
        let (kept, dropped) = apply(vec![with_id("A", "1", "y1"), with_id("A", "2", "y2"), with_id("A", "3", "y3")], 1);
        assert_eq!((kept.len(), dropped), (3, 0));
    }

    #[test]
    fn over_quota_copy_does_not_suppress_original() {
        // mallory is over quota; their newest note is a copy of ayse's note
        let m = |t: &str| FeedbackNote { trust: Trust::Unknown, ..note("mallory", t) };
        let v = vec![m("m1"), m("copy of ayse"), note("ayse", "Copy  of AYSE")];
        let (kept, dropped) = apply(v, 1);
        assert_eq!(dropped, 1);
        assert!(kept.iter().any(|n| n.author == "ayse"), "{kept:?}");
        assert!(!kept.iter().any(|n| n.text == "copy of ayse"));
    }

    #[test]
    fn trusted_authors_are_exempt_from_the_quota() {
        // verified reviewer with 5 inline comments in a single review: all forwarded
        let v: Vec<FeedbackNote> = (0..5).map(|i| note("ayse", &format!("comment {i}"))).collect();
        let (kept, dropped) = apply(v, 3);
        assert_eq!((kept.len(), dropped), (5, 0));
        // deduplication still applies
        let (kept, dropped) = apply(vec![note("ayse", "same"), note("ayse", "SAME")], 3);
        assert_eq!((kept.len(), dropped), (1, 1));
        // an unverified author is subject to the quota
        let unknown = |t: &str| FeedbackNote { trust: Trust::Unknown, ..note("mallory", t) };
        let (kept, dropped) = apply((0..5).map(|i| unknown(&format!("m{i}"))).collect(), 3);
        assert_eq!((kept.len(), dropped), (3, 2));
    }

    #[test]
    fn per_author_limit_keeps_newest() {
        let mut v: Vec<FeedbackNote> = (0..5).map(|i| FeedbackNote { trust: Trust::Unknown, ..note("mallory", &format!("m{i}")) }).collect();
        v.insert(2, note("ayse", "real"));
        let (kept, dropped) = apply(v, 3);
        assert_eq!(dropped, 2);
        let m: Vec<&str> = kept.iter().filter(|n| n.author == "mallory").map(|n| n.text.as_str()).collect();
        assert_eq!(m, vec!["m0", "m1", "m2"]);
        assert!(kept.iter().any(|n| n.author == "ayse"));
    }

    #[test]
    fn unknown_copy_cannot_displace_trusted_note() {
        let unknown = FeedbackNote { trust: Trust::Unknown, ..note("mallory", "Please RENAME foo") };
        // mallory's copy is newer (comes first), ayse's note is verified
        let (kept, dropped) = apply(vec![note("bob", "other"), unknown, note("ayse", "please rename foo")], 5);
        assert_eq!(dropped, 1);
        let authors: Vec<&str> = kept.iter().map(|n| n.author.as_str()).collect();
        assert_eq!(authors, vec!["bob", "ayse"], "trusted kept, newest-first order restored");
    }

    #[test]
    fn decided_key_binds_exact_text() {
        let a = note("ayse", "fix it");
        let b = FeedbackNote { text: "fix  it".into(), ..a.clone() };
        assert_eq!(a.id, b.id);
        assert_ne!(decided_key(&a), decided_key(&b));
        assert!(decided_key(&a).starts_with(&a.id));
    }

    #[test]
    fn note_id_is_stable_and_url_safe() {
        assert_eq!(note_id("a", "1", "x"), note_id("a", "1", " X "));
        assert_eq!(note_id("a", "1", "x").len(), 16);
        assert!(note_id("a", "1", "x").chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(note_id("a", "1", "x"), note_id("b", "1", "x"));
    }
}
