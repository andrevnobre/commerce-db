use std::io::BufReader;

use crate::export::export;
use crate::file::{self, Kind, Line};

fn small() -> bench::Config {
    bench::Config {
        products: 200,
        per_category: 20,
        ..bench::Config::default()
    }
}

#[test]
fn the_export_holds_the_whole_catalog() {
    let lines = export(&small()).unwrap();
    let products: Vec<_> = lines
        .iter()
        .filter_map(|line| match line {
            Line::Product(p) => Some(p),
            _ => None,
        })
        .collect();
    assert_eq!(products.len(), 200);
    for p in &products {
        assert!(!p.variants.is_empty(), "{} has no variants", p.id);
        assert!(p.variants.iter().all(|v| v.stock > 0 && v.price_minor > 0));
        assert_eq!(p.categories.len(), 1, "{} is in one category", p.id);
        assert!(p.related.iter().all(|r| r.product != p.id));
    }
    let categories = lines
        .iter()
        .filter(|line| matches!(line, Line::Category(_)))
        .count();
    assert_eq!(categories, 10 + 2, "ten leaves under two roots");
    let color = lines.iter().find_map(|line| match line {
        Line::Attribute(a) if a.name == "color" => Some(a),
        _ => None,
    });
    let color = color.unwrap();
    assert_eq!(color.kind, Kind::Enum);
    assert_eq!(color.values.len(), 12);
}

#[test]
fn the_same_config_gives_the_same_file() {
    let mut first = Vec::new();
    let mut second = Vec::new();
    file::write(&export(&small()).unwrap(), &mut first).unwrap();
    file::write(&export(&small()).unwrap(), &mut second).unwrap();
    assert_eq!(first, second);
}

#[test]
fn a_file_reads_back_as_written() {
    let lines = export(&small()).unwrap();
    let mut bytes = Vec::new();
    file::write(&lines, &mut bytes).unwrap();
    assert_eq!(file::read(BufReader::new(&bytes[..])).unwrap(), lines);
}

#[test]
fn lines_out_of_order_are_refused() {
    let text = "{\"kind\":\"category\",\"id\":\"c\",\"name\":\"C\",\"slug\":\"c\",\"parent\":null,\"rank\":0}\n\
                {\"kind\":\"attribute\",\"name\":\"a\",\"type\":\"bool\"}\n";
    let error = file::read(BufReader::new(text.as_bytes())).unwrap_err();
    assert!(error.to_string().contains("order"), "{error}");
}
