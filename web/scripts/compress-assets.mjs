import { readdir, readFile, writeFile } from "node:fs/promises";
import { URL } from "node:url";
import { promisify } from "node:util";
import { brotliCompress, constants, gzip } from "node:zlib";

const assets = new URL("../dist/assets/", import.meta.url);
for (const name of await readdir(assets)) {
  // Match the Vite content-hashed JS/CSS representations the Server serves.
  if (!/^.+-[\w-]{8}\.(js|css)$/.test(name)) continue;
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
