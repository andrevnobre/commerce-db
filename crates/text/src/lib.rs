//! Text analysis: product text and query text into the same terms.
//!
//! Search matches terms, so a product's "Camiseta Básica, Algodão" and a
//! shopper's "camiseta basica algodao" must become the same terms. Both go
//! through the same steps, in this order:
//!
//! 1. **Normalize** to NFC, so that "é" written as one code point and as
//!    "e" followed by a combining accent are the same text.
//! 2. **Split** at every character that is not a letter or a digit:
//!    "T-shirt 3/4" is `t`, `shirt`, `3`, `4`.
//! 3. **Lower-case.**
//! 4. **Fold accents** ([`fold`]): decompose, drop the combining marks,
//!    and map the few letters that do not decompose (ß, æ, ø, œ…).
//! 5. **Stem plurals** with a few Portuguese and English rules ([`stem`]).
//! 6. **Drop** terms longer than [`MAX_TERM_LEN`] bytes: they are URLs or
//!    noise, and every term becomes an index key.
//!
//! One analyzer serves both languages: the rules that differ by language
//! are plural rules, and running both languages' rules on every word is
//! harmless when the same rules run on both sides — a rule that changes a
//! word changes it the same way in the product and in the query. Stopwords
//! stay in the index; a query drops them only when it has other terms
//! ([`analyze_query`]).
//!
//! [`VERSION`] names these rules. Terms are stored in the index, so a change
//! to anything here changes the terms of every product, and the index must
//! be rebuilt under the new version.
//!
//! The decisions are in `docs/design.md` §14, *Text analysis*.

use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

/// The version of the analysis rules. Bump it whenever a change to this
/// crate can change the terms of any text.
pub const VERSION: u32 = 1;

/// Longest term kept, in bytes.
pub const MAX_TERM_LEN: usize = 64;

/// The terms of a product's text, in the order they appear, repeats
/// included.
pub fn analyze(text: &str) -> Vec<String> {
    tokens(text)
        .filter_map(|token| term(&token, true))
        .collect()
}

/// A query, analyzed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Query {
    /// The whole words of the query, as [`analyze`] makes them.
    /// Stopwords are left out, unless every word is one.
    pub terms: Vec<String>,
    /// The last word, if the text ends inside it: the shopper may still be
    /// typing it. Folded but not stemmed — "camis" must stay "camis" to
    /// match "camiseta" as a prefix — and never dropped as a stopword. It
    /// is not in `terms`.
    pub prefix: Option<String>,
}

/// Analyzes a query: the same steps as [`analyze`], so that its terms match
/// a product's, plus what a search box needs — stopwords dropped and the
/// word being typed kept apart.
pub fn analyze_query(text: &str) -> Query {
    let mut words: Vec<String> = tokens(text).collect();
    let still_typing = text.chars().next_back().is_some_and(in_word);
    let prefix = if still_typing {
        words.pop().and_then(|word| term(&word, false))
    } else {
        None
    };
    let terms: Vec<String> = words.iter().filter_map(|word| term(word, true)).collect();
    let meaningful: Vec<String> = terms
        .iter()
        .filter(|term| !is_stopword(term))
        .cloned()
        .collect();
    let terms = if meaningful.is_empty() && prefix.is_none() {
        terms
    } else {
        meaningful
    };
    Query { terms, prefix }
}

/// The lower-cased words of `text`, accents kept: steps 1 to 3.
fn tokens(text: &str) -> impl Iterator<Item = String> + use<> {
    // Lower-casing can produce a combining mark that has no composed form
    // ("İ" becomes "i" and a dot above), so marks count as part of a word;
    // folding removes them.
    let lowered = text.nfc().collect::<String>().to_lowercase();
    lowered
        .split(|c: char| !in_word(c))
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect::<Vec<_>>()
        .into_iter()
}

/// Whether `c` belongs to a word: a letter, a digit, or a combining mark
/// on one.
fn in_word(c: char) -> bool {
    c.is_alphanumeric() || is_combining_mark(c)
}

/// A lower-cased word as a term: folded, and stemmed if asked; `None` if
/// it is too long.
fn term(word: &str, stemmed: bool) -> Option<String> {
    let term = if stemmed { stem(word) } else { fold(word) };
    (!term.is_empty() && term.len() <= MAX_TERM_LEN).then_some(term)
}

/// A lower-cased word, folded ([`fold`]) and with its plural reduced to the
/// singular by a few Portuguese and English rules. Words of fewer than four
/// letters, and words with digits, are only folded.
///
/// | Ending | Becomes | Example |
/// |---|---|---|
/// | `ões`, `ães`, `ãos` (with the tilde) | `ao` | botões → botao, mãos → mao |
/// | `ais` | `al` | naturais → natural |
/// | `eis` | `el` | papéis → papel |
/// | `ois` | `ol` | lençóis → lencol |
/// | `uis` | `ul` | azuis → azul |
/// | `ns` | `m` | jardins → jardim |
/// | `ies` | `y` | batteries → battery |
/// | `sses`, `xes`, `ches`, `shes` | drop `es` | dresses → dress, boxes → box |
/// | `res`, `zes` | drop `es` | cores → cor, luzes → luz |
/// | `s`, not after `s`, `i` or `u` | drop `s` | camisetas → camiseta, shirts → shirt |
///
/// The rules read the folded word, except the first, which needs the tilde
/// to tell "botões" from "shoes". Words ending in `ss`, `is` or `us` are
/// left alone (dress, lápis, tênis, ônibus). A rule may turn a word into
/// something that is not one — "stores" into "stor", "mais" into "mal" —
/// which is harmless unless it makes two words a store sells equal,
/// because the query goes through the same rules.
///
/// Stemming a term again changes nothing: every rule's result ends in a
/// way no rule matches, which is what lets a stored term match itself
/// when typed as a query.
pub fn stem(word: &str) -> String {
    let folded = fold(word);
    if folded.chars().count() < 4 || folded.chars().any(|c| !c.is_alphabetic()) {
        return folded;
    }
    if ["ões", "ães", "ãos"]
        .iter()
        .any(|ending| word.ends_with(ending))
    {
        let base = &folded[..folded.len() - 3];
        return format!("{base}ao");
    }
    let rules: [(&str, &str); 14] = [
        ("ais", "al"),
        ("eis", "el"),
        ("ois", "ol"),
        ("uis", "ul"),
        ("ies", "y"),
        ("sses", "ss"),
        ("xes", "x"),
        ("ches", "ch"),
        ("shes", "sh"),
        ("res", "r"),
        ("zes", "z"),
        ("ns", "m"),
        ("ss", "ss"),
        ("us", "us"),
    ];
    for (ending, replacement) in rules {
        if let Some(base) = folded.strip_suffix(ending) {
            return format!("{base}{replacement}");
        }
    }
    match folded.strip_suffix('s') {
        Some(base) if !base.ends_with('i') => base.to_owned(),
        _ => folded,
    }
}

/// Removes accents: decomposes, drops combining marks, and maps the
/// letters that do not decompose into a base letter.
pub fn fold(word: &str) -> String {
    let mut folded = String::with_capacity(word.len());
    for c in word.nfd() {
        if is_combining_mark(c) {
            continue;
        }
        match c {
            'ß' => folded.push_str("ss"),
            'æ' => folded.push_str("ae"),
            'œ' => folded.push_str("oe"),
            'ø' => folded.push('o'),
            'đ' | 'ð' => folded.push('d'),
            'ł' => folded.push('l'),
            'þ' => folded.push_str("th"),
            'ı' => folded.push('i'),
            c => folded.push(c),
        }
    }
    folded
}

/// Words a query drops when it has others: articles, prepositions and
/// conjunctions of Portuguese and English, folded.
const STOPWORDS: [&str; 32] = [
    "a", "o", "as", "os", "um", "uma", "uns", "umas", "de", "da", "do", "das", "dos", "e", "em",
    "na", "no", "nas", "nos", "com", "para", "por", "the", "an", "of", "and", "for", "with", "in",
    "on", "to", "or",
];

/// Whether a term is a stopword.
pub fn is_stopword(term: &str) -> bool {
    STOPWORDS.contains(&term)
}

#[cfg(test)]
mod tests;
