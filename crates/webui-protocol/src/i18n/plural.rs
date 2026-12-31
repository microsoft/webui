// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! CLDR cardinal rules restricted to unscaled nonnegative integers (v=f=t=e=0).
//! Resolve once per locale, not once per rendered item. The integer profile is
//! checked against Intl.PluralRules in the cross-engine verification suite.

/// A resolved integer plural selector, independent of the selected message.
#[derive(Clone, Copy, Debug)]
pub struct CardinalRules(fn(u64) -> &'static str);

impl CardinalRules {
    /// Resolve the cardinal rules for a language tag. Unknown languages have
    /// no implicit English fallback.
    #[must_use]
    pub fn for_locale(locale: &str) -> Option<Self> {
        let mut subtags = locale.split('-');
        let lang = subtags.next()?;
        if !(2..=3).contains(&lang.len()) || !lang.is_ascii() {
            return None;
        }
        let mut bytes = [0; 3];
        let code = bytes.get_mut(..lang.len())?;
        code.copy_from_slice(lang.as_bytes());
        code.make_ascii_lowercase();
        let language = std::str::from_utf8(code).ok()?;
        let select = match language {
            "ar" | "ars" => arabic,
            "be" | "ru" | "uk" => east_slavic,
            "bs" | "hr" | "sr" | "sh" => south_slavic,
            "br" => breton,
            "cs" | "sk" => czech,
            "cy" => welsh,
            "fil" | "ceb" | "tl" => filipino,
            "ga" => irish,
            "gd" => gaelic,
            "gv" => manx,
            "is" | "mk" => icelandic,
            "lt" => lithuanian,
            "lv" | "prg" => latvian,
            "mt" => maltese,
            "pl" => polish,
            "ro" | "mo" => romanian,
            "shi" => shilha,
            "sl" | "dsb" | "hsb" => slovenian,
            "tzm" => tamazight,
            "pt" if subtags
                .next()
                .is_some_and(|region| region.eq_ignore_ascii_case("PT")) =>
            {
                romance
            }
            "ca" | "es" | "it" | "lld" | "scn" | "vec" => romance,
            "fr" | "pt" => french,
            "cv" | "ksh" | "lag" | "blo" => zero_one,
            "he" | "iw" | "iu" | "se" | "sma" | "smi" | "smj" | "smn" | "sms" | "naq" | "sat" => {
                one_two
            }
            "ak" | "am" | "as" | "bn" | "fa" | "ff" | "gu" | "hi" | "hy" | "kn" | "ln" | "mg"
            | "pa" | "si" | "ti" | "wa" | "zu" | "bho" | "csw" | "doi" | "guw" | "kab" | "kok"
            | "nso" | "pcm" => zero_or_one,
            "bm" | "bo" | "dz" | "id" | "in" | "ig" | "ii" | "ja" | "jv" | "km" | "ko" | "lo"
            | "ms" | "my" | "sg" | "su" | "th" | "to" | "vi" | "wo" | "yo" | "zh" | "hnj"
            | "jbo" | "kde" | "kea" | "lkt" | "nqo" | "osa" | "sah" | "ses" | "tpi" | "yue" => {
                other
            }
            "af" | "an" | "az" | "bg" | "ce" | "da" | "de" | "dv" | "ee" | "el" | "en" | "eo"
            | "et" | "eu" | "fi" | "fo" | "fy" | "gl" | "ha" | "hu" | "ia" | "ie" | "io" | "yi"
            | "ka" | "kk" | "kl" | "ks" | "ku" | "ky" | "lb" | "lg" | "ml" | "mn" | "mr" | "nb"
            | "nd" | "ne" | "nl" | "nn" | "no" | "nr" | "ny" | "om" | "or" | "os" | "ps" | "rm"
            | "sc" | "sd" | "sn" | "so" | "sq" | "ss" | "st" | "sv" | "sw" | "ta" | "te" | "tk"
            | "tn" | "tr" | "ts" | "ug" | "ur" | "uz" | "ve" | "vo" | "xh" | "asa" | "ast"
            | "bal" | "bem" | "bez" | "brx" | "cgg" | "chr" | "ckb" | "syr" | "fur" | "gsw"
            | "haw" | "jgo" | "jmc" | "kaj" | "kcg" | "kkj" | "ksb" | "lij" | "mas" | "mgo"
            | "nah" | "nnh" | "nyn" | "pap" | "rof" | "rwk" | "saq" | "sdh" | "seh" | "ssy"
            | "teo" | "tig" | "vun" | "wae" | "xog" => singular,
            _ => return None,
        };
        Some(Self(select))
    }

    /// Select the CLDR category after checking any exact-number arms.
    #[must_use]
    pub fn select(self, n: u64) -> &'static str {
        (self.0)(n)
    }
}

/// Select a cardinal category for an integer in the portable JS number range.
#[must_use]
pub fn cardinal(locale: &str, count: u64) -> Option<&'static str> {
    if count > super::MAX_COUNT {
        return None;
    }
    Some(CardinalRules::for_locale(locale)?.select(count))
}

fn other(_: u64) -> &'static str {
    "other"
}

fn singular(n: u64) -> &'static str {
    if n == 1 {
        "one"
    } else {
        "other"
    }
}

fn zero_or_one(n: u64) -> &'static str {
    if n <= 1 {
        "one"
    } else {
        "other"
    }
}

fn zero_one(n: u64) -> &'static str {
    if n == 0 {
        "zero"
    } else {
        singular(n)
    }
}

fn one_two(n: u64) -> &'static str {
    if n == 2 {
        "two"
    } else {
        singular(n)
    }
}

fn romance(n: u64) -> &'static str {
    if n != 0 && n.is_multiple_of(1_000_000) {
        "many"
    } else {
        singular(n)
    }
}

fn french(n: u64) -> &'static str {
    if n == 0 {
        "one"
    } else {
        romance(n)
    }
}

fn arabic(n: u64) -> &'static str {
    match n {
        0 => "zero",
        1 => "one",
        2 => "two",
        _ => match n % 100 {
            3..=10 => "few",
            11..=99 => "many",
            _ => "other",
        },
    }
}

fn slavic(n: u64, singular: bool, rest: &'static str) -> &'static str {
    match (n % 10, n % 100) {
        (_, 11..=14) => rest,
        (1, _) if singular || n == 1 => "one",
        (2..=4, _) => "few",
        _ => rest,
    }
}

fn east_slavic(n: u64) -> &'static str {
    slavic(n, true, "many")
}

fn south_slavic(n: u64) -> &'static str {
    slavic(n, true, "other")
}

fn polish(n: u64) -> &'static str {
    slavic(n, false, "many")
}

fn czech(n: u64) -> &'static str {
    if (2..=4).contains(&n) {
        "few"
    } else {
        singular(n)
    }
}

fn slovenian(n: u64) -> &'static str {
    match n % 100 {
        1 => "one",
        2 => "two",
        3..=4 => "few",
        _ => "other",
    }
}

fn latvian(n: u64) -> &'static str {
    match (n % 10, n % 100) {
        (0, _) | (_, 11..=19) => "zero",
        (1, _) => "one",
        _ => "other",
    }
}

fn lithuanian(n: u64) -> &'static str {
    match (n % 10, n % 100) {
        (0, _) | (_, 11..=19) => "other",
        (1, _) => "one",
        _ => "few",
    }
}

fn romanian(n: u64) -> &'static str {
    if n != 1 && (n == 0 || (1..=19).contains(&(n % 100))) {
        "few"
    } else {
        singular(n)
    }
}

fn icelandic(n: u64) -> &'static str {
    if n % 10 == 1 && n % 100 != 11 {
        "one"
    } else {
        "other"
    }
}

fn welsh(n: u64) -> &'static str {
    match n {
        0 => "zero",
        3 => "few",
        6 => "many",
        _ => one_two(n),
    }
}

fn irish(n: u64) -> &'static str {
    match n {
        3..=6 => "few",
        7..=10 => "many",
        _ => one_two(n),
    }
}

fn gaelic(n: u64) -> &'static str {
    match n {
        1 | 11 => "one",
        2 | 12 => "two",
        3..=10 | 13..=19 => "few",
        _ => "other",
    }
}

fn manx(n: u64) -> &'static str {
    if n.is_multiple_of(20) {
        "few"
    } else {
        one_two(n % 10)
    }
}

fn breton(n: u64) -> &'static str {
    match (n % 10, n % 100) {
        (1, 11 | 71 | 91) | (2, 12 | 72 | 92) => "other",
        (1, _) => "one",
        (2, _) => "two",
        (3 | 4 | 9, 10..=19 | 70..=79 | 90..=99) => "other",
        (3 | 4 | 9, _) => "few",
        _ if n != 0 && n.is_multiple_of(1_000_000) => "many",
        _ => "other",
    }
}

fn maltese(n: u64) -> &'static str {
    match n % 100 {
        3..=10 => "few",
        11..=19 => "many",
        _ if n == 0 => "few",
        _ => one_two(n),
    }
}

fn filipino(n: u64) -> &'static str {
    if matches!(n % 10, 4 | 6 | 9) {
        "other"
    } else {
        "one"
    }
}

fn shilha(n: u64) -> &'static str {
    if (2..=10).contains(&n) {
        "few"
    } else {
        zero_or_one(n)
    }
}

fn tamazight(n: u64) -> &'static str {
    if (11..=99).contains(&n) {
        "one"
    } else {
        zero_or_one(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_region_and_category_are_distinct() {
        assert_eq!(cardinal("pt-BR", 0), Some("one"));
        assert_eq!(cardinal("pt-PT", 0), Some("other"));
        assert_eq!(cardinal("ru-RU", 21), Some("one"));
        assert_eq!(cardinal("pl", 21), Some("many"));
        assert_eq!(cardinal("ar", 102), Some("other"));
        assert_eq!(cardinal("ar", 103), Some("few"));
        assert_eq!(cardinal("ja", 1), Some("other"));
        assert_eq!(cardinal("en", super::super::MAX_COUNT + 1), None);
        assert_eq!(cardinal("zz", 1), None);
    }
}
