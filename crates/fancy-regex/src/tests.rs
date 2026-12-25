use super::*;

/// The match and its groups as text. `-` is a group that took no part.
fn find(pattern: &str, text: &str, from: usize) -> String {
    let regex = Regex::new(pattern).unwrap_or_else(|error| panic!("{pattern}: {error}"));
    match regex.captures_from_pos(text, from).unwrap() {
        None => "nothing".to_owned(),
        Some(found) => (0..found.len())
            .map(|i| match found.get(i) {
                Some(m) => format!("{}:{}", m.start(), &text[m.start()..m.end()]),
                None => "-".to_owned(),
            })
            .collect::<Vec<_>>()
            .join(" "),
    }
}

fn check(cases: &[(&str, &str, &str)]) {
    for (pattern, text, expected) in cases {
        assert_eq!(&find(pattern, text, 0), expected, "{pattern} in {text:?}");
    }
}

#[test]
fn text_and_sets() {
    check(&[
        ("lo", "hello", "3:lo"),
        ("x", "hello", "nothing"),
        ("", "abc", "0:"),
        ("[a-c]+", "xxabcabd", "2:abcab"),
        ("[^a-c]", "abcd", "3:d"),
        (r"[\w&&[^\d]]+", "12ab3", "2:ab"),
        ("[]a]+", "x]a]", "1:]a]"),
        (r"[\]\-a]+", "x-]a", "1:-]a"),
        (r"\p{Lu}\p{L}*", "der Übergang", "4:Übergang"),
        (r"\h+", "xyz1Fg", "3:1F"),
        (r"\x41\u0042\x{43}", "ABC", "0:ABC"),
        (".+", "ab\ncd", "0:ab"),
        ("(?s:.)+", "ab\ncd", "0:ab\ncd"),
        ("a{b", "a{b", "0:a{b"),
        (r"\<\>", "a<>", "1:<>"),
    ]);
}

#[test]
fn loops() {
    check(&[
        ("a*b", "aaab", "0:aaab"),
        ("a+a", "aaa", "0:aaa"),
        ("a++a", "aaa", "nothing"),
        ("a+?", "aaa", "0:a"),
        ("<.*>", "<a><b>", "0:<a><b>"),
        ("<.*?>", "<a><b>", "0:<a>"),
        ("a{2,3}", "aaaa", "0:aaa"),
        ("a{2}", "aaaa", "0:aa"),
        ("a{,2}b", "aaab", "1:aab"),
        ("(ab){2,}", "xababab", "1:ababab 5:ab"),
        ("(?:ab|a)*c", "abaabc", "0:abaabc"),
        ("(a*)*b", "aab", "0:aab 2:"),
        ("(?:a?)*?b", "aab", "0:aab"),
        ("é*x", "éééx", "0:éééx"),
        ("[é-ü]*ü", "éüüx", "0:éüü"),
    ]);
}

#[test]
fn alternatives_keep_their_order() {
    check(&[
        ("a|ab", "ab", "0:a"),
        ("ab|a", "ab", "0:ab"),
        ("(?:a|ab)(c)", "abc", "0:abc 2:c"),
        ("(?:for|foreach|fn|if)\\b", "foreach", "0:foreach"),
        ("(?:in|int|interface)", "interface", "0:in"),
        ("(?:in|int|interface)\\b", "interface", "0:interface"),
        ("(?:b|[a-c]d|bd|a)", "bd", "0:b"),
        ("(?i:select|set|KEY)", "x SeT", "2:SeT"),
        ("(?i:key)", "\u{212a}ey", "0:\u{212a}ey"),
        ("|a", "a", "0:"),
        ("(?:x|)y", "y", "0:y"),
    ]);
}

#[test]
fn places_and_looks() {
    check(&[
        (r"\bfoo\b", "afoo foo", "5:foo"),
        (r"\Boo", "oo foo", "4:oo"),
        ("^b", "ab", "nothing"),
        ("(?m:^)b", "a\nb", "2:b"),
        ("a(?m:$)", "a\n", "0:a"),
        ("a$", "a\n", "nothing"),
        (r"a\z", "aba", "2:a"),
        ("a(?=b)", "acab", "2:a"),
        ("a(?!b)", "abac", "2:a"),
        ("(?<=a)b", "bab", "2:b"),
        ("(?<!a)b", "abb", "2:b"),
        ("(?<!else|new|=)x", "else=x newx ax", "13:x"),
        ("(?<=é)b", "béb", "3:b"),
        ("(?=(a+))a*b\\1", "aabaa", "0:aabaa 0:aa"),
        ("(?>a+)b", "aab", "0:aab"),
        ("(?>a|ab)c", "abc", "nothing"),
    ]);
}

#[test]
fn groups_follow_the_way_that_matched() {
    check(&[
        ("(a)|(b)", "b", "0:b - 0:b"),
        ("(a+)(b+)?", "aac", "0:aa 0:aa -"),
        ("(?:(a)|b)*", "ab", "0:ab 0:a"),
        ("(a)?ab", "ab", "0:ab -"),
        ("(['\"]).*?\\1", "x 'a\"b' y", "2:'a\"b' 2:'"),
        ("(?i:(ab)\\1)", "abAB", "0:abAB 0:ab"),
    ]);
}

#[test]
fn flags() {
    check(&[
        ("(?i)abc", "ABC", "0:ABC"),
        ("(?i:a)b", "Ab AB", "0:Ab"),
        ("((?i)a)b", "AB Ab", "3:Ab 3:A"),
        ("(?x) a # one\n b", "ab", "0:ab"),
        ("(?x: a [ ] b )", "a b", "0:a b"),
        ("a(?#not \\) this)b", "ab", "0:ab"),
        ("(?i)[a-c]+É", "xABé", "1:ABé"),
    ]);
}

#[test]
fn searches_on_from_a_position() {
    assert_eq!(find("a", "aba", 1), "2:a");
    assert_eq!(find("^a", "aa", 1), "nothing");
    assert_eq!(find(r"\bb", "ab b", 1), "3:b");
    assert_eq!(find("(?<=a)b", "ab", 1), "1:b");
    assert_eq!(find("$", "ab", 1), "2:");
}

#[test]
fn wrong_patterns_are_refused() {
    for pattern in [
        "(",
        ")",
        "[a",
        "a**",
        "*",
        r"\",
        r"\1",
        "(?<=a*)b",
        "a{3,2}",
        r"\p{Nope}",
    ] {
        assert!(Regex::new(pattern).is_err(), "{pattern}");
    }
    let deep = "(".repeat(10_000) + &")".repeat(10_000);
    assert!(Regex::new(&deep).is_err());
}

#[test]
fn loops_inside_loops_end_soon() {
    let text = "a".repeat(300) + "c";
    for pattern in [
        "(?:a|a|a)*b",
        "(?:a+)+b",
        "(?:a*?a)*b",
        "(?=(?:a+)+b)",
        "(?:(?=a+)a+)+b",
    ] {
        let regex = Regex::new(pattern).unwrap();
        assert_eq!(regex.is_match(&text), Ok(false), "{pattern}");
        assert_eq!(regex.is_match("aab"), Ok(true), "{pattern}");
    }
    // The same way in must still be open after a look-around succeeded there.
    let regex = Regex::new("(?:(?:a+)+(?=(?:c|c)+))+d|c$").unwrap();
    assert_eq!(regex.is_match(&text), Ok(true));
}

#[test]
fn gives_up_instead_of_hanging() {
    // What a group matched changes what the rest does, so nothing can be remembered.
    let regex = Regex::new(r"(a)(?:a|a|a)*\1b").unwrap();
    assert_eq!(regex.is_match(&"a".repeat(200)), Err(Error::TooManySteps));
    // The next search starts clean.
    assert_eq!(regex.is_match("aaab"), Ok(true));
}
