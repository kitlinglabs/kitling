import { readFile, writeFile } from "node:fs/promises";
import { fileURLToPath } from "node:url";

const webDirectory = fileURLToPath(new URL("./web/", import.meta.url));
const representations = [
  [16, "favicon-16.png"],
  [32, "favicon-32.png"],
  [48, "favicon-48.png"],
];

const images = await Promise.all(
  representations.map(async ([size, filename]) => ({
    size,
    data: await readFile(`${webDirectory}${filename}`),
  })),
);

const header = Buffer.alloc(6);
header.writeUInt16LE(0, 0);
header.writeUInt16LE(1, 2);
header.writeUInt16LE(images.length, 4);

let offset = header.length + images.length * 16;
const entries = images.map(({ size, data }) => {
  const entry = Buffer.alloc(16);
  entry.writeUInt8(size === 256 ? 0 : size, 0);
  entry.writeUInt8(size === 256 ? 0 : size, 1);
  entry.writeUInt8(0, 2);
  entry.writeUInt8(0, 3);
  entry.writeUInt16LE(1, 4);
  entry.writeUInt16LE(32, 6);
  entry.writeUInt32LE(data.length, 8);
  entry.writeUInt32LE(offset, 12);
  offset += data.length;
  return entry;
});

await writeFile(
  `${webDirectory}favicon.ico`,
  Buffer.concat([header, ...entries, ...images.map(({ data }) => data)]),
);

console.log(`Wrote ${webDirectory}favicon.ico with 16, 32, and 48 px PNGs.`);
