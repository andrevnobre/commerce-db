#!/usr/bin/env python3
"""Draws a sample of the Shopping Queries Dataset (ESCI) for `compare quality`.

Reads the dataset's two parquet files and writes:

- a catalog file (one JSON object per line, `stack::file`): every product
  judged for the sampled queries, one product with one variant each, which
  loads both systems;
- the judgments: one query per line, `{"id", "query", "hard", "labels"}`.

The sample: queries of the English (US) part's test split, drawn at random
with a fixed seed, so the same command draws the same sample.

Mapping: the title is the title; the description is the description, its
HTML tags removed, followed by the bullet points; brand and colour are text
attributes. A product nobody judged for a sampled query is left out.

The dataset is Amazon's, under the Apache License 2.0:
https://github.com/amazon-science/esci-data

Needs pyarrow (`pip install pyarrow`).

    python3 prepare.py --data DIR --queries 2000 --seed 124 --out DIR
"""

import argparse
import html
import json
import random
import re
from pathlib import Path

import pyarrow.compute as pc
import pyarrow.parquet as pq

TAG = re.compile(r"<[^>]*>")
SPACE = re.compile(r"\s+")


def clean(text):
    """Text without HTML tags or entities, its whitespace collapsed."""
    if not text:
        return ""
    return SPACE.sub(" ", html.unescape(TAG.sub(" ", text))).strip()


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--data", required=True, type=Path,
                        help="the directory holding the dataset's parquet files")
    parser.add_argument("--queries", type=int, default=2000)
    parser.add_argument("--seed", type=int, default=124)
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()

    examples = pq.read_table(
        args.data / "shopping_queries_dataset_examples.parquet",
        columns=["query_id", "query", "product_id", "esci_label",
                 "small_version", "product_locale", "split"])
    examples = examples.filter(pc.and_(pc.equal(examples["product_locale"], "us"),
                                       pc.equal(examples["split"], "test")))
    rows = examples.to_pylist()

    queries = {}
    for row in rows:
        query = queries.setdefault(row["query_id"], {
            "id": row["query_id"], "query": row["query"], "hard": False, "labels": {}})
        query["hard"] |= row["small_version"] == 1
        query["labels"][row["product_id"]] = row["esci_label"]

    ids = sorted(queries)
    sample = sorted(random.Random(args.seed).sample(ids, args.queries))
    judged = {p for q in sample for p in queries[q]["labels"]}

    products = pq.read_table(
        args.data / "shopping_queries_dataset_products.parquet",
        columns=["product_id", "product_title", "product_description",
                 "product_bullet_point", "product_brand", "product_color",
                 "product_locale"],
        filters=[("product_locale", "=", "us")])
    products = products.filter(pc.is_in(products["product_id"],
                                        value_set=__import__("pyarrow").array(sorted(judged))))

    args.out.mkdir(parents=True, exist_ok=True)
    written = 0
    with open(args.out / "catalog.jsonl", "w") as out:
        for name in ("brand", "color"):
            out.write(json.dumps({"kind": "attribute", "name": name, "type": "text"}) + "\n")
        for p in sorted(products.to_pylist(), key=lambda p: p["product_id"]):
            description = " ".join(t for t in (clean(p["product_description"]),
                                               clean(p["product_bullet_point"])) if t)
            attributes = {k: clean(p["product_" + k]) for k in ("brand", "color")}
            out.write(json.dumps({
                "kind": "product",
                "id": p["product_id"],
                "status": "active",
                "title": clean(p["product_title"]),
                "description": description,
                "attributes": {k: v for k, v in attributes.items() if v},
                "variants": [{"sku": p["product_id"], "attributes": {},
                              "price_minor": 100, "currency": "USD", "stock": 1}],
                "categories": [],
                "related": [],
            }, ensure_ascii=False) + "\n")
            written += 1

    with open(args.out / "judgments.jsonl", "w") as out:
        for q in sample:
            out.write(json.dumps(queries[q], ensure_ascii=False) + "\n")

    labels = sum(len(queries[q]["labels"]) for q in sample)
    print(f"{len(sample)} of {len(ids)} queries, {labels} judgments, "
          f"{written} products ({len(judged) - written} judged but missing)")


if __name__ == "__main__":
    main()
