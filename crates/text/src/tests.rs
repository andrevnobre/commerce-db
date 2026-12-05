//! The analyzer, by example in both languages, and by the laws that make
//! matching work: idempotent, blind to how accents are encoded, clean
//! output, and queries analyzed like products.

use proptest::prelude::*;
use unicode_normalization::UnicodeNormalization;

use super::*;

fn terms(text: &str) -> Vec<String> {
    analyze(text)
}

#[test]
fn portuguese_product_text() {
    assert_eq!(
        terms("Camiseta Básica Algodão, 100% orgânico"),
        ["camiseta", "basica", "algodao", "100", "organico"]
    );
    assert_eq!(
        terms("Calças jeans com botões e bolsos laterais"),
        ["calca", "jeam", "com", "botao", "e", "bolso", "lateral"]
    );
    assert_eq!(
        terms("Açúcar; café; pães; mãos"),
        ["acucar", "cafe", "pao", "mao"]
    );
    assert_eq!(
        terms("cores azuis, papéis, lençóis, jardins, luzes"),
        ["cor", "azul", "papel", "lencol", "jardim", "luz"]
    );
}

#[test]
fn english_product_text() {
    assert_eq!(
        terms("Slim-fit T-shirts & Batteries (AA)"),
        ["slim", "fit", "t", "shirt", "battery", "aa"]
    );
    assert_eq!(
        terms("Boxes, dresses, watches and dishes; shoes"),
        ["box", "dress", "watch", "and", "dish", "shoe"]
    );
}

#[test]
fn words_that_only_look_plural_are_left_alone() {
    // Too short, or ending in is, us or ss: lápis, tênis, ônibus, gás.
    assert_eq!(
        terms("lápis tênis ônibus gás bus dress"),
        ["lapis", "tenis", "onibus", "gas", "bus", "dress"]
    );
    // Words with digits are not stemmed: sizes, models.
    assert_eq!(terms("iPhone 15s 42s"), ["iphone", "15s", "42s"]);
}

#[test]
fn accents_fold_whatever_their_encoding() {
    let composed = "café";
    let decomposed = "cafe\u{301}";
    assert_ne!(composed, decomposed);
    assert_eq!(analyze(composed), analyze(decomposed));
    assert_eq!(
        terms("Straße Œuvre Ærø İstanbul"),
        ["strasse", "oeuvre", "aero", "istanbul"]
    );
}

#[test]
fn separators_split_and_long_terms_drop() {
    assert_eq!(
        terms("3/4 P&B d'água — x_y"),
        ["3", "4", "p", "b", "d", "agua", "x", "y"]
    );
    let long = "a".repeat(MAX_TERM_LEN + 1);
    assert_eq!(terms(&format!("ok {long} fine")), ["ok", "fine"]);
    assert!(analyze("  ,;  ").is_empty());
}

#[test]
fn a_query_drops_stopwords_and_keeps_the_word_being_typed() {
    let query = analyze_query("Camisetas de algod");
    assert_eq!(query.terms, ["camiseta"]);
    // The prefix is folded, never stemmed or dropped.
    assert_eq!(query.prefix.as_deref(), Some("algod"));
    assert_eq!(analyze_query("camis").prefix.as_deref(), Some("camis"));
    assert_eq!(analyze_query("de").prefix.as_deref(), Some("de"));

    // A finished query has no prefix, and its words are stemmed.
    let done = analyze_query("camisetas de algodão ");
    assert_eq!(done.terms, ["camiseta", "algodao"]);
    assert_eq!(done.prefix, None);

    // Nothing but stopwords: they are kept, or nothing would be searched.
    assert_eq!(analyze_query("the of ").terms, ["the", "of"]);
    assert_eq!(
        analyze_query(""),
        Query {
            terms: vec![],
            prefix: None
        }
    );
}

#[test]
fn the_version_is_pinned() {
    // A change to the rules changes stored terms: bump VERSION with it, and
    // this test with it.
    assert_eq!(VERSION, 1);
}

/// Text that reaches the interesting cases: Portuguese and English words
/// with and without accents, plurals, upper case, separators, decomposed
/// accents, letters that do not decompose, digits, and anything else.
fn text() -> impl Strategy<Value = String> {
    let piece = prop_oneof![
        3 => prop::sample::select(vec![
            "Camisetas", "botões", "PÃES", "mãos", "azuis", "papéis", "lençóis", "jardins",
            "luzes", "cores", "naturais", "batteries", "Boxes", "dresses", "lápis", "tênis",
            "ônibus", "gás", "país", "áis", "Straße", "Ærø", "İ", "café", "cafe\u{301}",
            "e\u{303}s", "shoes", "jeans", "de", "the", "100%", "42s", "T-shirt", "d'água",
        ])
        .prop_map(String::from),
        2 => prop::sample::select(vec![" ", ",", "-", "/", "\u{301}", "\u{303}", "s", "es"])
            .prop_map(String::from),
        1 => "\\PC{0,6}",
    ];
    proptest::collection::vec(piece, 0..8).prop_map(|pieces| pieces.concat())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2048))]

    #[test]
    fn analyzing_terms_again_changes_nothing(text in text()) {
        // A stored term must match itself typed as a query.
        let terms = analyze(&text);
        prop_assert_eq!(analyze(&terms.join(" ")), terms.clone());
        for term in &terms {
            prop_assert_eq!(stem(term), term.clone());
        }
    }

    #[test]
    fn how_accents_are_encoded_does_not_matter(text in text()) {
        let composed: String = text.nfc().collect();
        let decomposed: String = text.nfd().collect();
        prop_assert_eq!(analyze(&composed), analyze(&decomposed));
    }

    #[test]
    fn terms_are_clean(text in text()) {
        for term in analyze(&text) {
            prop_assert!(!term.is_empty() && term.len() <= MAX_TERM_LEN, "{term:?}");
            prop_assert!(term.chars().all(char::is_alphanumeric), "{term:?}");
            prop_assert!(!term.chars().any(is_combining_mark), "{term:?}");
            prop_assert_eq!(term.to_lowercase(), term.clone());
            prop_assert_eq!(fold(&term), term.clone());
        }
    }

    #[test]
    fn a_finished_query_has_the_terms_of_the_same_text_as_a_product(text in text()) {
        // Ending the query with a space finishes its last word.
        let query = analyze_query(&format!("{text} "));
        prop_assert_eq!(query.prefix, None);
        let product = analyze(&text);
        let meaningful: Vec<String> =
            product.iter().filter(|term| !is_stopword(term)).cloned().collect();
        let expected = if meaningful.is_empty() { product } else { meaningful };
        prop_assert_eq!(query.terms, expected);
    }

    #[test]
    fn a_prefix_is_a_prefix_of_the_finished_word(word in "[a-zà-öø-ÿ]{1,12}", cut in 1usize..12) {
        // What has been typed so far, folded, starts the folded word: the
        // prefix finds the product before the word is finished.
        let chars: Vec<char> = word.chars().collect();
        let typed: String = chars[..cut.min(chars.len())].iter().collect();
        if let Some(prefix) = analyze_query(&typed).prefix {
            prop_assert!(fold(&word).starts_with(&prefix), "{prefix:?} {word:?}");
        }
    }
}
