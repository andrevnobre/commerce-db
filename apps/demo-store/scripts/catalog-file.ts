// npm run --silent catalog-file -- [<catalog>] > catalog.jsonl: writes a
// demo catalog — "roupas" (clothes, the default) or "adega" (wine) — as a
// catalog file (crates/stack/src/file.rs), the file the side-by-side demo
// loads into both the engine and the typical stack.

import { catalogFile, catalogs } from "../lib/seed.ts";

const name = process.argv[2] ?? "roupas";
const catalog = catalogs[name];
if (!catalog) {
  throw new Error(`no catalog ${JSON.stringify(name)}: ${Object.keys(catalogs).join(", ")}`);
}
process.stdout.write(catalogFile(catalog));
