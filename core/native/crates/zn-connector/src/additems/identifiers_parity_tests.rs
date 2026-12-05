// Ported from core/test/zotero-compat/identifiers.test.ts: "a spread of valid ISBN-10 and ISBN-13 numbers".
// The TS test asks Zotero's own cleanISBN/toISBN13 through a live oracle; the expected ISBN-13 strings below are what
// toISBN13 returns for these valid ISBNs (every ISBN-10 becomes the ISBN-13 of the same book, hyphens are dropped).

const ISBN_SPREAD: [(&str, &str); 9] = [
    ("0134685997", "9780134685991"),
    ("9780134685991", "9780134685991"),
    ("0838985890", "9780838985892"),
    ("978-0838985892", "9780838985892"),
    ("123456789X", "9781234567897"),
    ("9791843123391", "9791843123391"),
    ("0-596-52068-9", "9780596520687"),
    ("978-0-596-52068-7", "9780596520687"),
    ("0199535922", "9780199535927"),
];

#[test]
fn isbn_spread_normalizes_like_zotero_to_isbn13() {
    let mut problems = Vec::new();
    for (input, expected) in ISBN_SPREAD {
        let got = normalize_isbn(input);
        if got.as_deref() != Some(expected) {
            problems.push(format!("{input}: expected {expected}, got {got:?}"));
        }
        assert!(isbn_valid(&input.replace('-', "")), "{input} must pass the check digit");
    }
    assert!(problems.is_empty(), "{problems:?}");
}
