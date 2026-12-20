//! Debian version comparison.
//!
//! This is a direct port of dpkg's `verrevcmp()`/`dpkg_version_compare()`
//! rules. Maintainer scripts rely on `dpkg --compare-versions`, so the
//! ordering (including the special `~` character) has to be exact.

use std::cmp::Ordering;

#[derive(Debug, PartialEq, Eq)]
pub struct DebianVersion {
    pub epoch: u64,
    pub upstream: String,
    pub revision: String,
}

impl DebianVersion {
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }

        let (epoch, rest) = match text.split_once(':') {
            Some((epoch, rest)) => {
                if epoch.is_empty() || !epoch.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                (epoch.parse::<u64>().ok()?, rest)
            }
            None => (0, text),
        };

        let (upstream, revision) = match rest.rsplit_once('-') {
            Some((upstream, revision)) => (upstream, revision),
            None => (rest, "0"),
        };

        if upstream.is_empty() {
            return None;
        }
        // The epoch separator may not appear twice.
        if rest.contains(':') {
            return None;
        }

        Some(Self {
            epoch,
            upstream: upstream.to_string(),
            revision: revision.to_string(),
        })
    }
}

/// dpkg's character ordering. `~` sorts before everything, including the end
/// of a string; letters sort before other punctuation.
fn order(byte: u8) -> i32 {
    match byte {
        b'~' => -1,
        b'\0' => 0,
        b'0'..=b'9' => byte as i32,
        b'A'..=b'Z' | b'a'..=b'z' => byte as i32,
        _ => byte as i32 + 256,
    }
}

/// Compare the non-digit/digit runs of two version fragments.
fn verrevcmp(a: &str, b: &str) -> Ordering {
    let a = a.as_bytes();
    let b = b.as_bytes();
    let mut i = 0usize;
    let mut j = 0usize;

    while i < a.len() || j < b.len() {
        // Non-digit run.
        let mut first_diff: i32 = 0;
        while (i < a.len() && !a[i].is_ascii_digit()) || (j < b.len() && !b[j].is_ascii_digit()) {
            let ac = if i < a.len() && !a[i].is_ascii_digit() {
                a[i]
            } else {
                b'\0'
            };
            let bc = if j < b.len() && !b[j].is_ascii_digit() {
                b[j]
            } else {
                b'\0'
            };
            if ac != b'\0' {
                i += 1;
            }
            if bc != b'\0' {
                j += 1;
            }
            let diff = order(ac) - order(bc);
            if diff != 0 {
                first_diff = diff;
                break;
            }
        }
        if first_diff != 0 {
            return first_diff.cmp(&0);
        }

        // Skip leading zeroes in the digit run.
        while i < a.len() && a[i] == b'0' {
            i += 1;
        }
        while j < b.len() && b[j] == b'0' {
            j += 1;
        }

        // Compare digit runs: longer run wins, otherwise lexically.
        let mut first_diff: i32 = 0;
        while i < a.len() && a[i].is_ascii_digit() && j < b.len() && b[j].is_ascii_digit() {
            if first_diff == 0 {
                first_diff = a[i] as i32 - b[j] as i32;
            }
            i += 1;
            j += 1;
        }
        if i < a.len() && a[i].is_ascii_digit() {
            return Ordering::Greater;
        }
        if j < b.len() && b[j].is_ascii_digit() {
            return Ordering::Less;
        }
        if first_diff != 0 {
            return first_diff.cmp(&0);
        }
    }

    Ordering::Equal
}

// ─────────────────────────────────────────────────────────────────────────────
// pacman/libalpm version comparison
// ─────────────────────────────────────────────────────────────────────────────

/// pacman's `vercmp`: epoch, then version, then release, using libalpm's
/// `rpmvercmp` rules. Separator runs are significant, a trailing alpha segment
/// sorts before an empty one, and releases are only compared when both
/// versions carry one.
pub fn arch_vercmp(a: &str, b: &str) -> Ordering {
    if a == b {
        return Ordering::Equal;
    }

    let (epoch_a, version_a, release_a) = split_evr(a);
    let (epoch_b, version_b, release_b) = split_evr(b);

    match rpmvercmp(epoch_a, epoch_b) {
        Ordering::Equal => {}
        other => return other,
    }
    match rpmvercmp(version_a, version_b) {
        Ordering::Equal => {}
        other => return other,
    }
    match (release_a, release_b) {
        // libalpm only compares releases when both versions have one. Thus
        // `1.0` and `1.0-1` are equal, exactly like pacman.
        (Some(left), Some(right)) => rpmvercmp(left, right),
        _ => Ordering::Equal,
    }
}

/// Port of libalpm's `parseEVR`.
fn split_evr(text: &str) -> (&str, &str, Option<&str>) {
    let digits_end = text
        .bytes()
        .position(|byte| !byte.is_ascii_digit())
        .unwrap_or(text.len());

    // libalpm uses strrchr() starting after the leading digits, so a dash in
    // the epoch (which cannot occur in a valid version) is not a release.
    let release_at = text[digits_end..]
        .rfind('-')
        .map(|position| digits_end + position);

    let (epoch, version_start) = if text.as_bytes().get(digits_end) == Some(&b':') {
        let epoch = if digits_end == 0 {
            "0"
        } else {
            &text[..digits_end]
        };
        (epoch, digits_end + 1)
    } else {
        ("0", 0)
    };

    match release_at {
        Some(position) => (
            epoch,
            &text[version_start..position],
            Some(&text[position + 1..]),
        ),
        None => (epoch, &text[version_start..], None),
    }
}

fn rpmvercmp(a: &str, b: &str) -> Ordering {
    if a == b {
        return Ordering::Equal;
    }

    let a = a.as_bytes();
    let b = b.as_bytes();
    let (mut i, mut j) = (0usize, 0usize);
    // Start of the separator run preceding the current segment.
    let (mut ptr_a, mut ptr_b) = (0usize, 0usize);

    while i < a.len() && j < b.len() {
        while i < a.len() && !a[i].is_ascii_alphanumeric() {
            i += 1;
        }
        while j < b.len() && !b[j].is_ascii_alphanumeric() {
            j += 1;
        }

        if i >= a.len() || j >= b.len() {
            break;
        }

        // libalpm compares how many separators each side consumed. This is
        // what makes `1.0~rc1` newer than `1.0rc1` while `1.0 < 1.0.` holds.
        let separators_a = i - ptr_a;
        let separators_b = j - ptr_b;
        if separators_a != separators_b {
            return separators_a.cmp(&separators_b);
        }

        let numeric = a[i].is_ascii_digit();
        let start_a = i;
        let start_b = j;
        if numeric {
            while i < a.len() && a[i].is_ascii_digit() {
                i += 1;
            }
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
        } else {
            while i < a.len() && a[i].is_ascii_alphabetic() {
                i += 1;
            }
            while j < b.len() && b[j].is_ascii_alphabetic() {
                j += 1;
            }
        }

        if start_a == i {
            return Ordering::Less;
        }
        if start_b == j {
            return if numeric {
                Ordering::Greater
            } else {
                Ordering::Less
            };
        }

        let segment_a = &a[start_a..i];
        let segment_b = &b[start_b..j];

        if numeric {
            let first_a = segment_a
                .iter()
                .position(|&byte| byte != b'0')
                .unwrap_or(segment_a.len());
            let first_b = segment_b
                .iter()
                .position(|&byte| byte != b'0')
                .unwrap_or(segment_b.len());
            let left = &segment_a[first_a..];
            let right = &segment_b[first_b..];
            match left.len().cmp(&right.len()) {
                Ordering::Equal => {}
                other => return other,
            }
            match left.cmp(right) {
                Ordering::Equal => {}
                other => return other,
            }
        } else {
            match segment_a.cmp(segment_b) {
                Ordering::Equal => {}
                other => return other,
            }
        }

        ptr_a = i;
        ptr_b = j;
    }

    let a_done = i >= a.len();
    let b_done = j >= b.len();
    if a_done && b_done {
        return Ordering::Equal;
    }

    // A remaining alpha segment never beats an empty string.
    let a_alpha = !a_done && a[i].is_ascii_alphabetic();
    let b_alpha = !b_done && b[j].is_ascii_alphabetic();
    if (a_done && !b_alpha) || a_alpha {
        Ordering::Less
    } else {
        Ordering::Greater
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Void/XBPS (Dewey) version comparison
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Default)]
struct DeweyVersion {
    values: Vec<i64>,
    revision: i64,
}

fn dewey_modifier(text: &[u8]) -> Option<(i64, usize)> {
    const MODIFIERS: &[(&[u8], i64)] = &[
        (b"alpha", -3),
        (b"beta", -2),
        (b"pre", -1),
        (b"rc", -1),
        (b"pl", 0),
        (b".", 0),
    ];
    for (word, value) in MODIFIERS {
        if text.len() >= word.len() && text[..word.len()].eq_ignore_ascii_case(word) {
            return Some((*value, word.len()));
        }
    }
    None
}

/// Port of NetBSD dewey's `mkcomponent()`.
fn dewey_component(text: &[u8], version: &mut DeweyVersion) -> usize {
    if text.is_empty() {
        return 0;
    }
    if text[0].is_ascii_digit() {
        let mut value = 0i64;
        let mut index = 0usize;
        while index < text.len() && text[index].is_ascii_digit() {
            value = value * 10 + (text[index] - b'0') as i64;
            index += 1;
        }
        version.values.push(value);
        return index;
    }
    if let Some((value, length)) = dewey_modifier(text) {
        version.values.push(value);
        return length;
    }
    if text[0] == b'_' {
        let mut value = 0i64;
        let mut index = 1usize;
        while index < text.len() && text[index].is_ascii_digit() {
            value = value * 10 + (text[index] - b'0') as i64;
            index += 1;
        }
        version.revision = value;
        return index;
    }
    if text[0].is_ascii_alphabetic() {
        version.values.push(0);
        let letter = text[0].to_ascii_lowercase();
        version.values.push((letter - b'a') as i64 + 1);
        return 1;
    }
    1
}

/// Port of libxbps' `xbps_cmpver()` (NetBSD dewey comparison). Version
/// components are compared as a zero-padded integer vector, then the revision
/// after the final `_` is compared.
pub fn xbps_compare(a: &str, b: &str) -> Ordering {
    let mut left = DeweyVersion::default();
    let mut right = DeweyVersion::default();

    let left_bytes = a.as_bytes();
    let mut index = 0usize;
    while index < left_bytes.len() {
        index += dewey_component(&left_bytes[index..], &mut left);
    }
    let right_bytes = b.as_bytes();
    index = 0;
    while index < right_bytes.len() {
        index += dewey_component(&right_bytes[index..], &mut right);
    }

    let count = left.values.len().max(right.values.len());
    for component in 0..count {
        let l = left.values.get(component).copied().unwrap_or(0);
        let r = right.values.get(component).copied().unwrap_or(0);
        match l.cmp(&r) {
            Ordering::Equal => {}
            other => return other,
        }
    }
    left.revision.cmp(&right.revision)
}

// ─────────────────────────────────────────────────────────────────────────────
// Alpine/apk version comparison
// ─────────────────────────────────────────────────────────────────────────────

const TOKEN_INITIAL_DIGIT: u8 = 0;
const TOKEN_DIGIT: u8 = 1;
const TOKEN_LETTER: u8 = 2;
const TOKEN_SUFFIX: u8 = 3;
const TOKEN_SUFFIX_NO: u8 = 4;
const TOKEN_COMMIT_HASH: u8 = 5;
const TOKEN_REVISION_NO: u8 = 6;
const TOKEN_END: u8 = 7;
const TOKEN_INVALID: u8 = 8;

const SUFFIX_INVALID: i32 = 0;
const SUFFIX_ALPHA: i32 = 1;
const SUFFIX_BETA: i32 = 2;
const SUFFIX_PRE: i32 = 3;
const SUFFIX_RC: i32 = 4;
const SUFFIX_NONE: i32 = 5;
const SUFFIX_CVS: i32 = 6;
const SUFFIX_SVN: i32 = 7;
const SUFFIX_GIT: i32 = 8;
const SUFFIX_HG: i32 = 9;
const SUFFIX_P: i32 = 10;

#[derive(Clone, Copy, Default)]
struct ApkToken<'a> {
    token: u8,
    suffix: i32,
    number: u64,
    value: &'a str,
}

/// Cursor over an Alpine version string. This mirrors `token_first()` /
/// `token_next()` in apk-tools' `src/version.c`; the ordering rules are subtle
/// (`_alpha`, `_p`, `~hash`, `-r`), so maintainer scripts that compare versions
/// need an exact implementation rather than a generic "natural sort".
struct ApkParser<'a> {
    text: &'a str,
    pos: usize,
}

impl<'a> ApkParser<'a> {
    fn new(text: &'a str) -> Self {
        Self { text, pos: 0 }
    }

    fn byte(&self) -> Option<u8> {
        self.text.as_bytes().get(self.pos).copied()
    }

    fn digits(&mut self, token: &mut ApkToken<'a>) {
        let start = self.pos;
        while self.byte().is_some_and(|byte| byte.is_ascii_digit()) {
            self.pos += 1;
        }
        token.value = &self.text[start..self.pos];
        token.number = token.value.parse::<u64>().unwrap_or(u64::MAX);
        if token.value.is_empty() {
            token.token = TOKEN_INVALID;
        }
    }

    fn number_token(&mut self, token: &mut ApkToken<'a>) {
        match token.token {
            TOKEN_INITIAL_DIGIT | TOKEN_DIGIT => token.token = TOKEN_DIGIT,
            TOKEN_SUFFIX => token.token = TOKEN_SUFFIX_NO,
            _ => {
                token.token = TOKEN_INVALID;
                return;
            }
        }
        self.digits(token);
    }

    fn first(&mut self) -> ApkToken<'a> {
        let mut token = ApkToken {
            token: TOKEN_INITIAL_DIGIT,
            ..ApkToken::default()
        };
        self.digits(&mut token);
        token
    }

    fn next(&mut self, token: &mut ApkToken<'a>) {
        let Some(byte) = self.byte() else {
            token.token = TOKEN_END;
            return;
        };

        match byte {
            b'a'..=b'z' => {
                if token.token > TOKEN_DIGIT {
                    token.token = TOKEN_INVALID;
                    return;
                }
                token.value = &self.text[self.pos..self.pos + 1];
                token.token = TOKEN_LETTER;
                self.pos += 1;
            }
            b'.' => {
                if token.token > TOKEN_DIGIT {
                    token.token = TOKEN_INVALID;
                    return;
                }
                self.pos += 1;
                self.number_token(token);
            }
            b'0'..=b'9' => self.number_token(token),
            b'_' => {
                if token.token > TOKEN_SUFFIX_NO {
                    token.token = TOKEN_INVALID;
                    return;
                }
                self.pos += 1;
                let start = self.pos;
                while self.byte().is_some_and(|byte| byte.is_ascii_lowercase()) {
                    self.pos += 1;
                }
                token.value = &self.text[start..self.pos];
                token.suffix = apk_suffix_value(token.value);
                token.token = if token.suffix == SUFFIX_INVALID {
                    TOKEN_INVALID
                } else {
                    TOKEN_SUFFIX
                };
            }
            b'~' => {
                if token.token >= TOKEN_COMMIT_HASH {
                    token.token = TOKEN_INVALID;
                    return;
                }
                self.pos += 1;
                let start = self.pos;
                while self.byte().is_some_and(|byte| byte.is_ascii_hexdigit()) {
                    self.pos += 1;
                }
                token.value = &self.text[start..self.pos];
                token.token = if token.value.is_empty() {
                    TOKEN_INVALID
                } else {
                    TOKEN_COMMIT_HASH
                };
            }
            b'-' => {
                if token.token >= TOKEN_REVISION_NO || !self.text[self.pos..].starts_with("-r") {
                    token.token = TOKEN_INVALID;
                    return;
                }
                self.pos += 2;
                token.token = TOKEN_REVISION_NO;
                self.digits(token);
            }
            _ => token.token = TOKEN_INVALID,
        }
    }
}

fn apk_suffix_value(value: &str) -> i32 {
    if value.is_empty() {
        return SUFFIX_INVALID;
    }
    let (suffix, literal) = match value.as_bytes()[0] {
        b'a' => (SUFFIX_ALPHA, "alpha"),
        b'b' => (SUFFIX_BETA, "beta"),
        b'c' => (SUFFIX_CVS, "cvs"),
        b'g' => (SUFFIX_GIT, "git"),
        b'h' => (SUFFIX_HG, "hg"),
        b'p' => {
            if value.len() > 1 {
                (SUFFIX_PRE, "pre")
            } else {
                (SUFFIX_P, "p")
            }
        }
        b'r' => (SUFFIX_RC, "rc"),
        b's' => (SUFFIX_SVN, "svn"),
        _ => return SUFFIX_INVALID,
    };
    if value == literal {
        suffix
    } else {
        SUFFIX_INVALID
    }
}

fn apk_token_cmp(a: &ApkToken<'_>, b: &ApkToken<'_>) -> Ordering {
    match a.token {
        TOKEN_DIGIT => {
            // A leading zero switches to Gentoo-style raw string comparison.
            if a.value.starts_with('0') || b.value.starts_with('0') {
                a.value.as_bytes().cmp(b.value.as_bytes())
            } else {
                a.number.cmp(&b.number)
            }
        }
        TOKEN_INITIAL_DIGIT | TOKEN_SUFFIX_NO | TOKEN_REVISION_NO => a.number.cmp(&b.number),
        TOKEN_LETTER => a.value.as_bytes()[0].cmp(&b.value.as_bytes()[0]),
        TOKEN_SUFFIX => a.suffix.cmp(&b.suffix),
        _ => a.value.as_bytes().cmp(b.value.as_bytes()),
    }
}

/// Port of apk-tools' `apk_version_validate()`.
pub fn apk_version_valid(text: &str) -> bool {
    let mut parser = ApkParser::new(text);
    let mut token = parser.first();
    while token.token < TOKEN_END {
        parser.next(&mut token);
    }
    token.token == TOKEN_END
}

/// Port of apk-tools' `apk_version_compare()`. Returns `None` for versions that
/// apk would reject.
pub fn apk_compare(a: &str, b: &str) -> Option<Ordering> {
    if !apk_version_valid(a) || !apk_version_valid(b) {
        return None;
    }

    let mut left = ApkParser::new(a);
    let mut right = ApkParser::new(b);
    let mut ta = left.first();
    let mut tb = right.first();

    while ta.token == tb.token && ta.token < TOKEN_END {
        let ordering = apk_token_cmp(&ta, &tb);
        if ordering != Ordering::Equal {
            return Some(ordering);
        }
        left.next(&mut ta);
        right.next(&mut tb);
    }

    if ta.token == tb.token {
        return Some(Ordering::Equal);
    }
    // A pre-release suffix sorts before the version without it.
    if ta.token == TOKEN_SUFFIX && ta.suffix < SUFFIX_NONE {
        return Some(Ordering::Less);
    }
    if tb.token == TOKEN_SUFFIX && tb.suffix < SUFFIX_NONE {
        return Some(Ordering::Greater);
    }
    match ta.token.cmp(&tb.token) {
        Ordering::Greater => Some(Ordering::Less),
        Ordering::Less => Some(Ordering::Greater),
        Ordering::Equal => Some(Ordering::Equal),
    }
}

pub fn compare(a: &str, b: &str) -> Option<Ordering> {
    let a = DebianVersion::parse(a)?;
    let b = DebianVersion::parse(b)?;

    match a.epoch.cmp(&b.epoch) {
        Ordering::Equal => {}
        other => return Some(other),
    }

    match verrevcmp(&a.upstream, &b.upstream) {
        Ordering::Equal => {}
        other => return Some(other),
    }

    Some(verrevcmp(&a.revision, &b.revision))
}

/// Operators accepted by `dpkg --compare-versions`.
pub fn matches(a: &str, op: &str, b: &str) -> Option<bool> {
    let ordering = compare(a, b)?;
    let result = match op {
        "lt" | "lt-nl" => ordering == Ordering::Less,
        "le" | "le-nl" => ordering != Ordering::Greater,
        "eq" => ordering == Ordering::Equal,
        "ne" => ordering != Ordering::Equal,
        "ge" | "ge-nl" => ordering != Ordering::Less,
        "gt" | "gt-nl" => ordering == Ordering::Greater,
        _ => return None,
    };
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cmp::Ordering;

    #[test]
    fn basic_ordering() {
        assert_eq!(compare("1.0", "1.0"), Some(Ordering::Equal));
        assert_eq!(compare("1.0", "1.1"), Some(Ordering::Less));
        assert_eq!(compare("1.10", "1.9"), Some(Ordering::Greater));
        assert_eq!(
            compare("2.40.4+dfsg-1", "2.40.4+dfsg-2"),
            Some(Ordering::Less)
        );
        assert_eq!(compare("1:1.0", "2.0"), Some(Ordering::Greater));
    }

    #[test]
    fn tilde_sorts_before_everything() {
        assert_eq!(compare("1.0~rc1", "1.0"), Some(Ordering::Less));
        assert_eq!(compare("1.0~~", "1.0~"), Some(Ordering::Less));
        assert_eq!(compare("1.0~", "1.0~a"), Some(Ordering::Less));
    }

    #[test]
    fn missing_revision_equals_zero() {
        assert_eq!(compare("1.0", "1.0-0"), Some(Ordering::Equal));
        assert_eq!(compare("1.0-1", "1.0"), Some(Ordering::Greater));
    }

    #[test]
    fn letters_sort_before_punctuation() {
        assert_eq!(compare("1.0a", "1.0+"), Some(Ordering::Less));
        assert_eq!(compare("1.0+", "1.0."), Some(Ordering::Less));
    }

    #[test]
    fn invalid_versions_are_rejected() {
        assert!(compare("", "1.0").is_none());
        assert!(compare("1.0", "x:1.0").is_none());
        assert!(compare("1.0", "1:2:3").is_none());
    }

    #[test]
    fn operators() {
        assert_eq!(matches("1.0", "lt", "2.0"), Some(true));
        assert_eq!(matches("1.0", "le", "1.0"), Some(true));
        assert_eq!(matches("1.0", "eq", "1.0"), Some(true));
        assert_eq!(matches("1.0", "ne", "1.0"), Some(false));
        assert_eq!(matches("1.0", "ge", "1.0"), Some(true));
        assert_eq!(matches("1.0", "gt", "2.0"), Some(false));
        assert_eq!(matches("1.0", "lt-nl", "2.0"), Some(true));
        assert_eq!(matches("1.0", "wat", "2.0"), None);
    }

    #[test]
    fn arch_versions_match_pacman() {
        let cases = [
            ("1.0", "1.0", Ordering::Equal),
            ("1.0", "1.0-1", Ordering::Equal),
            ("1.0-1", "1.0-2", Ordering::Less),
            ("1.0~rc1", "1.0", Ordering::Greater),
            ("1.0~~", "1.0~", Ordering::Equal),
            ("1.0a", "1.0", Ordering::Less),
            ("1.0", "1.0a", Ordering::Greater),
            ("01", "1", Ordering::Equal),
            ("1:1.0", "2.0", Ordering::Greater),
            ("2.0", "1:1.0", Ordering::Less),
            ("1.0.0", "1.0", Ordering::Greater),
            ("1.0-1", "1.0-1.1", Ordering::Less),
            ("1.0_1", "1.0.1", Ordering::Equal),
            (
                "2.44+r78+gfcfb867c58ab-1",
                "2.44+r78+gfcfb867c58ab-2",
                Ordering::Less,
            ),
            ("1.0rc1", "1.0", Ordering::Less),
            ("1.10", "1.9", Ordering::Greater),
            ("1.0", "1.0.", Ordering::Less),
            ("1.0.", "1.0", Ordering::Greater),
            ("1.0~rc1", "1.0rc1", Ordering::Greater),
            ("1.0~rc1", "1.0~", Ordering::Less),
            ("1.0~", "1.0~rc1", Ordering::Greater),
            ("1.0a1", "1.0a", Ordering::Greater),
            ("1.0a.1", "1.0a", Ordering::Greater),
        ];
        for (a, b, expected) in cases {
            assert_eq!(arch_vercmp(a, b), expected, "vercmp {a} {b}");
            assert_eq!(arch_vercmp(b, a), expected.reverse(), "vercmp {b} {a}");
        }
    }

    #[test]
    fn apk_versions_match_apk() {
        // Values verified against `apk version -t` from apk-tools 3.0.10.
        let cases = [
            ("1.0", "1.0", Ordering::Equal),
            ("1.0", "1.1", Ordering::Less),
            ("1.0-r0", "1.0-r1", Ordering::Less),
            ("1.0_alpha", "1.0", Ordering::Less),
            ("1.0_rc1", "1.0", Ordering::Less),
            ("1.0", "1.0_p1", Ordering::Less),
            ("1.0_alpha1", "1.0_alpha2", Ordering::Less),
            ("1.0a", "1.0", Ordering::Greater),
            ("1.0", "1.0a", Ordering::Less),
            ("1.0-r0", "1.0", Ordering::Greater),
            ("1.0.0", "1.0", Ordering::Greater),
            ("1.0_alpha", "1.0_beta", Ordering::Less),
            ("1.0_pre", "1.0_rc", Ordering::Less),
            ("1.0_cvs", "1.0_svn", Ordering::Less),
            ("1.0_git", "1.0_hg", Ordering::Less),
            ("1.0_p", "1.0_git", Ordering::Greater),
            ("1.0.1", "1.0", Ordering::Greater),
            ("1.0a", "1.0b", Ordering::Less),
            ("1.0z", "1.0a", Ordering::Greater),
            ("1.0_p1", "1.0", Ordering::Greater),
            ("1.0~abc", "1.0", Ordering::Greater),
            ("1.0-r0", "1.0-r00", Ordering::Equal),
            ("01.0", "1.0", Ordering::Equal),
            ("1.0_p0", "1.0", Ordering::Greater),
            ("1.0_alpha", "1.0_alpha0", Ordering::Less),
            ("1.0-r2", "1.0-r10", Ordering::Less),
        ];
        for (a, b, expected) in cases {
            assert_eq!(apk_compare(a, b), Some(expected), "apk version -t {a} {b}");
            assert_eq!(
                apk_compare(b, a),
                Some(expected.reverse()),
                "apk version -t {b} {a}"
            );
        }
    }

    #[test]
    fn apk_version_validation_matches_apk() {
        for valid in [
            "1.0",
            "1.0-r0",
            "1.0_alpha1",
            "1.0_p2",
            "1.0~abc123",
            "0",
            "1.0.1.2a",
        ] {
            assert!(apk_version_valid(valid), "{valid} should be valid");
        }
        for invalid in ["", "1.0_", "1.0-x", "1.0-r", "1.0~", "1.0_foo", "1.0-1"] {
            assert!(!apk_version_valid(invalid), "{invalid} should be invalid");
        }
    }

    #[test]
    fn xbps_versions_match_dewey() {
        // Values mirror libxbps' tests/xbps/libxbps/cmpver cases.
        let cases = [
            ("1.0", "1.0", Ordering::Equal),
            ("1.0", "1.1", Ordering::Less),
            ("1.10", "1.9", Ordering::Greater),
            ("1.0_1", "1.0_2", Ordering::Less),
            ("1.0_1", "1.0", Ordering::Greater),
            ("1.0a", "1.0", Ordering::Greater),
            ("1.0a", "1.0b", Ordering::Less),
            ("1.0alpha1", "1.0", Ordering::Less),
            ("1.0rc1", "1.0", Ordering::Less),
            ("1.0pre1", "1.0rc1", Ordering::Equal),
            ("1.0pl1", "1.0", Ordering::Greater),
            ("1.0.1", "1.0", Ordering::Greater),
            ("1.0.0", "1.0", Ordering::Equal),
            ("2.0", "10.0", Ordering::Less),
            ("1.0beta", "1.0alpha", Ordering::Greater),
            ("1.0_1", "1.0_10", Ordering::Less),
            ("1.0_1", "1.0_01", Ordering::Equal),
        ];
        for (a, b, expected) in cases {
            assert_eq!(xbps_compare(a, b), expected, "xbps cmpver {a} {b}");
            assert_eq!(
                xbps_compare(b, a),
                expected.reverse(),
                "xbps cmpver {b} {a}"
            );
        }
    }
}
