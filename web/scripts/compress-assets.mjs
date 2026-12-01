import { readdir, readFile, writeFile } from "node:fs/promises";
import { createHash } from "node:crypto";
import { URL } from "node:url";
import { promisify } from "node:util";
import { brotliCompress, constants, gzip } from "node:zlib";

const assets = new URL("../dist/assets/", import.meta.url);
const entry = new URL("../dist/index.html", import.meta.url);
const names = (await readdir(assets))
  .filter((name) => /^.+-[\w-]{8}\.(js|css)$/.test(name))
  .sort();
const html = (await readFile(entry, "utf8")).replace(
  /^ {4}<meta name="tend-web-build" content="[a-f0-9]{64}"(?: data-main-chat-draft="1")?>\n/m,
  "",
);
// Names from Vite cover entry, lazy chunks and CSS. Include the unmarked
// HTML so an HTML-only change also updates the revision.
const revision = createHash("sha256")
  .update(JSON.stringify([html, names]))
  .digest("hex");
await writeFile(
  entry,
  html.replace(
    "</head>",
    `  <meta name="tend-web-build" content="${revision}" data-main-chat-draft="1">\n  </head>`,
  ),
);
for (const name of names) {
  const bytes = await readFile(new URL(name, assets));
  const [br, gz] = await Promise.all([
    promisify(brotliCompress)(bytes, {
      params: { [constants.BROTLI_PARAM_QUALITY]: 9 },
    }),
    promisify(gzip)(bytes, { level: 9 }),
  ]);
  await Promise.all(
    [
      ["br", br],
      ["gzip", gz],
    ].map(async ([encoding, compressed]) => {
      if (compressed.length < bytes.length) {
        await writeFile(new URL(`${name}.${encoding}`, assets), compressed);
      }
    }),
  );
}
