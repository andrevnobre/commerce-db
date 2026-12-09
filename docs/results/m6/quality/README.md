# #124 runs

The raw reports behind [Search quality, 2026-12-09](../../../benchmarks.md#search-quality-2026-12-09-124),
at the commit in `COMMIT` (`compare quality --json`).

- `engine.json`: this engine's storefront search.
- `es-and-standard.json`, `es-and-english.json`: Elasticsearch asked
  with every word (`cross_fields`, `and`), with its default analyzer and
  with `english`.
- `es-or-standard.json`, `es-or-english.json`: Elasticsearch asked with
  any word (`multi_match` as it comes, BM25), with each analyzer.

Each holds the scores overall, by words in the query and by hardness,
and every query's own: its id in the dataset, words, results found,
NDCG@10 and recall@100.

## The sample

The [Shopping Queries Dataset](https://github.com/amazon-science/esci-data)
(ESCI), Amazon, under the Apache License 2.0. Not copied here: the
sample is drawn again from the dataset's files.

```sh
pip install pyarrow
python3 crates/compare/esci/prepare.py --data DIR --queries 2000 --seed 124 --out SAMPLE
```

- `shopping_queries_dataset_examples.parquet`, sha256
  `4a735b693b4a424a6fc67f5be6e4c811495c488bbf66d02a602d308b2744263a`
- `shopping_queries_dataset_products.parquet`, sha256
  `25124442d064d64b26f74082d6fa09438d679efc0c183cf28d19064a2b65a265`

It draws 2,000 of the English (US) test split's 22,458 queries, with
38,295 judgments over 37,406 products, and writes:

- `catalog.jsonl`, sha256
  `9439b1655e8e97705773c0169e693cb65f2bd4cd57b748127df572b53d94606e`
- `judgments.jsonl`, sha256
  `bfe5016d051653c9e53f12fa9d4f87a6b21dcb0907923f6089ebb22fbcd0f534`

## The runs

```sh
compare load-engine --tenant esci SAMPLE/catalog.jsonl
compare quality --target engine --tenant esci --json SAMPLE/judgments.jsonl
compare quality --target elasticsearch --index esci-standard --analyzer standard \
  --load SAMPLE/catalog.jsonl --operator and --json SAMPLE/judgments.jsonl
compare quality --target elasticsearch --index esci-standard --operator or --json SAMPLE/judgments.jsonl
compare quality --target elasticsearch --index esci-english --analyzer english \
  --load SAMPLE/catalog.jsonl --operator and --json SAMPLE/judgments.jsonl
compare quality --target elasticsearch --index esci-english --operator or --json SAMPLE/judgments.jsonl
```

Both systems are deterministic here: a second run of each gave the same
file, byte for byte.
